// SPDX-License-Identifier: GPL-3.0-or-later
//! Parse once, before opening the database. Secrets are deliberately not fields.
use anyhow::{anyhow, ensure, Context, Result};
use figment::{providers::Serialized, Figment};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, path::PathBuf, sync::OnceLock};

static SETTINGS: OnceLock<Settings> = OnceLock::new();

pub fn get() -> &'static Settings {
    SETTINGS.get().expect("initialized before command dispatch")
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub data: Data,
    pub http: Http,
    pub git_ssh: GitSsh,
    pub proxy: Proxy,
    pub acme: Acme,
    pub relay: Relay,
    pub deploy: Deploy,
    pub probes: Probes,
    pub jobs: Jobs,
    pub bench: Bench,
    pub import: Import,
    // Invitations grant admission on this instance only. Never export them.
    #[serde(skip_serializing)]
    pub oauth: OAuth,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OAuth {
    pub invitations: Vec<Invitation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    pub provider: String,
    pub external_id: String,
    pub username: String,
    pub expires_at: i64,
}

impl OAuth {
    fn validate(&self) -> Result<()> {
        ensure!(self.invitations.len() <= 128, "too many OAuth invitations");
        let mut accounts = std::collections::BTreeSet::new();
        let mut names = std::collections::BTreeSet::new();
        for invite in &self.invitations {
            let name = invite.username.as_str();
            ensure!(
                matches!(invite.provider.as_str(), "github" | "gitee")
                    && invite
                        .external_id
                        .parse::<u64>()
                        .is_ok_and(|id| id > 0 && id.to_string() == invite.external_id)
                    && (3..=39).contains(&name.len())
                    && name.as_bytes()[0].is_ascii_lowercase()
                    && name.bytes().all(|c| c.is_ascii_lowercase()
                        || c.is_ascii_digit()
                        || matches!(c, b'_' | b'-'))
                    && !matches!(name, "admin" | "root")
                    && (1..=253_402_300_799).contains(&invite.expires_at)
                    && accounts.insert((&invite.provider, &invite.external_id))
                    && names.insert(name),
                "invalid or duplicate OAuth invitation"
            );
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Data {
    pub dir: PathBuf,
    pub reserve_mib: u64,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            dir: "data".into(),
            reserve_mib: 1024,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Http {
    pub host: String,
    pub port: u16,
    pub public_base_url: Option<String>,
}

impl Default for Http {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 3000,
            public_base_url: None,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitSsh {
    pub bind: Option<String>,
    pub host_key: Option<PathBuf>,
    pub public_port: Option<u16>,
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Proxy {
    pub enabled: bool,
    pub http: String,
    pub https: String,
    pub suffixes: Option<String>,
    pub addresses: Option<String>,
    pub global_rps: u32,
    pub domain_rps: u32,
    pub hsts_seconds: Option<u32>,
    pub health_root: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub access: Vec<ProxyAccess>,
    // A portable restore must not implicitly authorize disclosure on a new instance.
    #[serde(skip_serializing)]
    site_readers: Vec<SiteReader>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SiteReader {
    user_id: String,
    hostname: String,
    generation: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyAccess {
    pub hostname: String,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

impl Proxy {
    fn validate_readers(&self, public: Option<&str>) -> Result<()> {
        ensure!(
            self.site_readers.len() <= 128,
            "too many proxy.site_readers"
        );
        let canonical =
            |id: &str| uuid::Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == id);
        let suffixes = self
            .suffixes
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .collect::<Vec<_>>();
        let mut grants = std::collections::BTreeSet::new();
        for entry in &self.site_readers {
            let host = &entry.hostname;
            ensure!(
                canonical(&entry.user_id)
                    && canonical(&entry.generation)
                    && jewel_proxy::validate_hostname(host).as_ref() == Ok(host)
                    && jewel_proxy::is_allowed_suffix(host, &suffixes)
                    && public
                        .is_none_or(|name| !host.eq_ignore_ascii_case(name.trim_end_matches('.')))
                    && grants.insert((&entry.user_id, host)),
                "invalid or duplicate proxy.site_readers entry"
            );
        }
        Ok(())
    }

    pub fn reader_routes(&self, user_id: &str) -> Vec<(&str, &str)> {
        self.site_readers
            .iter()
            .filter(|entry| self.enabled && entry.user_id == user_id)
            .map(|entry| (entry.hostname.as_str(), entry.generation.as_str()))
            .collect()
    }

    pub fn access_lists(
        &self,
    ) -> Result<std::collections::HashMap<String, jewel_proxy::AccessList>> {
        ensure!(self.access.len() <= 128, "too many proxy.access hosts");
        let mut lists = std::collections::HashMap::new();
        let suffixes = self
            .suffixes
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .collect::<Vec<_>>();
        for entry in &self.access {
            let host = &entry.hostname;
            ensure!(
                jewel_proxy::validate_hostname(host).as_ref() == Ok(host)
                    && jewel_proxy::is_allowed_suffix(host, &suffixes),
                "proxy.access requires a canonical hostname under proxy.suffixes"
            );
            let list = jewel_proxy::AccessList::parse(&entry.allow, &entry.deny)?;
            ensure!(
                lists.insert(host.clone(), list).is_none(),
                "duplicate proxy.access host"
            );
        }
        Ok(lists)
    }
}

impl Default for Proxy {
    fn default() -> Self {
        Self {
            enabled: false,
            http: "127.0.0.1:8081".into(),
            https: "127.0.0.1:8443".into(),
            suffixes: None,
            addresses: None,
            global_rps: 0,
            domain_rps: 0,
            hsts_seconds: None,
            health_root: None,
            access: Vec::new(),
            site_readers: Vec::new(),
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Acme {
    pub directory: Option<String>,
    pub root: Option<PathBuf>,
    pub agree_tos: bool,
    // Re-authorize DNS writes locally after a restore, even on the same machine.
    #[serde(skip_serializing)]
    pub dns01: Vec<DnsTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsTarget {
    pub hostname: String,
    pub zone_id: String,
    pub token_file: PathBuf,
}

impl Acme {
    fn validate_dns(&self, proxy: &Proxy, public: Option<&str>) -> Result<()> {
        ensure!(self.dns01.len() <= 128, "too many acme.dns01 hosts");
        let suffixes = proxy
            .suffixes
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .collect::<Vec<_>>();
        let mut hosts = std::collections::BTreeSet::new();
        for entry in &self.dns01 {
            let host = &entry.hostname;
            ensure!(
                host.len() + "_acme-challenge.".len() <= 253
                    && jewel_proxy::validate_hostname(host).as_ref() == Ok(host)
                    && jewel_proxy::is_allowed_suffix(host, &suffixes)
                    && public
                        .is_none_or(|name| !host.eq_ignore_ascii_case(name.trim_end_matches('.')))
                    && hosts.insert(host)
                    && entry.zone_id.len() == 32
                    && entry
                        .zone_id
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    && entry.token_file.is_absolute()
                    && entry.token_file.file_name().is_some(),
                "invalid or duplicate acme.dns01 target"
            );
        }
        Ok(())
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Jobs {
    pub log_retention_days: u32,
    #[serde(skip_serializing_if = "Jobs::uncapped")]
    pub max_parallel_per_workflow: u16,
    #[serde(skip_serializing_if = "Jobs::uncapped")]
    pub artifact_mib_per_workflow: u32,
    #[serde(skip_serializing_if = "Jobs::uncapped")]
    pub workspace_mib_per_workflow: u32,
}

impl Jobs {
    // Keep snapshots with the default policy readable by older servers.
    fn uncapped<T: PartialEq + Default>(limit: &T) -> bool {
        *limit == T::default()
    }

    pub fn workflow_artifact_bytes(&self) -> i64 {
        i64::from(self.artifact_mib_per_workflow) << 20
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Deploy {
    pub block_exposed_ports: bool,
    // Deliberately absent from portable snapshots: a restored instance must
    // explicitly re-authorize the destination before it can send credentials.
    #[serde(skip_serializing)]
    pub registry_targets: Vec<RegistryTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryTarget {
    pub server_id: String,
    pub fingerprint: String,
    pub repository: String,
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Relay {
    pub bytes_per_second: u32,
    pub archive_retention_days: u32,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            bytes_per_second: 0,
            archive_retention_days: 30,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Probes {
    pub interval_seconds: u32,
}

impl Default for Probes {
    fn default() -> Self {
        Self {
            interval_seconds: 300,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bench {
    pub max_cents: u64,
}

impl Default for Bench {
    fn default() -> Self {
        Self { max_cents: 100 }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Import {
    #[serde(skip_serializing_if = "quota_disabled")]
    pub total_mib: u64,
    pub max_mib: u64,
    pub batch_mib: u64,
    #[serde(skip_serializing_if = "Import::serial")]
    pub parallelism: usize,
    pub timeout: u64,
    pub readonly: bool,
}

impl Import {
    // Keep default snapshots readable on versions predating parallel imports.
    fn serial(value: &usize) -> bool {
        *value == 1
    }
}

fn quota_disabled(mib: &u64) -> bool {
    *mib == 0
}

impl Default for Import {
    fn default() -> Self {
        Self {
            total_mib: 0,
            max_mib: 1024,
            batch_mib: 4096,
            parallelism: 1,
            timeout: 3600,
            readonly: true,
        }
    }
}

impl Settings {
    fn validate(&self) -> Result<()> {
        use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
        self.oauth.validate()?;
        let mut pairs = std::collections::BTreeSet::new();
        ensure!(
            self.deploy.registry_targets.len() <= 32,
            "too many registry targets"
        );
        for target in &self.deploy.registry_targets {
            ensure!(
                uuid::Uuid::parse_str(&target.server_id)
                    .is_ok_and(|id| !id.is_nil() && id.to_string() == target.server_id)
                    && jewel_core::registry::pull_repository(&target.repository)
                    && target.fingerprint.strip_prefix("SHA256:").is_some_and(|s| {
                        s.len() == 43
                            && STANDARD_NO_PAD
                                .decode(s)
                                .is_ok_and(|bytes| bytes.len() == 32)
                    })
                    && pairs.insert((&target.server_id, &target.repository)),
                "invalid or duplicate registry target"
            );
        }
        ensure!(!self.data.dir.as_os_str().is_empty(), "empty data.dir");
        ensure!(
            (1..=u32::MAX as u64).contains(&self.data.reserve_mib),
            "invalid data.reserve_mib"
        );
        ensure!(
            !self.http.host.trim().is_empty() && self.http.port != 0,
            "invalid HTTP listener"
        );
        let lists = self.proxy.access_lists()?;
        let public = self
            .http
            .public_base_url
            .as_deref()
            .map(reqwest::Url::parse)
            .transpose()
            .context("invalid http.public_base_url")?;
        let public_host = public.as_ref().and_then(reqwest::Url::host_str);
        self.proxy.validate_readers(public_host)?;
        self.acme.validate_dns(&self.proxy, public_host)?;
        if let Some(url) = public {
            ensure!(
                !url.host_str()
                    .is_some_and(|host| lists.contains_key(host.trim_end_matches('.'))),
                "proxy.access cannot protect the forge hostname"
            );
            ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.port() != Some(0),
                "http.public_base_url must be an HTTP(S) origin"
            );
        }
        ensure!(
            self.git_ssh.public_port != Some(0),
            "invalid git_ssh.public_port"
        );
        if self.git_ssh.bind.is_some() {
            ensure!(
                self.git_ssh.host_key.is_some(),
                "set git_ssh.host_key for Git SSH"
            );
        }
        ensure!(
            self.proxy.hsts_seconds.is_none_or(|age| age <= 63_072_000),
            "invalid proxy.hsts_seconds"
        );
        if self.proxy.enabled {
            ensure!(
                self.http.public_base_url.is_some(),
                "proxy requires http.public_base_url"
            );
            self.proxy
                .suffixes
                .as_deref()
                .context("proxy requires proxy.suffixes")?
                .split(',')
                .try_for_each(|s| {
                    let s = s.trim();
                    jewel_proxy::validate_hostname(s.strip_prefix("*.").unwrap_or(s)).map(|_| ())
                })?;
        }
        if let Some(addresses) = &self.proxy.addresses {
            ensure!(
                addresses
                    .split(',')
                    .all(|s| s.trim().parse::<std::net::IpAddr>().is_ok()),
                "invalid proxy.addresses"
            );
        }
        if let Some(directory) = &self.acme.directory {
            let url = reqwest::Url::parse(directory).context("invalid acme.directory")?;
            ensure!(
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "invalid ACME directory URL"
            );
        }
        ensure!(
            matches!(self.relay.bytes_per_second, 0 | 4096..),
            "relay.bytes_per_second must be zero or at least 4096"
        );
        ensure!(self.bench.max_cents <= 100_000, "invalid bench.max_cents");
        ensure!(
            (1..=4).contains(&self.import.parallelism),
            "invalid import.parallelism"
        );
        ensure!(
            self.import.total_mib <= 1_048_576,
            "invalid import.total_mib"
        );
        ensure!(
            self.relay.archive_retention_days <= 3650,
            "invalid relay.archive_retention_days"
        );
        ensure!(
            self.jobs.log_retention_days <= 3650,
            "invalid jobs.log_retention_days"
        );
        ensure!(
            self.jobs.max_parallel_per_workflow <= 256,
            "invalid jobs.max_parallel_per_workflow"
        );
        ensure!(
            self.jobs.artifact_mib_per_workflow <= 1_048_576,
            "invalid jobs.artifact_mib_per_workflow"
        );
        let slots = u32::from(self.jobs.max_parallel_per_workflow);
        ensure!(
            self.jobs.workspace_mib_per_workflow == 0
                || (slots..=2048 * slots).contains(&self.jobs.workspace_mib_per_workflow),
            "jobs.workspace_mib_per_workflow requires 1–2048 MiB per configured parallel slot"
        );
        ensure!(
            matches!(self.probes.interval_seconds, 0 | 30..=86400),
            "invalid probes.interval_seconds"
        );
        ensure!(
            [
                self.import.max_mib,
                self.import.batch_mib,
                self.import.timeout
            ]
            .into_iter()
            .all(|n| (1..=1_048_576).contains(&n)),
            "invalid import limits"
        );
        Ok(())
    }
}

// Keep the old flat environment interface for existing systemd and Compose
// deployments. Only explicitly supported keys may enter the backup snapshot.
const KEYS: &[&str] = &[
    "data.dir",
    "data.reserve_mib",
    "http.host",
    "http.port",
    "http.public_base_url",
    "git_ssh.bind",
    "git_ssh.host_key",
    "git_ssh.public_port",
    "proxy.enabled",
    "proxy.http",
    "proxy.https",
    "proxy.suffixes",
    "proxy.addresses",
    "proxy.global_rps",
    "proxy.domain_rps",
    "proxy.hsts_seconds",
    "proxy.health_root",
    "acme.directory",
    "acme.root",
    "acme.agree_tos",
    "relay.bytes_per_second",
    "relay.archive_retention_days",
    "deploy.block_exposed_ports",
    "probes.interval_seconds",
    "jobs.log_retention_days",
    "jobs.max_parallel_per_workflow",
    "jobs.artifact_mib_per_workflow",
    "jobs.workspace_mib_per_workflow",
    "bench.max_cents",
    "import.total_mib",
    "import.max_mib",
    "import.batch_mib",
    "import.parallelism",
    "import.timeout",
    "import.readonly",
];

fn parse(text: &str, vars: &BTreeMap<String, String>) -> Result<Settings> {
    // Don't format parser errors: a misplaced secret could appear in a source excerpt.
    let table: toml::Table =
        toml::from_str(text).map_err(|_| anyhow!("invalid TOML in Jewel configuration"))?;
    let mut source = Figment::from(Serialized::defaults(table));
    for (key, value) in vars {
        ensure!(
            KEYS.contains(&key.as_str()),
            "unknown JEWEL__ configuration option"
        );
        source = source.merge(Serialized::default(key, value));
    }
    let settings: Settings = source.extract_lossy().map_err(|e| {
        let field = e.path.join(".");
        if KEYS.contains(&field.as_str()) {
            anyhow!("invalid configuration field: {field}")
        } else {
            anyhow!("unknown or invalid Jewel configuration field")
        }
    })?;
    settings.validate()?;
    Ok(settings)
}

pub fn snapshot() -> Result<String> {
    toml::to_string_pretty(get()).map_err(|_| anyhow!("cannot serialize Jewel configuration"))
}

pub fn check_snapshot(text: &str) -> Result<()> {
    parse(text, &BTreeMap::new()).map(|_| ())
}

pub fn init() -> Result<()> {
    let explicit = env::var_os("JEWEL_CONFIG");
    let path = PathBuf::from(explicit.as_deref().unwrap_or_else(|| "jewel.toml".as_ref()));
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if explicit.is_none() && e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).context("cannot read Jewel configuration"),
    };
    let mut vars = BTreeMap::new();
    for &key in KEYS {
        let flat = if key == "http.public_base_url" {
            "JEWEL_PUBLIC_BASE_URL".into()
        } else {
            format!("JEWEL_{}", key.replace('.', "_").to_ascii_uppercase())
        };
        if let Some(value) = env::var_os(flat) {
            vars.insert(
                key.to_owned(),
                value
                    .into_string()
                    .map_err(|_| anyhow!("invalid encoding for {key}"))?,
            );
        }
    }
    for (name, value) in env::vars_os() {
        if let Some(name) = name.to_str().and_then(|s| s.strip_prefix("JEWEL__")) {
            let (section, field) = name
                .split_once("__")
                .context("expected JEWEL__SECTION__KEY")?;
            let key = format!("{section}.{field}").to_ascii_lowercase();
            ensure!(
                !section.contains('.') && !field.contains('.'),
                "invalid JEWEL__ option"
            );
            vars.insert(
                key,
                value
                    .into_string()
                    .map_err(|_| anyhow!("invalid Jewel environment encoding"))?,
            );
        }
    }
    SETTINGS
        .set(parse(&text, &vars)?)
        .map_err(|_| anyhow!("configuration already initialized"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_workspace_requires_bounded_slots() -> Result<()> {
        let key = "workspace_mib_per_workflow";
        let plain = BTreeMap::new();
        for input in ["", "[jobs]\nworkspace_mib_per_workflow=0"] {
            assert!(!toml::to_string(&parse(input, &plain)?)?.contains(key));
        }
        for (parallel, total) in [(1, 1), (3, 5), (256, 524288)] {
            let vars = BTreeMap::from([(format!("jobs.{key}"), total.to_string())]);
            let input = format!("[jobs]\nmax_parallel_per_workflow={parallel}");
            let saved = toml::to_string(&parse(&input, &vars)?)?;
            let jobs = parse(&saved, &plain)?.jobs;
            assert_eq!(jobs.max_parallel_per_workflow, parallel);
            assert_eq!(jobs.workspace_mib_per_workflow, total);
        }
        for (slots, bad) in [
            (0, "1"),
            (2, "1"),
            (3, "6145"),
            (256, "524289"),
            (1, "-1"),
            (1, "1.0"),
            (1, "true"),
            (1, "'private-value'"),
        ] {
            let error = check_snapshot(&format!(
                "[jobs]\nmax_parallel_per_workflow={slots}\n{key}={bad}"
            ))
            .unwrap_err();
            assert!(!format!("{error:#}").contains("private-value"));
        }
        Ok(())
    }

    #[test]
    fn workflow_artifact_quota_is_bounded_and_optional() -> Result<()> {
        let plain = BTreeMap::new();
        let key = "artifact_mib_per_workflow";
        for input in ["", "[jobs]\nartifact_mib_per_workflow=0"] {
            let settings = parse(input, &plain)?;
            assert_eq!(settings.jobs.workflow_artifact_bytes(), 0);
            assert!(!toml::to_string(&settings)?.contains(key));
        }
        let input = "[jobs]\nartifact_mib_per_workflow=1\nmax_parallel_per_workflow=2";
        assert_eq!(
            parse(input, &plain)?.jobs.workflow_artifact_bytes(),
            1 << 20
        );
        let vars = BTreeMap::from([(format!("jobs.{key}"), "1048576".into())]);
        let snapshot = toml::to_string(&parse(input, &vars)?)?;
        let restored = parse(&snapshot, &plain)?;
        assert_eq!(restored.jobs.workflow_artifact_bytes(), 1_i64 << 40);
        assert_eq!(restored.jobs.max_parallel_per_workflow, 2);
        for bad in ["-1", "1048577", "4294967296", "0.1", "'private-value'"] {
            let error = check_snapshot(&format!("[jobs]\n{key}={bad}")).unwrap_err();
            assert!(!format!("{error:#}").contains("private-value"));
        }
        Ok(())
    }

    #[test]
    fn workflow_parallelism_is_optional_and_survives_snapshot() -> Result<()> {
        let plain = BTreeMap::new();
        let key = "max_parallel_per_workflow";
        for input in [
            "",
            "[jobs]\nlog_retention_days=1",
            "[jobs]\nmax_parallel_per_workflow=0",
        ] {
            let settings = parse(input, &plain)?;
            assert_eq!(settings.jobs.max_parallel_per_workflow, 0);
            assert!(!toml::to_string(&settings)?.contains(key));
        }
        let input = "[jobs]\nmax_parallel_per_workflow=1";
        assert_eq!(parse(input, &plain)?.jobs.max_parallel_per_workflow, 1);
        let vars = BTreeMap::from([(format!("jobs.{key}"), "256".into())]);
        let snapshot = toml::to_string(&parse(input, &vars)?)?;
        assert_eq!(
            parse(&snapshot, &plain)?.jobs.max_parallel_per_workflow,
            256
        );
        for bad in ["-1", "257", "65536", "1.5", "'private-value'"] {
            let error = check_snapshot(&format!("[jobs]\n{key}={bad}")).unwrap_err();
            assert!(!format!("{error:#}").contains("private-value"));
        }
        Ok(())
    }

    #[test]
    fn import_concurrency_is_bounded_and_opt_in() -> Result<()> {
        let defaults = parse("[import]\nmax_mib=10", &BTreeMap::new())?;
        assert_eq!(defaults.import.parallelism, 1);
        assert!(!toml::to_string(&defaults)?.contains("parallelism"));
        let input = "[import]\nparallelism=2";
        assert_eq!(parse(input, &BTreeMap::new())?.import.parallelism, 2);
        let vars = BTreeMap::from([("import.parallelism".into(), "4".into())]);
        let snapshot = toml::to_string(&parse(input, &vars)?)?;
        assert_eq!(parse(&snapshot, &BTreeMap::new())?.import.parallelism, 4);
        for bad in ["0", "-1", "5", "1.5", "'private-value'"] {
            assert!(check_snapshot(&format!("[import]\nparallelism={bad}")).is_err());
        }
        Ok(())
    }

    #[test]
    fn site_readers_are_local_exact_and_bounded() -> Result<()> {
        let user = "3a33f816-60c7-47b8-a425-7eb39e46d024";
        let generation = "ae2c9cdf-66cf-422f-8400-bdbd27c3e5f1";
        let header = "[http]\npublic_base_url='https://forge.example.org'\n[proxy]\nenabled=true\nsuffixes='*.example.org'\n";
        let entry = format!("[[proxy.site_readers]]\nuser_id='{user}'\nhostname='app.example.org'\ngeneration='{generation}'\n");
        let text = format!("{header}{entry}");
        let settings = parse(&text, &BTreeMap::new())?;
        assert_eq!(
            settings.proxy.reader_routes(user),
            [("app.example.org", generation)]
        );
        assert!(settings.proxy.reader_routes(generation).is_empty());
        let snapshot = toml::to_string(&settings)?;
        for private in ["site_readers", user, generation, "app.example.org"] {
            assert!(!snapshot.contains(private));
        }
        assert!(parse(&snapshot, &BTreeMap::new())?
            .proxy
            .reader_routes(user)
            .is_empty());
        let disabled = parse(
            &text.replace("enabled=true", "enabled=false"),
            &BTreeMap::new(),
        )?;
        assert!(disabled.proxy.reader_routes(user).is_empty());
        for bad in [
            text.replace(user, "admin"),
            text.replace(user, &user.to_ascii_uppercase()),
            text.replace(generation, "*"),
            text.replace(generation, &uuid::Uuid::nil().to_string()),
            text.replace("app.example.org", "*.example.org"),
            text.replace("app.example.org", "APP.example.org"),
            text.replace("app.example.org", "app.example.org."),
            text.replace("app.example.org", "forge.example.org"),
            text.replace("app.example.org", "other.example.net"),
            format!("{text}admin=true"),
            format!("{text}{}", entry.replace(generation, user)),
        ] {
            let err = check_snapshot(&bad).unwrap_err();
            assert!(!format!("{err:#}").contains(user));
        }
        let grants = (0..128)
            .map(|n| entry.replace("app.", &format!("app{n}.")))
            .collect::<String>();
        check_snapshot(&format!("{header}{grants}"))?;
        assert!(check_snapshot(&format!("{text}{grants}")).is_err());
        assert!(parse("", &BTreeMap::from([("proxy.site_readers".into(), entry)])).is_err());
        Ok(())
    }

    #[test]
    fn oauth_invitations_are_local_explicit_and_unique() -> Result<()> {
        let entry = "[[oauth.invitations]]\nprovider='github'\nexternal_id='123'\nusername='reader-1'\nexpires_at=1900000000\n";
        let empty = toml::to_string(&Settings::default())?;
        assert!(!empty.contains("oauth"));
        let pair = format!(
            "{entry}{}",
            entry
                .replace("github", "gitee")
                .replace("reader-1", "reader-2")
        );
        let settings = parse(&pair, &BTreeMap::new())?;
        assert_eq!(settings.oauth.invitations.len(), 2);
        assert_eq!(settings.oauth.invitations[1].provider, "gitee");
        let snapshot = toml::to_string(&settings)?;
        assert!(!snapshot.contains("oauth"));
        assert!(parse(&snapshot, &BTreeMap::new())?
            .oauth
            .invitations
            .is_empty());
        for invalid in [
            "admin",
            "root",
            "UPPER",
            "01user",
            "ab",
            "me.you",
            "user@private.example",
            &"a".repeat(40),
        ] {
            let err = check_snapshot(&entry.replace("reader-1", invalid)).unwrap_err();
            assert!(!format!("{err:#}").contains(invalid));
        }
        for bad in [
            pair.replace("gitee", "github"),
            pair.replace("reader-2", "reader-1"),
            entry.replace("github", "gitlab"),
            entry.replace("123", "0123"),
            entry.replace("123", "0"),
            entry.replace("123", "18446744073709551616"),
            entry.replace("1900000000", "0"),
            entry.replace("1900000000", "1900000000000"),
            entry.replace("expires_at", "expires"),
            format!("{entry}admin=true"),
        ] {
            assert!(check_snapshot(&bad).is_err());
        }
        let entries = (1..=129)
            .map(|i| {
                entry
                    .replace("123", &i.to_string())
                    .replace("reader-1", &format!("r-{i}"))
            })
            .collect::<String>();
        assert!(check_snapshot(&entries).is_err());
        assert!(parse(
            "",
            &BTreeMap::from([("oauth.invitations".into(), entry.into())])
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn settings_round_trip_with_optional_listeners_and_paths() -> Result<()> {
        let defaults = parse("", &BTreeMap::new())?;
        let example = parse(
            include_str!("../../../deploy/jewel.example.toml"),
            &BTreeMap::new(),
        )?;
        assert_eq!(toml::to_string(&defaults)?, toml::to_string(&example)?);
        assert!(!defaults.deploy.block_exposed_ports);
        assert!(
            parse(
                "",
                &BTreeMap::from([("deploy.block_exposed_ports".into(), "1".into())])
            )?
            .deploy
            .block_exposed_ports
        );
        let text = r#"
            [http]
            public_base_url = "https://forge.example.org"
            [proxy]
            enabled = true
            addresses = "192.0.2.1, 2001:db8::1"
            suffixes = "apps.example.org,*.example.net"
            [git_ssh]
            bind = "127.0.0.1:2222"
            host_key = 'C:\Jewel data\host'
            public_port = 2223
        "#;
        let settings = parse(
            text,
            &BTreeMap::from([("acme.agree_tos".into(), "1".into())]),
        )?;
        let stored = toml::to_string(&settings)?;
        let restored = parse(&stored, &BTreeMap::new())?;
        assert!(restored.acme.agree_tos && restored.proxy.enabled);
        assert_eq!(restored.git_ssh.public_port, Some(2223));
        assert_eq!(
            restored.git_ssh.host_key,
            Some(r"C:\Jewel data\host".into())
        );
        Ok(())
    }

    #[test]
    fn cumulative_import_quota_is_optional_and_bounded() -> Result<()> {
        for text in ["", "[import]\ntotal_mib = 0"] {
            let settings = parse(text, &BTreeMap::new())?;
            assert_eq!(settings.import.total_mib, 0);
            assert!(!toml::to_string(&settings)?.contains("total_mib"));
        }
        let vars = BTreeMap::from([("import.total_mib".into(), "1048576".into())]);
        let settings = parse("[import]\ntotal_mib=1", &vars)?;
        let restored = parse(&toml::to_string(&settings)?, &BTreeMap::new())?;
        assert_eq!(restored.import.total_mib, 1_048_576);
        for value in ["-1", "1048577", "0.5", "true"] {
            assert!(check_snapshot(&format!("[import]\ntotal_mib={value}")).is_err());
        }
        Ok(())
    }

    #[test]
    fn dns_writes_require_explicit_local_targets_and_are_not_exported() -> Result<()> {
        let path = std::env::temp_dir().join("cloudflare.token");
        let prefix = "[http]\npublic_base_url='https://forge.example.org'\n[proxy]\nsuffixes='*.example.org'\n";
        let entry = format!(
            "[[acme.dns01]]\nhostname='app.example.org'\nzone_id='{}'\ntoken_file='{}'\n",
            "a".repeat(32),
            path.display()
        );
        let input = format!("{prefix}{entry}");
        let settings = parse(&input, &BTreeMap::new())?;
        assert_eq!(settings.acme.dns01.len(), 1);
        let snapshot = toml::to_string(&settings)?;
        assert!(!snapshot.contains("dns01") && !snapshot.contains("cloudflare.token"));
        assert!(parse(&snapshot, &BTreeMap::new())?.acme.dns01.is_empty());
        for host in [
            "APP.example.org",
            "app.example.org.",
            "*.example.org",
            "example.org",
            "app.example.net",
            "forge.example.org",
        ] {
            assert!(check_snapshot(&input.replace("app.example.org", host)).is_err());
        }
        for bad in [
            format!("{input}{entry}"),
            input.replace(&"a".repeat(32), "../test"),
            input.replace(&path.display().to_string(), "token"),
            format!("{input}token='secret'\n"),
            format!("{input}endpoint='https://example.org'\n"),
        ] {
            assert!(check_snapshot(&bad).is_err());
        }
        Ok(())
    }

    #[test]
    fn proxy_access_requires_exact_allowed_hosts_and_survives_restore() -> Result<()> {
        let prefix = "[http]\npublic_base_url='https://forge.example.org'\n[proxy]\nsuffixes='*.example.org'\n";
        let rule = "[[proxy.access]]\nhostname='a.example.org'\nallow=['192.0.2.0/24']\ndeny=['192.0.2.1/32']\n";
        let input = format!("{prefix}{rule}");
        let snapshot = toml::to_string(&parse(&input, &BTreeMap::new())?)?;
        let restored = parse(&snapshot, &BTreeMap::new())?;
        let lists = restored.proxy.access_lists()?;
        assert!(!lists["a.example.org"].permits("192.0.2.1".parse()?));
        assert!(lists["a.example.org"].permits("192.0.2.2".parse()?));
        assert!(!lists.contains_key("b.example.org"));
        for host in [
            "A.example.org",
            "a.example.org.",
            "*.example.org",
            "example.org",
            "b.example.net",
            "forge.example.org",
        ] {
            assert!(check_snapshot(&input.replace("a.example.org", host)).is_err());
        }
        for bad in [
            rule.to_owned(),
            format!("{input}{rule}"),
            input.replace("192.0.2.0/24", "private-value"),
            input.replace("allow=", "alloww="),
        ] {
            assert!(!format!("{:#}", check_snapshot(&bad).unwrap_err()).contains("private-value"));
        }
        let mut many = prefix.to_owned();
        for i in 0..129 {
            many.push_str(&rule.replace("a.example", &format!("a{i}.example")));
        }
        assert!(check_snapshot(&many).is_err());
        Ok(())
    }

    #[test]
    fn registry_targets_are_local_explicit_and_exact() -> Result<()> {
        let input = format!(
            r#"[[deploy.registry_targets]]
            server_id = "0192fe06-3509-7746-81f1-f46da83ea2b2"
            fingerprint = "SHA256:{}"
            repository = "registry.example.org/team/site"
        "#,
            "A".repeat(43)
        );
        let settings = parse(&input, &BTreeMap::new())?;
        assert_eq!(settings.deploy.registry_targets.len(), 1);
        let snapshot = toml::to_string(&settings)?;
        assert!(!snapshot.contains("registry_targets"));
        assert!(parse(&snapshot, &BTreeMap::new())?
            .deploy
            .registry_targets
            .is_empty());
        for bad in [
            input.repeat(2),
            input.replace("SHA256:", "sha256:"),
            input.replace("team/site", "team/*"),
            input.replace("registry.example.org", "docker.io"),
            input.replace("0192fe06", "abc"),
        ] {
            assert!(parse(&bad, &BTreeMap::new()).is_err());
        }
        Ok(())
    }

    #[test]
    fn reject_unknown_or_invalid_values_without_echoing_them() {
        for input in [
            "[http]\nport = 'private-value'",
            "[proxy]\nenabled = true",
            "[proxy]\nhsts_seconds = 63072001",
            "[proxy]\nglobal_rps = -1",
            "[proxy]\ndomain_rps = 4294967296",
            "[http]\npublic_base_url = 'https://private-value@host'",
            "[data]\nmaster_key = 'private-value'",
            "[data]\nreserve_mib = 0",
            "[data]\nreserve_mib = 4294967296",
            "api_token = 'private-value'",
            "[relay]\nbytes_per_second = 1024",
            "[relay]\narchive_retention_days = 3651",
            "[probes]\ninterval_seconds = 1",
            "[jobs]\nlog_retention_days = -1",
            "[jobs]\nlog_retention_days = 3651",
            "[import]\nmax_mib = 0",
            "[bench]\nmax_cents = 100001",
            "[acme]\ndirectory = 'http://private-value'",
            "[git_ssh]\nbind = '0.0.0.0:2222'",
            "[http]\nport = 'private-value",
        ] {
            let error = check_snapshot(input).unwrap_err();
            assert!(!format!("{error:#}").contains("private-value"));
        }
    }
}
