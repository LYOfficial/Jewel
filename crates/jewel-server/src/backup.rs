// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline snapshots: a single writer lock covers both SQLite and bare Git.
use super::{bare_repo_path, config, data_path, ensure_data_dir, Store};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const LOCK: &str = ".jewel.lock";
const CONFIG: &str = "jewel.restored.toml";
const RESTORE: &str = ".restore-in-progress";
// Older servers refuse *any* file at this path before they open SQLite. An
// empty file still means interrupted restore. Only an atomic, exact format
// receipt permits new servers to open a volume with recycle-bin history.
const FORMAT4: &[u8] = b"Jewel volume v4: repository trash\n";

pub(super) fn volume_v4(root: &Path) -> Result<bool> {
    let path = root.join(RESTORE);
    if !super::imports::install::present(&path)? {
        return Ok(false);
    }
    let meta = fs::symlink_metadata(&path)?;
    ensure!(
        meta.is_file()
            && meta.len() == FORMAT4.len() as u64
            && fs::read(path)? == FORMAT4
            && fs::symlink_metadata(root.join("jewel.db"))?.is_file(),
        "incomplete restore; preserve this directory and restore to a fresh volume"
    );
    Ok(true)
}

fn publish_v4(root: &Path, restoring: bool) -> Result<()> {
    let mut receipt = tempfile::NamedTempFile::new_in(root)?;
    receipt.write_all(FORMAT4)?;
    receipt.as_file().sync_all()?;
    let target = root.join(RESTORE);
    if restoring {
        receipt.persist(target)?;
    } else {
        receipt.persist_noclobber(target)?;
    }
    super::repository_rename::sync(root)
}

pub(super) fn seal_volume(root: &Path) -> Result<()> {
    if volume_v4(root)? {
        return super::repository_rename::sync(root);
    }
    publish_v4(root, false)
}

pub fn lock_data() -> Result<File> {
    ensure_data_dir()?;
    let root = data_path();
    let root = root.parent().unwrap();
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(LOCK))?;
    lock.try_lock()
        .context("data directory in use; stop Jewel first")?;
    volume_v4(root)?;
    Ok(lock)
}

