// SPDX-License-Identifier: GPL-3.0-or-later
//! Move a bare repository under an exclusive lease. The database decides
//! whether an interrupted publication committed; never replay a rename.
use super::*;
use anyhow::ensure;
use imports::install::{move_bare, present};
use jewel_store::{
    repository_rename::{Intent, RenameRequest},
    RepositoryRecord,
};
use std::{
    fs,
    sync::{Arc, LazyLock, Mutex, Weak},
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

// Data root ownership is exclusive. A retired address is never reused. Fold
// both components even on case-sensitive volumes, and lock both addresses.
pub(super) fn gate(path: &FsPath) -> Arc<RwLock<()>> {
    static GATES: LazyLock<Mutex<HashMap<PathBuf, Weak<RwLock<()>>>>> =
        LazyLock::new(Mutex::default);
    let key = PathBuf::from(path.as_os_str().to_ascii_lowercase());
    let mut gates = GATES.lock().unwrap();
    if let Some(gate) = gates.get(&key).and_then(Weak::upgrade) {
        return gate;
    }
    gates.retain(|_, gate| gate.strong_count() > 0);
    let gate = Arc::new(RwLock::new(()));
    gates.insert(key, Arc::downgrade(&gate));
    gate
}

// Carry the lease into blocking work and detached Git tasks, including clones
// of a checkout path. A request going away must not free the directory early.
#[derive(Clone)]
pub(super) struct RepositoryPath {
    path: PathBuf,
    lease: Arc<OwnedRwLockReadGuard<()>>,
}

impl RepositoryPath {
    pub(super) fn open(path: PathBuf) -> Option<Self> {
        let lease = Arc::new(gate(&path).try_read_owned().ok()?);
        Some(Self { path, lease })
    }

    pub(super) fn checkout(&self, path: PathBuf) -> Self {
        Self {
            path,
            lease: self.lease.clone(),
        }
    }
}

impl std::ops::Deref for RepositoryPath {
    type Target = FsPath;
    fn deref(&self) -> &FsPath {
        &self.path
    }
}

const PREFIX: &str = ".jewel-rename-";

pub(super) fn reserved(name: &str) -> bool {
    name.to_ascii_lowercase()
        .strip_prefix(PREFIX)
        .is_some_and(|n| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

struct Move {
    old: PathBuf,
    new: PathBuf,
    _locks: [OwnedRwLockWriteGuard<()>; 2],
}

// If reconciliation fails while serving, keep both paths closed even if the
// marker itself was lost. Only the installer or recovery may take these locks.
static QUARANTINE: LazyLock<Mutex<HashMap<String, Move>>> = LazyLock::new(Mutex::default);

pub(super) fn sync(_dir: &FsPath) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(_dir)?.sync_all()?;
    Ok(())
}

pub(super) fn bare(dir: &FsPath, branch: &str) -> Result<()> {
    for path in [dir.to_owned(), dir.join("objects"), dir.join("refs")] {
        ensure!(fs::symlink_metadata(path)?.is_dir());
    }
    let head = fs::symlink_metadata(dir.join("HEAD"))?;
    ensure!(head.is_file() && head.len() <= 1024);
    ensure!(git_ssh::default_ref(dir)? == format!("refs/heads/{branch}"));
    Ok(())
}

impl Move {
    fn lock(root: &FsPath, owner: &str, previous: &str, target: &str) -> Result<Self> {
        let old = bare_repo_path(root, owner, previous)?;
        let new = bare_repo_path(root, owner, target)?;
        let locks = [gate(&old).try_write_owned()?, gate(&new).try_write_owned()?];
        ensure!(fs::symlink_metadata(root.join("repos"))?.is_dir());
        ensure!(fs::symlink_metadata(old.parent().unwrap())?.is_dir());
        Ok(Self {
            old,
            new,
            _locks: locks,
        })
    }

    fn ready(&self, branch: &str) -> Result<()> {
        bare(&self.old, branch)?;
        ensure!(!present(&self.old.join(imports::MARKER))? && !present(&self.new)?);
        Ok(())
    }

    fn witness(&self, nonce: &str) -> Result<PathBuf> {
        let name = format!("{PREFIX}{nonce}");
        ensure!(reserved(&name));
        Ok(self.old.with_file_name(name))
    }

    fn install(&self, nonce: &str, branch: &str) -> Result<()> {
        self.ready(branch)?;
        let proof = self.witness(nonce)?;
        let parent = self.old.parent().unwrap();
        // Link the original HEAD itself, not just a copyable transaction ID.
        // The existing import barrier is also understood by older binaries.
        fs::hard_link(self.old.join("HEAD"), &proof)?;
        sync(parent)?;
        fs::hard_link(&proof, self.old.join(imports::MARKER))?;
        sync(&self.old)?;
        move_bare(&self.old, &self.new)?;
        sync(parent)?;
        self.verify(&self.new, &proof, branch)
    }

    fn verify(&self, dir: &FsPath, proof: &FsPath, branch: &str) -> Result<()> {
        ensure!(!present(if dir == self.old {
            &self.new
        } else {
            &self.old
        })?);
        bare(dir, branch)?;
        let marker = dir.join(imports::MARKER);
        ensure!(fs::symlink_metadata(proof)?.is_file() && fs::symlink_metadata(&marker)?.is_file());
        ensure!(
            same_file::is_same_file(proof, &marker)?
                && same_file::is_same_file(proof, dir.join("HEAD"))?
        );
        Ok(())
    }

    fn reconcile(&self, nonce: &str, committed: bool, branch: &str) -> Result<()> {
        let proof = self.witness(nonce)?;
        let parent = self.old.parent().unwrap();
        let expected = if committed { &self.new } else { &self.old };
        if !present(expected)? {
            ensure!(!committed);
            self.verify(&self.new, &proof, branch)?;
            move_bare(&self.new, &self.old)?;
        }
        ensure!(!present(if committed { &self.old } else { &self.new })?);
        sync(parent)?;
        bare(expected, branch)?;
        let marker = expected.join(imports::MARKER);
        if present(&marker)? {
            self.verify(expected, &proof, branch)?;
            fs::remove_file(marker)?;
        }
        sync(expected)?;
        if present(&proof)? {
            ensure!(
                fs::symlink_metadata(&proof)?.is_file()
                    && same_file::is_same_file(&proof, expected.join("HEAD"))?
            );
            fs::remove_file(proof)?;
        }
        sync(parent)
    }
}

pub(super) async fn recover(store: &Store) -> Result<()> {
    let _install = imports::INSTALL.lock().await;
    let pending = store.pending_repository_renames().await?;
    // A failed COMMIT acknowledgement can also mean cleanup already succeeded.
    QUARANTINE
        .lock()
        .unwrap()
        .retain(|id, _| pending.contains(id));
    let mut failed = false;
    for id in pending {
        let mut held = QUARANTINE.lock().unwrap().remove(&id);
        let result = store
            .resolve_repository_rename(&id, |i| {
                let root = &config::get().data.dir;
                let paths = match &held {
                    Some(paths) => paths,
                    None => held.insert(
                        Move::lock(root, &i.owner, &i.previous, &i.target)
                            .map_err(|_| StoreError::Conflict)?,
                    ),
                };
                reconcile(paths, i)
            })
            .await;
        if result.is_err() {
            failed = true;
            if let Some(paths) = held {
                QUARANTINE.lock().unwrap().insert(id, paths);
            }
        }
    }
    ensure!(!failed, "unresolved repository rename");
    Ok(())
}

fn reconcile(paths: &Move, i: &Intent) -> Result<(), StoreError> {
    let root = &config::get().data.dir;
    if bare_repo_path(root, &i.owner, &i.previous).ok().as_ref() != Some(&paths.old)
        || bare_repo_path(root, &i.owner, &i.target).ok().as_ref() != Some(&paths.new)
    {
        return Err(StoreError::Conflict);
    }
    paths
        .reconcile(&i.nonce, i.committed, &i.default_branch)
        .map_err(|_| StoreError::Conflict)
}

fn failure(error: StoreError) -> Response {
    match error {
        StoreError::Conflict | StoreError::InvalidTransition(_) => {
            api_error::response(StatusCode::CONFLICT, "repository_rename_conflict")
        }
        StoreError::Database(_) => unconfirmed(),
        other => store_error(other),
    }
}

fn unconfirmed() -> Response {
    api_error::response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "repository_rename_unconfirmed",
    )
}

// Flatten forces map deserialization: Serde's ordinary struct decoder also
// admits positional JSON arrays, which are not part of the HTTP contract.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Object {
    #[serde(flatten)]
    request: RenameRequest,
}

