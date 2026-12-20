// SPDX-License-Identifier: GPL-3.0-or-later
use super::{configured_master_key, data_path, http_bind, Store, WebAssets};
use anyhow::{ensure, Result};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, ToSocketAddrs},
    process::Command,
    time::Duration,
};

fn git_supported(version: &str) -> bool {
    let Some(version) = version.strip_prefix("git version ") else {
        return false;
    };
    let mut parts = version.trim().split('.').map(str::parse::<u32>);
    matches!((parts.next(), parts.next()), (Some(Ok(major)), Some(Ok(minor))) if (major, minor) >= (2, 38))
}

async fn http() -> Result<bool> {
    let address = http_bind();
    let Err(error) = TcpListener::bind(address) else {
        return Ok(true);
    };
    if error.kind() != std::io::ErrorKind::AddrInUse {
        return Ok(false);
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?;
    for mut addr in address.to_socket_addrs()? {
        if addr.ip().is_unspecified() {
            addr.set_ip(if addr.is_ipv4() {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else {
                IpAddr::V6(Ipv6Addr::LOCALHOST)
            });
        }
        let Ok(response) = client.get(format!("http://{addr}/readyz")).send().await else {
            continue;
        };
        if response.status().is_success()
            && response
                .json::<serde_json::Value>()
                .await
                .is_ok_and(|v| v["status"] == "ready")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn check() -> Result<()> {
    let database = data_path();
    let root = database.parent().unwrap();
    let writable = std::fs::create_dir_all(root)
        .and_then(|_| tempfile::NamedTempFile::new_in(root))
        .and_then(|file| file.close())
        .is_ok();
    let git = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| {
            output.status.success() && git_supported(&String::from_utf8_lossy(&output.stdout))
        });
    let key = configured_master_key().ok();
    let mut valid_key = key.is_some();
    let sqlite = match database.try_exists() {
        Ok(true) => match Store::diagnose_database(&database, key.as_ref()).await {
            Ok(matches) => {
                valid_key = matches;
                true
            }
            Err(_) => false,
        },
        // Test real SQLite creation on this filesystem without initializing
        // the live database, creating accounts or running service migrations.
        Ok(false) => match tempfile::tempdir_in(root) {
            Ok(temp) => Store::preflight_migrations(&temp.path().join("probe.db"))
                .await
                .is_ok(),
            Err(_) => false,
        },
        Err(_) => false,
    };
    let complete = match super::backup::volume_v4(root) {
        Ok(false) if sqlite && database.is_file() => {
            matches!(Store::has_trash_history(&database).await, Ok(false))
        }
        result => result.is_ok(),
    };
    let checks = [
        ("git >= 2.38 (merge-tree --write-tree)", git),
        ("data directory writable", writable),
        ("restore complete", complete),
        ("SQLite database", sqlite),
        ("master key (JEWEL_MASTER_KEY)", valid_key),
        (
            "http port available or ready",
            http().await.unwrap_or(false),
        ),
        ("web assets", WebAssets::get("index.html").is_some()),
    ];
    for (name, ok) in checks {
        println!("{name}: {}", if ok { "ok" } else { "failed" });
    }
    ensure!(checks.iter().all(|(_, ok)| *ok), "doctor checks failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_git_with_two_branch_merge_tree() {
        for version in ["2.38.0", "2.39.5", "2.48.1.windows.1", "3.0.0"] {
            assert!(git_supported(&format!("git version {version}\n")));
        }
        for version in [
            "git version 2.9.9",
            "git version 2.37.12",
            "git version 2",
            "2.41.0",
        ] {
            assert!(!git_supported(version));
        }
    }
}