struct Stage(PathBuf);
impl Stage {
    fn new(parent: &Path) -> Result<Self> {
        let path = parent.join(format!(".jewel-stage-{}", uuid::Uuid::now_v7()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    format: u32,
    database: String,
    repositories: bool,
    #[serde(default)]
    sha256: BTreeMap<String, String>,
}

fn hash(file: &Path) -> Result<String> {
    let mut source = File::open(file)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 16384];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(hex::encode(digest.finalize()))
}

// Walk actual entries, never paths supplied by the manifest. Include empty
// directories (notably objects/ and refs/ on a freshly initialized repo).
fn copy_tree(
    from: &Path,
    to: &Path,
    relative: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    let source = from.join(relative);
    let target = to.join(relative);
    let ty = fs::symlink_metadata(&source)?.file_type();
    let key = relative
        .to_str()
        .context("expected UTF-8 repository path")?
        .replace(std::path::MAIN_SEPARATOR, "/");
    if relative.components().count() == 3 && relative.starts_with("repos") {
        ensure!(
            !super::repository_rename::reserved(key.rsplit('/').next().unwrap()),
            "pending repository rename: recover before backup or restore"
        );
        ensure!(!super::repository_creation::is_stage_name(key.rsplit('/').next().unwrap()),
            "pending repository creation: recover or inspect the repository before backup or restore");
    }
    // Snapshotting repos/ alone would discard the private hard-link proof
    // under imports/. Recover first, including for pre-journal markers.
    if relative.components().count() == 4 && relative.starts_with("repos") {
        ensure!(
            !key.rsplit('/')
                .next()
                .is_some_and(super::default_branch::reserved),
            "pending default branch change: recover before backup or restore"
        );
        ensure!(
            !key.rsplit('/')
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case(super::imports::MARKER)),
            "pending import marker: recover or inspect the import before backup or restore"
        );
    }
    if ty.is_dir() {
        fs::create_dir(&target)?;
        files.insert(format!("{key}/"), String::new());
        for entry in fs::read_dir(source)? {
            copy_tree(from, to, &relative.join(entry?.file_name()), files)?;
        }
    } else {
        ensure!(ty.is_file(), "unsupported link or special file: {key}");
        fs::copy(source, &target)?;
        files.insert(key, hash(&target)?);
    }
    Ok(())
}

fn verify_repos(root: &Path, repos: &[(String, String)]) -> Result<()> {
    for (owner, name) in repos {
        let dir = bare_repo_path(root, owner, name)?;
        ensure!(
            dir.join("HEAD").is_file() && dir.join("objects").is_dir(),
            "missing repository {owner}/{name}"
        );
        let status = Command::new("git")
            .arg("--git-dir")
            .arg(dir)
            .args(["fsck", "--connectivity-only", "--no-dangling"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()?;
        ensure!(
            status.success(),
            "repository integrity check failed: {owner}/{name}"
        );
    }
    Ok(())
}

pub async fn preflight() -> Result<()> {
    let db = data_path();
    if db.try_exists()? {
        let stage = Stage::new(db.parent().unwrap())?;
        let temp = stage.0.join("jewel.db");
        Store::offline_snapshot(&db, Some(&temp)).await?;
        ensure!(
            volume_v4(db.parent().unwrap())? || !Store::has_trash_history(&temp).await?,
            "missing v4 volume receipt"
        );
        Store::preflight_migrations(&temp)
            .await
            .context("migration preflight failed; original database not migrated")?;
    }
    Ok(())
}

pub async fn create(output: &Path) -> Result<()> {
    let _lock = lock_data()?;
    let db = data_path();
    let root = db.parent().unwrap();
    ensure!(db.is_file(), "no existing Jewel database");
    ensure!(!output.try_exists()?, "backup destination already exists");
    let parent = output.parent().context("missing backup parent")?;
    fs::create_dir_all(parent)?;
    let stage = Stage::new(parent)?;
    let repositories = root.join("repos").try_exists()?;
    if repositories {
        ensure!(
            !stage
                .0
                .canonicalize()?
                .starts_with(root.join("repos").canonicalize()?),
            "backup must be outside repos/"
        );
    }
    let snapshot = stage.0.join("jewel.db");
    let repos = Store::offline_snapshot(&db, Some(&snapshot)).await?;
    let sealed = volume_v4(root)?;
    ensure!(
        sealed || !Store::has_trash_history(&snapshot).await?,
        "missing v4 volume receipt"
    );
    let mut sha256 = BTreeMap::from([("jewel.db".to_owned(), hash(&snapshot)?)]);
    let settings = config::snapshot()?;
    config::check_snapshot(&settings)?;
    fs::write(stage.0.join(CONFIG), settings)?;
    sha256.insert(CONFIG.into(), hash(&stage.0.join(CONFIG))?);
    if repositories {
        copy_tree(root, &stage.0, Path::new("repos"), &mut sha256)?;
    }
    verify_repos(&stage.0, &repos)?;
    let manifest = Manifest {
        format: if sealed { 4 } else { 3 },
        database: "jewel.db".into(),
        repositories,
        sha256,
    };
    fs::write(
        stage.0.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    fs::rename(&stage.0, output)?;
    println!(
        "backup created at {} ({} repositories); keep the master key separately",
        output.display(),
        repos.len()
    );
    Ok(())
}

#[derive(Serialize)]
struct Verification {
    format: u32,
    repositories: usize,
    #[serde(skip)]
    has_repository_dir: bool,
    checksums: bool,
    settings: bool,
    master_key_samples: Option<usize>,
}

// Both commands rehearse exactly the same restore through migration and
// webhook quarantine. Only restore can publish the resulting files.
async fn prepare_restore(input: &Path, stage: &Path) -> Result<Verification> {
    let path = input.join("manifest.json");
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "invalid backup manifest"
    );
    let manifest: Manifest = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        matches!(manifest.format, 1..=4)
            && manifest.database == "jewel.db"
            && manifest.repositories == input.join("repos").try_exists()?,
        "unrecognized or incomplete backup"
    );
    let mut files = BTreeMap::new();
    copy_tree(input, stage, Path::new("jewel.db"), &mut files)?;
    if manifest.repositories {
        copy_tree(input, stage, Path::new("repos"), &mut files)?;
    }
    if manifest.format >= 3 {
        ensure!(
            fs::symlink_metadata(input.join(CONFIG))?.is_file(),
            "invalid configuration snapshot"
        );
        copy_tree(input, stage, Path::new(CONFIG), &mut files)?;
    }
    if manifest.format >= 2 {
        ensure!(files == manifest.sha256, "backup checksum mismatch");
    } else {
        eprintln!("legacy v1 snapshot has no checksums; checking SQLite and Git integrity");
    }
    if manifest.format >= 3 {
        config::check_snapshot(&fs::read_to_string(stage.join(CONFIG))?)?;
    }
    let snapshot = stage.join("jewel.db");
    let repos = Store::offline_snapshot(&snapshot, None).await?;
    ensure!(
        manifest.format == 4 || !Store::has_trash_history(&snapshot).await?,
        "repository trash requires format 4"
    );
    verify_repos(stage, &repos)?;
    Store::preflight_migrations(&snapshot).await?;
    Store::pause_restored_webhooks(&snapshot).await?;
    Ok(Verification {
        format: manifest.format,
        repositories: repos.len(),
        has_repository_dir: manifest.repositories,
        checksums: manifest.format >= 2,
        settings: manifest.format >= 3,
        master_key_samples: None,
    })
}

pub async fn verify(
    input: &Path,
    scratch: Option<&Path>,
    check_key: bool,
    json: bool,
) -> Result<()> {
    let key = check_key
        .then(super::configured_master_key)
        .transpose()
        .context("a valid JEWEL_MASTER_KEY is required for --check-key")?;
    let input = input.canonicalize().context("cannot locate backup")?;
    // Canonicalize for the containment check only. Git for Windows does not
    // accept the verbatim path prefix returned by canonicalize as --git-dir.
    let scratch = scratch
        .map(Path::to_owned)
        .unwrap_or_else(std::env::temp_dir);
    let resolved = scratch
        .canonicalize()
        .context("cannot locate scratch directory")?;
    ensure!(
        !resolved.starts_with(&input),
        "scratch directory must be outside the backup"
    );
    let mut temporary = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary.permissions(fs::Permissions::from_mode(0o700));
    }
    let stage = temporary.prefix(".jewel-verify-").tempdir_in(scratch)?;
    let result: Result<Verification> = async {
        let mut report = prepare_restore(&input, stage.path()).await?;
        if let Some(key) = key {
            let samples =
                Store::diagnose_database_samples(&stage.path().join("jewel.db"), Some(&key))
                    .await?
                    .context("master key check failed on the backup")?;
            report.master_key_samples = Some(samples);
        }
        Ok(report)
    }
    .await;
    stage
        .close()
        .context("could not remove temporary backup copy")?;
    let report = result?;
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!(
            "Backup v{}: {} repositories. SQLite, Git and restore rehearsal passed.",
            report.format, report.repositories
        );
        println!(
            "Checksums: {}. Settings: {}.",
            if report.checksums {
                "verified"
            } else {
                "absent"
            },
            if report.settings {
                "validated"
            } else {
                "absent"
            }
        );
        match report.master_key_samples {
            None => println!("Master key not checked. Use --check-key to check stored samples."),
            Some(0) => println!("No encrypted samples available to confirm the master key."),
            Some(n) => println!("Master key authenticated {n} credential samples."),
        }
    }
    Ok(())
}

