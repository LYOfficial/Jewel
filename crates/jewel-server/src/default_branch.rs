// SPDX-License-Identifier: GPL-3.0-or-later
//! Switch a files-backend bare HEAD while Git holds both branch locks. SQLite
//! is authoritative after interruption; never reconstruct or move either tip.
use super::*;
use anyhow::ensure;
use imports::install::present;
use jewel_store::default_branch::{DefaultBranchChange, Intent, Snapshot};
use std::{fs, io::Write};

const MARKER: &str = "jewel-default-pending";
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub(super) fn reserved(name: &str) -> bool {
    name.eq_ignore_ascii_case(MARKER)
}

pub(super) fn visible(repo: &FsPath) -> bool {
    matches!(present(&repo.join(MARKER)), Ok(false))
}

pub(super) fn valid(branch: &str) -> bool {
    branch.chars().count() <= 128
        && branch.split('/').all(|part| part.len() <= 250)
        && !branch.chars().any(char::is_whitespace)
        && !branch.starts_with('-')
        && !matches!(branch, "HEAD" | "agent")
        && !branch.starts_with("agent/")
        && jewel_git::validate_branch(branch).is_ok()
}

fn path(owner: &str, name: &str) -> Result<PathBuf> {
    let root = &config::get().data.dir;
    let repo = bare_repo_path(root, owner, name)?;
    for dir in [
        root.join("repos"),
        repo.parent().unwrap().to_owned(),
        repo.clone(),
        repo.join("objects"),
        repo.join("refs"),
    ] {
        ensure!(fs::symlink_metadata(dir)?.is_dir());
    }
    ensure!(!present(&repo.join(imports::MARKER))?);
    Ok(repo)
}

fn contents(file: &FsPath) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(file)?;
    ensure!(metadata.is_file() && metadata.len() <= 1024);
    Ok(fs::read(file)?)
}

fn reference(branch: &str) -> Vec<u8> {
    format!("ref: refs/heads/{branch}\n").into_bytes()
}

fn sync_dir(_dir: &FsPath) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(_dir)?.sync_all()?;
    Ok(())
}

fn replace(repo: &FsPath, intent: &Intent) -> Result<()> {
    let head = repo.join("HEAD");
    ensure!(contents(&head)? == reference(&intent.previous));
    let stage = repo.join(MARKER);
    fs::create_dir(&stage)?;
    let old = stage.join(format!("{}.old", intent.nonce));
    let new = stage.join(format!("{}.new", intent.nonce));
    let next = stage.join(format!("{}.next", intent.nonce));
    fs::hard_link(&head, &old)?;
    let mut file = fs::File::create_new(&new)?;
    file.set_permissions(fs::metadata(&head)?.permissions())?;
    file.write_all(&reference(&intent.target))?;
    file.sync_all()?;
    drop(file);
    // The independent witness survives rename, including a failed SQL COMMIT.
    fs::hard_link(&new, &next)?;
    sync_dir(&stage)?;
    sync_dir(repo)?;
    ensure!(same_file::is_same_file(&old, &head)?);
    fs::rename(next, &head)?;
    sync_dir(repo)?;
    sync_dir(&stage)?;
    ensure!(same_file::is_same_file(new, head)?);
    Ok(())
}

fn reconcile(repo: &FsPath, intent: &Intent) -> Result<()> {
    ensure!(intent.nonce.len() == 64 && intent.nonce.bytes().all(|c| c.is_ascii_hexdigit()));
    ensure!(valid(&intent.previous) && valid(&intent.target) && intent.previous != intent.target);
    let head = repo.join("HEAD");
    let stage = repo.join(MARKER);
    let before = reference(&intent.previous);
    let after = reference(&intent.target);
    let expected = if intent.committed { &after } else { &before };
    if !present(&stage)? {
        ensure!(&contents(&head)? == expected);
        return sync_dir(repo);
    }
    let old = stage.join(format!("{}.old", intent.nonce));
    let new = stage.join(format!("{}.new", intent.nonce));
    let next = stage.join(format!("{}.next", intent.nonce));
    for entry in fs::read_dir(&stage)? {
        let entry = entry?;
        ensure!(entry.file_type()?.is_file() && [&old, &new, &next].contains(&&entry.path()));
    }
    let current = contents(&head)?;
    if present(&old)? {
        ensure!(contents(&old)? == before);
    }
    if present(&new)? {
        // A short write can stop in the middle of a UTF-8 branch name.
        let text = contents(&new)?;
        ensure!(
            text == after || (!intent.committed && current == before && after.starts_with(&text))
        );
    }
    if present(&next)? {
        ensure!(same_file::is_same_file(&next, &new)?);
    }
    if current == after {
        if !intent.committed {
            ensure!(same_file::is_same_file(&head, &new)? && !present(&next)?);
            fs::rename(&old, &head)?;
        } else if present(&new)? {
            ensure!(same_file::is_same_file(&head, &new)?);
        }
    } else if present(&old)? {
        ensure!(same_file::is_same_file(&head, &old)?);
    }
    ensure!(&contents(&head)? == expected);
    sync_dir(repo)?;
    for item in [next, new, old] {
        if present(&item)? {
            fs::remove_file(item)?;
        }
    }
    fs::remove_dir(stage)?;
    sync_dir(repo)
}

