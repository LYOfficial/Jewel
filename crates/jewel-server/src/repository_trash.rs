// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep bare repositories in place. SQLite owns the decision; a write lease
//! bars even static Git clients until restoration has definitely committed.
use super::*;
use anyhow::ensure;
use jewel_store::{repository_trash::TrashEntry, RepositoryRecord};
use std::{
    fs,
    sync::{LazyLock, Mutex},
};
use tokio::sync::OwnedRwLockWriteGuard;

type Lease = OwnedRwLockWriteGuard<()>;
static CLOSED: LazyLock<Mutex<HashMap<PathBuf, Lease>>> = LazyLock::new(Mutex::default);

fn key(path: &FsPath) -> PathBuf {
    PathBuf::from(path.as_os_str().to_ascii_lowercase())
}

pub(super) fn hidden(path: &FsPath) -> bool {
    CLOSED.lock().unwrap().contains_key(&key(path))
}

// The path lease is keyed by the logical address. A link or junction at
// repos/, the owner or the bare directory must never alias another lease.
pub(super) fn physical_path(path: &FsPath) -> bool {
    path.ancestors().take(3).all(|component| {
        fs::symlink_metadata(component).is_ok_and(|meta| {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return false;
                }
            }
            meta.is_dir()
        })
    })
}

fn verify(path: &FsPath, repo: &RepositoryRecord) -> Result<()> {
    ensure!(!repo.owner.ends_with('.') && physical_path(path));
    ensure!(
        default_branch::visible(path) && !imports::install::present(&path.join(imports::MARKER))?
    );
    repository_rename::bare(path, &repo.default_branch)
}

pub(super) async fn recover(store: &Store) -> Result<()> {
    let root = &config::get().data.dir;
    ensure!(
        backup::volume_v4(root)? || !Store::has_trash_history(&data_path()).await?,
        "missing v4 volume receipt"
    );
    for repo in store.recycled_repositories().await? {
        let path = bare_repo_path(root, &repo.owner, &repo.name)?;
        let lease = repository_rename::gate(&path).try_write_owned()?;
        verify(&path, &repo)?;
        CLOSED.lock().unwrap().insert(key(&path), lease);
    }
    Ok(())
}

#[derive(Serialize, utoipa::ToSchema)]
struct RepositoryTrash {
    items: Vec<TrashEntry>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct TrashConfirmation {
    owner: String,
    name: String,
    revision: String,
}

// Reject positional arrays as well as extra keys.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Object {
    #[serde(flatten)]
    confirmation: TrashConfirmation,
}

fn response(value: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(value)).into_response()
}

fn reader(auth: &server_access::Session, headers: &HeaderMap) -> Result<ReplayReader, Response> {
    ReplayReader::capture(Some(server_access::admin(auth, headers)?)).map_err(store_error)
}