pub async fn restore(input: &Path) -> Result<()> {
    let _lock = lock_data()?;
    let db = data_path();
    let root = db.parent().unwrap();
    for entry in fs::read_dir(root)? {
        ensure!(
            entry?.file_name() == LOCK,
            "restore requires a fresh, empty data directory"
        );
    }
    let stage = Stage::new(root)?;
    let report = prepare_restore(input, &stage.0).await?;
    let snapshot = stage.0.join("jewel.db");
    // Fail closed across the activation renames, including after an abrupt exit.
    let marker = root.join(RESTORE);
    File::create_new(&marker)?.sync_all()?;
    super::repository_rename::sync(root)?;
    if report.has_repository_dir {
        fs::rename(stage.0.join("repos"), root.join("repos"))?;
    }
    // Keep the old host's listeners and paths inert until an operator reviews them.
    if report.settings {
        fs::rename(stage.0.join(CONFIG), root.join(CONFIG))?;
    }
    fs::rename(snapshot, &db)?;
    if report.format == 4 {
        publish_v4(root, true)?;
    } else {
        fs::remove_file(marker)?;
    }
    println!(
        "restored {} repositories; supply the original master key before startup",
        report.repositories
    );
    if report.settings {
        println!("review {CONFIG} in the data directory; it is not activated automatically");
    }
    Ok(())
}