async fn resolve(store: &Store, repo: &FsPath, nonce: &str) -> Result<(), StoreError> {
    store
        .resolve_default(nonce, |i| {
            if !matches!(path(&i.owner,&i.name),Ok(dir) if dir==repo) {
                return Err(StoreError::Conflict);
            }
            reconcile(repo, i).map_err(|_| StoreError::Conflict)
        })
        .await
}

fn recover_one(store: &Store, i: &Intent) -> Result<()> {
    let repo = path(&i.owner, &i.name)?;
    let Some(_lease) = RepositoryPath::open(repo.clone()) else {
        return Ok(());
    };
    // The data root has a single owner. Never race an active publisher, even
    // between the reservation and the creation of the first witness.
    let Ok(_guard) = git_ssh::Seed::reserve(&repo) else {
        return Ok(());
    };
    let runtime = tokio::runtime::Handle::current();
    if visible(&repo) {
        // Either the first mkdir or the final SQL cleanup was interrupted.
        // No HEAD mutation is allowed here; the tips may already have moved.
        return Ok(runtime.block_on(resolve(store, &repo, &i.nonce))?);
    }
    jewel_git::with_branch_pair(
        &repo,
        (&i.previous, &i.previous_oid),
        (&i.target, &i.target_oid),
        |locked| {
            runtime
                .block_on(resolve(store, locked, &i.nonce))
                .map_err(|_| GitError::CasRejected)
        },
    )?;
    Ok(())
}

pub(super) async fn recover(store: &Store) -> Result<()> {
    for i in store.pending_defaults().await? {
        let store = store.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            if let Err(error) = recover_one(&store, &i) {
                // A marked repository is already fenced from Git and browsing.
                // Without that barrier we cannot safely serve an ambiguous HEAD.
                if visible(&path(&i.owner, &i.name)?) {
                    return Err(error);
                }
                tracing::warn!(repository=%i.repository_id, "default branch needs inspection; preserving evidence");
            }
            Ok(())
        }).await??;
    }
    Ok(())
}

fn failure(error: StoreError) -> Response {
    let (status, code) = match error {
        StoreError::Conflict => (StatusCode::CONFLICT, "default_branch_changed"),
        StoreError::InvalidTransition(ref code) => (StatusCode::CONFLICT, code.as_str()),
        StoreError::Database(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "default_branch_unconfirmed",
        ),
        other => return store_error(other),
    };
    api_error::response(status, code)
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    target: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct DefaultBranchReceipt {
    change: DefaultBranchChange,
    revision: String,
}

fn authorize(auth: &server_access::Session, headers: &HeaderMap) -> Result<ReplayReader, Response> {
    ReplayReader::capture(Some(server_access::member_session(auth, headers)?)).map_err(failure)
}

/// Preview two existing direct branches. Only the project owner or a human superadmin may switch.
#[utoipa::path(get, path="/api/v1/repositories/{id}/default-branch", operation_id="preview_default_branch", tag="Repositories", params(Target),
    responses((status=200,body=DefaultBranchChange),(status=400,description="Invalid branch"),(status=409,description="Missing or changed branch"),(status=429,description="Busy")))]
