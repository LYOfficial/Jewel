// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep new bare repositories private until the SQLite publication is known.
use super::*;
use anyhow::ensure;
use imports::install::{mark_bare, move_bare, present, reconcile_bare};
use jewel_store::{imports::InstallState, RepositoryCreation, RepositoryRecord};
use std::fs;

const PREFIX: &str = ".jewel-create-";

fn valid_nonce(nonce: &str) -> bool {
    nonce.len() == 64 && nonce.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(super) fn is_stage_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(valid_nonce)
}

fn paths(intent: &RepositoryCreation) -> Result<(PathBuf, PathBuf)> {
    ensure!(valid_nonce(&intent.nonce));
    let root = &config::get().data.dir;
    let target = bare_repo_path(root, &intent.owner, &intent.name)?;
    present(&root.join("repos"))?;
    let parent = target.parent().unwrap();
    present(parent)?;
    let stage = parent.join(format!("{PREFIX}{}", intent.nonce));
    Ok((target, stage))
}

fn prepare(intent: &RepositoryCreation) -> Result<()> {
    let (target, stage) = paths(intent)?;
    ensure!(!present(&target)?);
    fs::create_dir_all(target.parent().unwrap())?;
    let dir = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(dir, 0o700);
    dir.create(&stage)?;
    let repo = stage.join("repo");
    jewel_git::init_bare_at(&repo, &intent.default_branch)?;
    ensure!(git_ssh::default_ref(&repo)? == format!("refs/heads/{}", intent.default_branch));
    mark_bare(&stage, &intent.nonce)
}

fn verify_bare(repo: &FsPath, stage: &FsPath, intent: &RepositoryCreation) -> Result<()> {
    ensure!(present(repo)? && repo.is_dir());
    let head = fs::symlink_metadata(repo.join("HEAD"))?;
    ensure!(
        head.is_file()
            && head.len() <= 1024
            && fs::symlink_metadata(repo.join("objects"))?.is_dir()
    );
    ensure!(git_ssh::default_ref(repo)? == format!("refs/heads/{}", intent.default_branch));
    let marker = repo.join(imports::MARKER);
    let witness = stage.join(imports::MARKER);
    let meta = fs::symlink_metadata(&marker)?;
    ensure!(meta.is_file() && meta.len() == 64 && present(&witness)?);
    ensure!(
        same_file::is_same_file(&marker, witness)? && fs::read_to_string(marker)? == intent.nonce
    );
    Ok(())
}

fn install(intent: &RepositoryCreation) -> Result<(), StoreError> {
    let (target, stage) = paths(intent).map_err(|_| StoreError::Conflict)?;
    let repo = stage.join("repo");
    if !matches!(present(&target), Ok(false))
        || !matches!(present(&stage), Ok(true))
        || verify_bare(&repo, &stage, intent).is_err()
    {
        return Err(StoreError::Conflict);
    }
    data_disk::journal(&repo)?;
    move_bare(&repo, &target).map_err(|_| StoreError::Conflict)
}

// A template-free git init has a small, bounded layout. Never recursively
// delete arbitrary files from a damaged stage or a repo that received data.
fn check_empty_layout(repo: &FsPath) -> Result<()> {
    for (dir, children) in [
        ("", &["objects", "refs"][..]),
        ("objects", &["info", "pack"]),
        ("refs", &["heads", "tags"]),
    ] {
        let path = repo.join(dir);
        if !present(&path)? {
            continue;
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("unexpected Git entry")?;
            if dir.is_empty() && matches!(name, "HEAD" | "config" | imports::MARKER) {
                ensure!(entry.file_type()?.is_file());
            } else {
                ensure!(children.contains(&name) && entry.file_type()?.is_dir());
                if !dir.is_empty() {
                    ensure!(fs::read_dir(entry.path())?.next().is_none());
                }
            }
        }
    }
    Ok(())
}

fn check_stage(stage: &FsPath, intent: &RepositoryCreation, published: bool) -> Result<()> {
    if !present(stage)? {
        return Ok(());
    }
    let repo = stage.join("repo");
    let witness = stage.join(imports::MARKER);
    for entry in fs::read_dir(stage)? {
        let path = entry?.path();
        ensure!(path == witness || path == repo);
    }
    if present(&witness)? {
        let meta = fs::symlink_metadata(&witness)?;
        ensure!(
            meta.is_file() && meta.len() == 64 && fs::read_to_string(&witness)? == intent.nonce
        );
    }
    if present(&repo)? {
        ensure!(!published && repo.is_dir());
        check_empty_layout(&repo)?;
        if present(&repo.join(imports::MARKER))? {
            verify_bare(&repo, stage, intent)?;
        }
    }
    Ok(())
}

