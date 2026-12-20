// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline snapshots: a single writer lock covers both SQLite and bare Git.
use super::{bare_repo_path, config, data_path, ensure_data_dir, Store};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const LOCK: &str = ".jewel.lock";
const CONFIG: &str = "jewel.restored.toml";
pub(super) const RESTORE: &str = ".restore-in-progress";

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
    ensure!(
        !root.join(RESTORE).try_exists()?,
        "incomplete restore; preserve this directory and restore to a fresh volume"
    );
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
        format: 3,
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
    let path = input.join("manifest.json");
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "invalid backup manifest"
    );
    let manifest: Manifest = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        matches!(manifest.format, 1..=3)
            && manifest.database == "jewel.db"
            && manifest.repositories == input.join("repos").try_exists()?,
        "unrecognized or incomplete backup"
    );
    let stage = Stage::new(root)?;
    let mut files = BTreeMap::new();
    copy_tree(input, &stage.0, Path::new("jewel.db"), &mut files)?;
    if manifest.repositories {
        copy_tree(input, &stage.0, Path::new("repos"), &mut files)?;
    }
    if manifest.format == 3 {
        ensure!(
            fs::symlink_metadata(input.join(CONFIG))?.is_file(),
            "invalid configuration snapshot"
        );
        copy_tree(input, &stage.0, Path::new(CONFIG), &mut files)?;
    }
    if manifest.format >= 2 {
        ensure!(files == manifest.sha256, "backup checksum mismatch");
    } else {
        eprintln!("legacy v1 snapshot has no checksums; checking SQLite and Git integrity");
    }
    if manifest.format == 3 {
        config::check_snapshot(&fs::read_to_string(stage.0.join(CONFIG))?)?;
    }
    let snapshot = stage.0.join("jewel.db");
    let repos = Store::offline_snapshot(&snapshot, None).await?;
    verify_repos(&stage.0, &repos)?;
    Store::preflight_migrations(&snapshot).await?;
    Store::pause_restored_webhooks(&snapshot).await?;
    // Fail closed across the activation renames, including after an abrupt exit.
    let marker = root.join(RESTORE);
    File::create_new(&marker)?.sync_all()?;
    if manifest.repositories {
        fs::rename(stage.0.join("repos"), root.join("repos"))?;
    }
    // Keep the old host's listeners and paths inert until an operator reviews them.
    if manifest.format == 3 {
        fs::rename(stage.0.join(CONFIG), root.join(CONFIG))?;
    }
    fs::rename(snapshot, db)?;
    fs::remove_file(marker)?;
    println!(
        "restored {} repositories; supply the original master key before startup",
        repos.len()
    );
    if manifest.format == 3 {
        println!("review {CONFIG} in the data directory; it is not activated automatically");
    }
    Ok(())
}
