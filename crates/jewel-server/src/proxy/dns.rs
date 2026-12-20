// SPDX-License-Identifier: GPL-3.0-or-later
//! Local DNS authority is never inferred from a deployment, order or saved intent.
use super::*;
use std::{fs::File, io::Read};

pub(super) const SOURCE: &str = "acme-dns01";

pub(super) fn target(host: &str) -> Option<&'static config::DnsTarget> {
    config::get().acme.dns01.iter().find(|t| t.hostname == host)
}

fn token(path: &FsPath, data: &FsPath) -> Result<String> {
    ensure!(
        std::fs::symlink_metadata(path)?.is_file(),
        "invalid token file"
    );
    ensure!(
        !path.canonicalize()?.starts_with(data.canonicalize()?),
        "token inside Jewel data"
    );
    #[cfg(unix)]
    let file = {
        use rustix::fs::{open, Mode, OFlags};
        use std::os::unix::fs::MetadataExt;
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = File::from(open(path, flags, Mode::empty())?);
        ensure!(
            file.metadata()?.mode() & 0o077 == 0,
            "insecure token permissions"
        );
        file
    };
    #[cfg(not(unix))]
    let file = File::open(path)?;
    ensure!(file.metadata()?.is_file(), "invalid token file");
    let mut contents = String::new();
    file.take(4099).read_to_string(&mut contents)?;
    if contents.ends_with('\n') {
        contents.pop();
        if contents.ends_with('\r') {
            contents.pop();
        }
    }
    ensure!(
        (1..=4096).contains(&contents.len()) && contents.bytes().all(|c| c.is_ascii_graphic()),
        "invalid token"
    );
    Ok(contents)
}

pub(super) async fn client(
    host: &str,
    zone: Option<&str>,
) -> Result<(&'static str, cloudflare::Client)> {
    let entry = target(host)
        .filter(|t| zone.is_none_or(|z| z == t.zone_id))
        .context("DNS target unavailable")?;
    let auth =
        tokio::task::spawn_blocking(move || token(&entry.token_file, &config::get().data.dir))
            .await?
            .map_err(|_| anyhow::anyhow!("DNS credential unavailable"))?;
    let zone = entry.zone_id.as_str();
    #[cfg(test)]
    if let Some(base) = FIXTURE.get() {
        return Ok((zone, cloudflare::Client::fixture(zone, &auth, base)?));
    }
    Ok((zone, cloudflare::Client::new(zone, &auth)?))
}

pub(super) fn order_timeout() -> Duration {
    #[cfg(test)]
    if FIXTURE.get().is_some() {
        return Duration::from_secs(8);
    }
    Duration::from_secs(270)
}

fn propagation() -> Duration {
    #[cfg(test)]
    if FIXTURE.get().is_some() {
        return Duration::from_millis(300);
    }
    Duration::from_secs(60)
}

impl Manager {
    pub(super) async fn present_dns(
        &self,
        route: &ProxyRoute,
        zone: &str,
        client: &cloudflare::Client,
        value: &str,
    ) -> Result<()> {
        let operation = uuid::Builder::from_random_bytes(rand::random())
            .into_uuid()
            .to_string();
        self.store
            .begin_dns_challenge(route, zone, &operation, value)
            .await?;
        client.create(&route.hostname, &operation, value).await?;
        // Provider readback is not authoritative DNS propagation. Allow one
        // TXT TTL before asking the CA to verify the public answer.
        tokio::time::sleep(propagation()).await;
        ensure!(
            self.store.proxy_routes().await?.iter().any(|r| r.current
                && r.enabled
                && r.generation == route.generation
                && r.hostname == route.hostname
                && r.source == SOURCE),
            "DNS approval changed"
        );
        Ok(())
    }

    pub(super) async fn cleanup_dns(&self) -> bool {
        let cleanup = async {
            if let Some((host, zone, operation, value)) = self.store.dns_challenge().await? {
                #[cfg(test)]
                let accelerated = FIXTURE.get().is_some();
                #[cfg(not(test))]
                let accelerated = false;
                ensure!(
                    accelerated || self.store.dns_cleanup_due(&operation).await?,
                    "DNS write still settling"
                );
                let (_, client) = client(&host, Some(&zone)).await?;
                client.cleanup(&host, &operation, &value).await?;
                self.store.finish_dns_challenge(&operation).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        if matches!(timeout(Duration::from_secs(60), cleanup).await, Ok(Ok(()))) {
            true
        } else {
            tracing::warn!("DNS-01 cleanup pending; new DNS orders suspended");
            false
        }
    }
}

#[cfg(test)]
static FIXTURE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[cfg(test)]
pub(super) fn fixture_host(host: &str) -> bool {
    FIXTURE.get().is_some() && host == "app.example.test"
}

// scripts/test-proxy-dns.py starts this isolated test process with a fresh
// configuration and two loopback endpoints. The shipped CLI has no override.
#[cfg(test)]
#[tokio::test]
#[ignore = "child server for scripts/test-proxy-dns.py"]
async fn fixture_server() -> Result<()> {
    FIXTURE.set(std::env::var("JEWEL_TEST_DNS_BASE")?).unwrap();
    logging::init();
    config::init()?;
    ensure!(
        config::get().http.host == "127.0.0.1"
            && config::get()
                .acme
                .directory
                .as_deref()
                .is_some_and(|url| url.starts_with("https://127.0.0.1:")),
        "local fixture required"
    );
    serve().await
}

#[cfg(test)]
#[test]
fn token_is_one_bounded_line_outside_data() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    std::fs::create_dir(&data)?;
    let file = tempfile::NamedTempFile::new_in(temp.path())?;
    let path = file.path();
    std::fs::write(path, "test-token\r\n")?;
    assert_eq!(token(path, &data)?, "test-token");
    assert!(token(path, temp.path()).is_err());
    assert!(token(&data, temp.path()).is_err());
    for invalid in [
        String::new(),
        "two\nlines".into(),
        "a".repeat(4097),
        "space ".into(),
    ] {
        std::fs::write(path, invalid)?;
        assert!(token(path, &data).is_err());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        std::fs::write(path, "token")?;
        let link = temp.path().join("link");
        symlink(path, &link)?;
        assert!(token(&link, &data).is_err());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))?;
        assert!(token(path, &data).is_err());
    }
    Ok(())
}