fn cleanup(stage: &FsPath) -> Result<()> {
    let repo = stage.join("repo");
    if present(&repo)? {
        // Remove the repository-side link first. A restart after any of the
        // following unlinks must not require an already removed HEAD or objects.
        let marker = repo.join(imports::MARKER);
        if present(&marker)? {
            fs::remove_file(marker)?;
        }
        for dir in [
            "objects/info",
            "objects/pack",
            "refs/heads",
            "refs/tags",
            "refs",
            "objects",
        ] {
            let path = repo.join(dir);
            if present(&path)? {
                fs::remove_dir(path)?;
            }
        }
        for file in ["HEAD", "config"] {
            let path = repo.join(file);
            if present(&path)? {
                fs::remove_file(path)?;
            }
        }
        fs::remove_dir(repo)?;
    }
    let witness = stage.join(imports::MARKER);
    if present(&witness)? {
        fs::remove_file(witness)?;
    }
    fs::remove_dir(stage)?;
    Ok(())
}

// Called with INSTALL held, never by scanning a user's repository directory.
async fn resolve(store: &Store, id: &str) -> Result<()> {
    let intent = store
        .resolve_repository_creation(id, |intent, published| {
            let (target, stage) = paths(intent).map_err(|_| StoreError::Conflict)?;
            check_stage(&stage, intent, published).map_err(|_| StoreError::Conflict)?;
            if present(&target).map_err(|_| StoreError::Conflict)?
                && (!published
                    || present(&target.join(imports::MARKER)).map_err(|_| StoreError::Conflict)?)
            {
                verify_bare(&target, &stage, intent).map_err(|_| StoreError::Conflict)?;
                if !published {
                    check_empty_layout(&target).map_err(|_| StoreError::Conflict)?;
                }
            }
            let state = if published {
                InstallState::Published
            } else {
                InstallState::Unpublished
            };
            reconcile_bare(&target, &stage, &intent.nonce, state).map_err(|_| StoreError::Conflict)
        })
        .await?;
    if let Some(intent) = intent {
        let (_, stage) = paths(&intent)?;
        if present(&stage)? {
            cleanup(&stage)?;
        }
        store.finish_repository_creation(&intent).await?;
    }
    Ok(())
}

pub(super) async fn recover(store: &Store) -> Result<()> {
    let _guard = imports::INSTALL.lock().await;
    for id in store.pending_repository_creations().await? {
        if resolve(store, &id).await.is_err() {
            tracing::warn!(repository=%id, "repository creation needs inspection; preserving evidence");
        }
    }
    Ok(())
}

fn failure() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error":"repository_publication_failed"})),
    )
        .into_response()
}

pub(super) async fn create(
    store: &Store,
    session: Option<&str>,
    request: CreateRepositoryRequest,
) -> Result<RepositoryRecord, Response> {
    let guard = imports::INSTALL.lock().await;
    let root = &config::get().data.dir;
    let target = bare_repo_path(root, &request.owner, &request.name)
        .map_err(|_| git_edit_error(GitError::InvalidPath))?;
    for dir in [root.join("repos"), target.parent().unwrap().to_owned()] {
        if present(&dir).map_err(|_| store_error(StoreError::Conflict))? && !dir.is_dir() {
            return Err(store_error(StoreError::Conflict));
        }
    }
    if !matches!(present(&target), Ok(false)) {
        return Err(store_error(StoreError::Conflict));
    }
    data_disk::new_repository(&target).map_err(git_edit_error)?;
    let intent = store
        .begin_repository_creation(
            session,
            &request.owner,
            &request.name,
            &request.default_branch,
            &request.visibility,
        )
        .await
        .map_err(store_error)?;
    // A cancelled request must not release the install lock while Git is still running.
    let (_guard, intent, staged) = tokio::task::spawn_blocking(move || {
        let staged = prepare(&intent);
        (guard, intent, staged)
    })
    .await
    .map_err(|_| failure())?;
    let result = if staged.is_ok() {
        store
            .publish_repository(&intent, session, || install(&intent))
            .await
            .map_err(|error| match error {
                StoreError::Database(_) => failure(),
                other => store_error(other),
            })
    } else {
        Err(failure())
    };
    if resolve(store, &intent.id).await.is_err() {
        tracing::warn!(repository=%intent.id, "repository creation needs inspection; preserving evidence");
        return Err(failure());
    }
    result
}