/// List recycled repositories for the original human superadmin session.
#[utoipa::path(get,path="/api/v1/admin/repository-trash",operation_id="list_repository_trash",tag="Repositories",responses((status=200,body=RepositoryTrash)))]
pub(super) async fn list(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let items = store
        .repository_trash(&reader(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(response(RepositoryTrash { items }))
}

/// Read the current state before confirming a change or resolving a lost response.
#[utoipa::path(get,path="/api/v1/admin/repository-trash/{id}",operation_id="repository_trash_state",tag="Repositories",responses((status=200,body=TrashEntry),(status=404,description="Unknown repository")))]
pub(super) async fn state(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let item = store
        .repository_trash_state(&reader(&auth, &headers)?, &id)
        .await
        .map_err(store_error)?;
    Ok(response(item))
}

fn failure(error: StoreError) -> Response {
    match error {
        StoreError::Conflict => {
            api_error::response(StatusCode::CONFLICT, "repository_trash_conflict")
        }
        StoreError::Database(_) => unconfirmed(),
        other => store_error(other),
    }
}

fn unconfirmed() -> Response {
    api_error::response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "repository_trash_unconfirmed",
    )
}

async fn change(
    store: Store,
    reader: ReplayReader,
    id: String,
    confirmation: TrashConfirmation,
    delete: bool,
) -> Result<Response, Response> {
    // A disconnected client must not cancel the commit or its read-back.
    tokio::spawn(apply_change(store, reader, id, confirmation, delete))
        .await
        .map_err(|_| unconfirmed())?
}

async fn apply_change(
    store: Store,
    reader: ReplayReader,
    id: String,
    confirmation: TrashConfirmation,
    delete: bool,
) -> Result<Response, Response> {
    let _install = imports::INSTALL.lock().await;
    let pin = store
        .repository_trash_state(&reader, &id)
        .await
        .map_err(failure)?;
    let conflict = || failure(StoreError::Conflict);
    if pin.deleted_at.is_some() == delete
        || pin.owner != confirmation.owner
        || pin.name != confirmation.name
        || pin.revision != confirmation.revision
    {
        return Err(conflict());
    }
    let root = &config::get().data.dir;
    let path = bare_repo_path(root, &pin.owner, &pin.name).map_err(|_| conflict())?;
    let address = key(&path);
    let (repo, hidden) = store.repository_path_state(&id).await.map_err(failure)?;
    if hidden == delete || repo.owner != pin.owner || repo.name != pin.name {
        return Err(conflict());
    }
    // Install the fence before SQL, including on panic or an unreadable
    // outcome. On restore, keep the existing fence throughout the change.
    let lease = if delete {
        Some(
            repository_rename::gate(&path)
                .try_write_owned()
                .map_err(|_| conflict())?,
        )
    } else {
        None
    };
    verify(&path, &repo).map_err(|_| conflict())?;
    data_disk::journal(&path).map_err(failure)?;
    if let Some(lease) = lease {
        CLOSED.lock().unwrap().insert(address.clone(), lease);
    } else if !CLOSED.lock().unwrap().contains_key(&address) {
        return Err(unconfirmed());
    }
    let result = store
        .change_repository_trash(&reader, &pin, delete, || {
            backup::seal_volume(root).map_err(|_| StoreError::Conflict)
        })
        .await;
    let closed = match &result {
        Ok(_) => delete,
        Err(_) => match store.repository_path_state(&id).await {
            Ok((current, hidden)) if current == repo => hidden,
            _ => {
                tracing::warn!(repository=%id,"repository trash decision unreadable; keeping path closed until restart");
                return Err(unconfirmed());
            }
        },
    };
    if !closed {
        CLOSED.lock().unwrap().remove(&address);
    }
    result.map(response).map_err(failure)
}

/// Recycle an idle code-only repository and revoke its repository tokens.
#[utoipa::path(post,path="/api/v1/admin/repository-trash/{id}/trash",operation_id="trash_repository",tag="Repositories",request_body=TrashConfirmation,
    responses((status=200,body=TrashEntry),(status=404),(status=409,description="repository_trash_conflict"),(status=413,description="Body exceeds 4096 bytes"),(status=422),(status=500,description="Read state before retrying"),(status=507)))]
pub(super) async fn trash(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Object>,
) -> Result<Response, Response> {
    change(
        store,
        reader(&auth, &headers)?,
        id,
        input.confirmation,
        true,
    )
    .await
}

/// Restore the original address and grants without reissuing any credentials.
#[utoipa::path(post,path="/api/v1/admin/repository-trash/{id}/restore",operation_id="restore_repository",tag="Repositories",request_body=TrashConfirmation,
    responses((status=200,body=TrashEntry),(status=404),(status=409,description="repository_trash_conflict"),(status=413,description="Body exceeds 4096 bytes"),(status=422),(status=500,description="Read state before retrying"),(status=507)))]
pub(super) async fn restore(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Object>,
) -> Result<Response, Response> {
    change(
        store,
        reader(&auth, &headers)?,
        id,
        input.confirmation,
        false,
    )
    .await
}
