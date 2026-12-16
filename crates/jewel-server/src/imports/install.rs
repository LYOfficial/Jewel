// SPDX-License-Identifier: GPL-3.0-or-later
//! Bridge the bare-directory rename and the SQLite commit. Never infer
//! ownership from a target name, a public item ID or a copied marker alone.
use super::*;
use jewel_store::imports::InstallState;
use std::io::{ErrorKind, Write};

pub(crate) const MARKER: &str = "jewel-import-id";

fn stage(item: &ImportItemRecord) -> Result<PathBuf> {
    let mut path = directory().join("imports");
    for id in [&item.job_id, &item.id] {
        ensure!(uuid::Uuid::parse_str(id)?.to_string() == *id);
        path.push(id);
    }
    Ok(path)
}

fn present(path: &FsPath) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(!m.is_symlink());
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn reconcile(item: &ImportItemRecord, nonce: &str, state: InstallState) -> Result<()> {
    let target = bare_repo_path(&directory(), &item.target_owner, &item.target_name)?;
    let stage = stage(item)?;
    let marker = target.join(MARKER);
    let witness = stage.join(MARKER);
    for dir in ["repos", "imports"] {
        present(&directory().join(dir))?;
    }
    present(target.parent().unwrap())?;
    present(stage.parent().unwrap())?;
    present(&stage)?;
    if state == InstallState::Staging {
        return Ok(());
    }
    let published = state == InstallState::Published;
    if !present(&target)? {
        ensure!(!published);
        return Ok(());
    }
    ensure!(target.is_dir());
    if !present(&marker)? {
        // A second crash may have occurred just after unmarking a committed repo.
        ensure!(published && target.join("HEAD").is_file() && target.join("objects").is_dir());
        return Ok(());
    }
    let meta = fs::symlink_metadata(&marker)?;
    ensure!(meta.is_file() && meta.len() == 64 && fs::read_to_string(&marker)? == nonce);
    if published {
        ensure!(target.join("HEAD").is_file() && target.join("objects").is_dir());
        fs::remove_file(marker)?;
    } else {
        // Only move back the directory whose private pre-rename link survived.
        // A copied/restored marker without that proof needs human inspection.
        ensure!(present(&witness)? && same_file::is_same_file(&witness, &marker)?);
        let repo = stage.join("repo");
        ensure!(!present(&repo)?);
        fs::rename(target, repo)?;
    }
    Ok(())
}

async fn resolve(store: &Store, id: &str) -> Result<()> {
    let mut cleanup = None;
    store
        .resolve_import_install(id, |item, nonce, state| {
            reconcile(item, nonce, state).map_err(|_| StoreError::Conflict)?;
            cleanup = Some((
                stage(item).map_err(|_| StoreError::Conflict)?,
                nonce.to_owned(),
            ));
            Ok(())
        })
        .await?;
    if let Some((stage, nonce)) = cleanup {
        // The potentially large deletion is outside the SQLite writer lock.
        tokio::task::spawn_blocking(move || {
            // A cancelled Git process may still be releasing its last handle.
            // Retry only private staging, never the public destination.
            for retry in 0..=5 {
                match fs::remove_dir_all(&stage) {
                    Ok(()) => break,
                    Err(e) if e.kind() == ErrorKind::NotFound && !stage.try_exists()? => break,
                    Err(e) if retry == 5 => return Err(e),
                    Err(_) => std::thread::sleep(Duration::from_millis(20 << retry)),
                }
            }
            let _ = fs::remove_dir(stage.parent().unwrap());
            Ok::<_, std::io::Error>(())
        })
        .await??;
        store.finish_import_install(id, &nonce).await?;
    }
    Ok(())
}

pub(crate) async fn recover(store: &Store) -> Result<()> {
    let _guard = INSTALL.lock().await;
    for id in store.pending_import_installs().await? {
        if resolve(store, &id).await.is_err() {
            tracing::warn!(item=%id, "import install needs inspection; preserving evidence");
        }
    }
    Ok(())
}

pub(super) async fn begin(store: &Store, item: &ImportItemRecord) -> Result<(PathBuf, String)> {
    let _guard = INSTALL.lock().await;
    resolve(store, &item.id).await?;
    let stage = stage(item)?;
    present(&directory().join("imports"))?;
    present(stage.parent().unwrap())?;
    let target = bare_repo_path(&directory(), &item.target_owner, &item.target_name)?;
    ensure!(!present(&target)?);
    let nonce = hex::encode(rand::random::<[u8; 32]>());
    store.begin_import_install(&item.id, &nonce).await?;
    if present(&stage)? {
        tokio::fs::remove_dir_all(&stage).await?;
    }
    fs::create_dir_all(&stage)?;
    Ok((stage, nonce))
}

pub(super) async fn finish(store: &Store, id: &str) -> Result<()> {
    let _guard = INSTALL.lock().await;
    resolve(store, id).await
}

pub(super) async fn publish(
    store: &Store,
    item: &ImportItemRecord,
    nonce: &str,
    publication: Publication,
) -> Result<()> {
    let _guard = INSTALL.lock().await;
    let target = bare_repo_path(&directory(), &item.target_owner, &item.target_name)?;
    let parent = target.parent().unwrap();
    present(&directory().join("repos"))?;
    present(parent)?;
    ensure!(!present(&target)?);
    require_space(0)?;
    fs::create_dir_all(parent)?;
    let stage = stage(item)?;
    let repo = stage.join("repo");
    let witness = stage.join(MARKER);
    let mut file = fs::File::create_new(&witness)?;
    file.write_all(nonce.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::hard_link(witness, repo.join(MARKER))?;
    store.prepare_import_install(&item.id, nonce).await?;
    store
        .publish_import(item, nonce, publication, || {
            if !matches!(fs::symlink_metadata(&target), Err(e) if e.kind() == ErrorKind::NotFound) {
                return Err(StoreError::Conflict);
            }
            fs::rename(&repo, &target).map_err(|_| StoreError::Conflict)
        })
        .await?;
    Ok(())
}