/// Rename an idle repository as a human superadmin and retire its old address permanently.
#[utoipa::path(post, path="/api/v1/repositories/{owner}/{repo}/rename", operation_id="rename_repository", tag="Repositories", request_body=RenameRequest,
    responses((status=200,body=RepositoryRecord),(status=400,description="Invalid new name"),(status=409,description="repository_rename_conflict"),(status=413,description="Body exceeds 4096 bytes"),(status=422,description="Invalid fields"),(status=500,description="Read the current repository name before retrying"),(status=507,description="git_storage_full")))]
pub(super) async fn rename(
    State(store): State<Store>,
    Path((owner, name)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(Object { request }): Json<Object>,
) -> Result<Response, Response> {
    let reader =
        ReplayReader::capture(Some(server_access::admin(&auth, &headers)?)).map_err(failure)?;
    if name.eq_ignore_ascii_case(&request.new_name)
        || jewel_core::validate_import_repository_name(&request.new_name).is_err()
    {
        return Err(store_error(StoreError::InvalidValue(
            "new repository name".into(),
        )));
    }
    // Complete reconciliation even on disconnect. Serialize with imports,
    // creations and recovery, never wait for an active Git child.
    let result = tokio::spawn(async move {
        let _install = imports::INSTALL.lock().await;
        let paths = Move::lock(&config::get().data.dir, &owner, &name, &request.new_name).map_err(|_| failure(StoreError::Conflict))?;
        let current = store.repository(&request.repository_id).await.map_err(|e| match e {
            StoreError::NotFound => failure(StoreError::Conflict),
            other => failure(other),
        })?;
        paths.ready(&current.default_branch).map_err(|_| failure(StoreError::Conflict))?;
        data_disk::journal(&paths.old).map_err(failure)?;
        let intent = store.begin_repository_rename(&reader, &owner, &name, &request).await.map_err(failure)?;
        let result = store.publish_repository_rename(&reader, &intent, || {
            data_disk::journal(&paths.old)?;
            paths.install(&intent.nonce, &intent.default_branch).map_err(|_| StoreError::Conflict)
        }).await;
        if store.resolve_repository_rename(&intent.repository_id, |i| {
            if i.nonce != intent.nonce {return Err(StoreError::Conflict);}
            reconcile(&paths, i)
        }).await.is_err() {
            tracing::warn!(repository=%intent.repository_id, "repository rename needs inspection; preserving evidence");
            QUARANTINE.lock().unwrap().insert(intent.repository_id, paths);
            return Err(unconfirmed());
        }
        result.map_err(failure)
    }).await.map_err(|_| unconfirmed())??;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(result)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_waits_for_last_checkout_and_excludes_both_names() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let path = bare_repo_path(root, "org", "before")?;
        fs::create_dir_all(&path)?;
        let reader = RepositoryPath::open(path.clone()).unwrap();
        let checkout = reader.checkout(root.join("temp"));
        drop(reader);
        assert!(Move::lock(root, "org", "before", "after").is_err());
        drop(checkout);
        let exclusive = Move::lock(root, "org", "before", "after")?;
        assert!(RepositoryPath::open(path).is_none());
        assert!(RepositoryPath::open(bare_repo_path(root, "org", "AFTER")?).is_none());
        assert!(RepositoryPath::open(bare_repo_path(root, "org", "unrelated")?).is_some());
        drop(exclusive);
        Ok(())
    }

    #[test]
    fn interrupted_move_uses_sql_decision_and_requires_original_head() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let path = bare_repo_path(root, "org", "before")?;
        fs::create_dir_all(path.join("refs"))?;
        fs::create_dir(path.join("objects"))?;
        fs::write(path.join("HEAD"), "ref: refs/heads/trunk\n")?;
        let paths = Move::lock(root, "org", "before", "after")?;
        let nonce = "f".repeat(64);
        assert!(paths.install(&nonce, "main").is_err());
        assert!(!paths.witness(&nonce)?.exists());
        paths.install(&nonce, "trunk")?;
        let proof = paths.witness(&nonce)?;
        let marker = paths.new.join(imports::MARKER);
        fs::remove_file(&marker)?;
        fs::copy(&proof, &marker)?;
        assert!(paths.reconcile(&nonce, false, "trunk").is_err());
        assert!(paths.reconcile(&nonce, true, "trunk").is_err());
        assert!(marker.exists() && proof.exists());
        fs::remove_file(&marker)?;
        fs::hard_link(&proof, &marker)?;
        fs::create_dir(&path)?;
        assert!(paths.reconcile(&nonce, false, "trunk").is_err());
        assert!(marker.exists() && proof.exists());
        fs::remove_dir(&path)?;
        assert!(paths.reconcile(&nonce, false, "main").is_err());
        paths.reconcile(&nonce, false, "trunk")?;
        paths.ready("trunk")?;
        assert!(!proof.exists());
        paths.install(&nonce, "trunk")?;
        paths.reconcile(&nonce, true, "trunk")?;
        paths.reconcile(&nonce, true, "trunk")?;
        assert!(!path.exists() && !proof.exists() && !marker.exists());
        assert_eq!(git_ssh::default_ref(&paths.new)?, "refs/heads/trunk");
        Ok(())
    }
}