pub(super) async fn preview(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(query): Query<Target>,
) -> Result<Response, Response> {
    let reader = authorize(&auth, &headers)?;
    let before = store
        .default_snapshot(&reader, &id)
        .await
        .map_err(failure)?;
    let target = query.target;
    if !valid(&target) || !valid(&before.default_branch) || target == before.default_branch {
        return Err(store_error(StoreError::InvalidValue(
            "default branch".into(),
        )));
    }
    let slot = SLOTS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS.into_response())?;
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        let _slot = slot;
        let repo =
            RepositoryPath::open(path(&before.owner, &before.name)?).context("repository busy")?;
        ensure!(
            visible(&repo) && contents(&repo.join("HEAD"))? == reference(&before.default_branch)
        );
        let old = branch_head(&repo, &before.default_branch)?;
        let new = branch_head(&repo, &target)?;
        Ok((before, target, old, new))
    })
    .await;
    let current = store
        .default_snapshot(&reader, &id)
        .await
        .map_err(failure)?;
    let Ok(Ok((before, target, previous_oid, target_oid))) = result else {
        return Err(failure(StoreError::Conflict));
    };
    if current != before {
        return Err(failure(StoreError::Conflict));
    }
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(DefaultBranchChange {
            repository_id: id,
            previous: current.default_branch,
            previous_oid,
            target,
            target_oid,
            revision: current.revision,
        }),
    )
        .into_response())
}

fn publish(
    store: &Store,
    reader: &ReplayReader,
    snapshot: &Snapshot,
    pin: &DefaultBranchChange,
) -> Result<Snapshot, StoreError> {
    let repo = path(&snapshot.owner, &snapshot.name).map_err(|_| StoreError::Conflict)?;
    let _lease = RepositoryPath::open(repo.clone()).ok_or(StoreError::Conflict)?;
    let _guard = git_ssh::Seed::reserve(&repo).map_err(|_| StoreError::Conflict)?;
    data_disk::journal(&repo)?;
    let runtime = tokio::runtime::Handle::current();
    let mut result = Err(StoreError::Conflict);
    let verified = jewel_git::with_branch_pair(
        &repo,
        (&pin.previous, &pin.previous_oid),
        (&pin.target, &pin.target_oid),
        |locked| {
            if !visible(locked)
                || contents(&locked.join("HEAD")).ok() != Some(reference(&pin.previous))
            {
                return Err(GitError::CasRejected);
            }
            result = runtime.block_on(async {
                let intent = store.reserve_default(reader, snapshot, pin).await?;
                let outcome = store
                    .publish_default(reader, &intent, || {
                        data_disk::journal(locked)?;
                        replace(locked, &intent).map_err(|_| StoreError::Conflict)
                    })
                    .await;
                resolve(store, locked, &intent.nonce).await?;
                outcome
            });
            Ok(())
        },
    );
    verified.map_err(|_| StoreError::Conflict)?;
    result
}

/// Compare both tips and the default revision. Existing PR targets and branch tips do not move.
#[utoipa::path(put, path="/api/v1/repositories/{id}/default-branch", operation_id="change_default_branch", tag="Repositories", request_body=DefaultBranchChange,
    responses((status=200,body=DefaultBranchReceipt),(status=400,description="Invalid branch"),(status=409,description="Stale preview, active work or grants"),(status=429,description="Busy"),(status=500,description="Unconfirmed publication"),(status=507,description="git_storage_full")))]
pub(super) async fn change(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(pin): Json<DefaultBranchChange>,
) -> Result<Response, Response> {
    let reader = authorize(&auth, &headers)?;
    let before = store
        .default_snapshot(&reader, &id)
        .await
        .map_err(failure)?;
    if !valid(&pin.target) || !valid(&pin.previous) || pin.target == pin.previous {
        return Err(store_error(StoreError::InvalidValue(
            "default branch".into(),
        )));
    }
    if pin.repository_id != id
        || pin.previous != before.default_branch
        || pin.revision != before.revision
    {
        return Err(failure(StoreError::Conflict));
    }
    let slot = SLOTS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS.into_response())?;
    let result = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let after = publish(&store, &reader, &before, &pin)?;
        if tokio::runtime::Handle::current().block_on(store.default_snapshot(&reader, &id))?
            != after
        {
            return Err(StoreError::Conflict);
        }
        Ok(DefaultBranchReceipt {
            change: pin,
            revision: after.revision,
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(failure)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(result)).into_response())
}
