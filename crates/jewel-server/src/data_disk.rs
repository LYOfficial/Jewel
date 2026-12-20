// SPDX-License-Identifier: GPL-3.0-or-later
//! Measure the volume holding SQLite, independently of the SSH server pool.
use super::*;

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = DataVolume)]
pub(super) struct Sample {
    #[schema(required = true)]
    disk_available_bytes: Option<u64>,
    #[schema(required = true)]
    disk_total_bytes: Option<u64>,
    #[schema(minimum = 1048576)]
    reserve_bytes: u64,
    /// Omitted when the instance has no cumulative Git import limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    import_quota: Option<ImportQuota>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportQuota {
    #[schema(minimum = 1048576, maximum = 1099511627776u64, multiple_of = 1048576)]
    limit_bytes: u64,
    /// Both usage counters are null if the historical ledger cannot be verified.
    #[schema(required = true, minimum = 0)]
    used_bytes: Option<u64>,
    #[schema(required = true, minimum = 0)]
    reserved_bytes: Option<u64>,
}

pub(super) fn sample() -> Sample {
    let data = &config::get().data;
    measure(&data.dir, data.reserve_mib << 20)
}

fn measure(path: &FsPath, reserve_bytes: u64) -> Sample {
    let stats = fs4::statvfs(path).ok();
    Sample {
        disk_available_bytes: stats.as_ref().map(fs4::FsStats::available_space),
        disk_total_bytes: stats.as_ref().map(fs4::FsStats::total_space),
        reserve_bytes,
        import_quota: None,
    }
}

impl Sample {
    pub(super) fn unknown(&self) -> bool {
        self.disk_available_bytes.is_none()
    }

    fn headroom(&self) -> Option<u64> {
        self.disk_available_bytes
            .and_then(|n| n.checked_sub(self.reserve_bytes))
    }

    pub(super) fn allows(&self, additional: u64) -> bool {
        self.headroom().is_some_and(|n| n >= additional)
    }

    pub(super) fn low(&self) -> bool {
        self.disk_available_bytes.is_some_and(|free| {
            free < (2 << 30)
                || free < self.reserve_bytes
                || free.saturating_mul(10) < self.disk_total_bytes.unwrap_or_default()
        })
    }
}

// A bare repository or its object store may be on a different mount. The
// receipt database and HTTP scratch file still need the data volume reserve.
pub(super) fn push_budget(repo: &FsPath) -> Option<u64> {
    let data = &config::get().data;
    push_space(&data.dir, repo, data.reserve_mib << 20)
}

pub(super) fn push_space(root: &FsPath, repo: &FsPath, reserve: u64) -> Option<u64> {
    let mut budget = measure(root, reserve).headroom()?;
    for path in [repo.to_owned(), repo.join("objects")] {
        budget = budget.min(measure(&path, reserve).headroom()?);
    }
    // Git treats a zero receive.maxInputSize as unlimited.
    (budget > 0).then_some(budget.min(1 << 30))
}

// Allow for Git metadata, lock files and the publication journal. This is an
// admission estimate, not a reservation against concurrent or external writers.
const METADATA: u64 = 1 << 20;

pub(super) fn new_repository(target: &FsPath) -> Result<(), GitError> {
    let data = sample();
    let mut parent = target.parent().ok_or(GitError::PathEscape)?;
    while matches!(std::fs::symlink_metadata(parent), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        parent = parent.parent().ok_or(GitError::PathEscape)?;
    }
    if data.allows(METADATA) && measure(parent, data.reserve_bytes).allows(METADATA) {
        Ok(())
    } else {
        Err(GitError::StorageFull)
    }
}

pub(super) fn changes(repo: &FsPath, files: &[FileChange]) -> Result<(), GitError> {
    let bytes = files.iter().fold(METADATA, |n, f| {
        n.saturating_add(f.content.as_ref().map_or(0, String::len) as u64)
    });
    if push_budget(repo).is_some_and(|n| n >= bytes) {
        Ok(())
    } else {
        Err(GitError::StorageFull)
    }
}

pub(super) fn publish(repo: &FsPath) -> Result<(), GitError> {
    changes(repo, &[])
}

pub(super) fn journal(repo: &FsPath) -> Result<(), StoreError> {
    publish(repo).map_err(|_| StoreError::GitStorageFull)
}

/// Human superadmin only. A failed measurement returns null capacities, never a host path.
#[utoipa::path(get, path = "/api/v1/admin/storage", operation_id = "admin_storage", tag = "Administration",
    responses((status = 200, body = Sample)))]
pub(super) async fn report(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let token = server_access::admin(&auth, &headers)?;
    let mut volume = sample();
    let limit_bytes = config::get().import.total_mib << 20;
    if limit_bytes != 0 {
        let usage = match store.import_quota_usage().await {
            Ok((used, reserved)) => (Some(used), Some(reserved)),
            Err(StoreError::InvalidValue(reason))
                if reason == jewel_store::imports::IMPORT_QUOTA_UNKNOWN =>
            {
                (None, None)
            }
            Err(err) => return Err(store_error(err)),
        };
        volume.import_quota = Some(ImportQuota {
            limit_bytes,
            used_bytes: usage.0,
            reserved_bytes: usage.1,
        });
    }
    store
        .check_admin_session(token)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(volume)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_missing_capacity_pressure_and_admission() {
        let gib = 1 << 30;
        let mut s = Sample {
            disk_available_bytes: None,
            disk_total_bytes: Some(40 * gib),
            reserve_bytes: 2 * gib,
            import_quota: None,
        };
        assert!(s.unknown() && !s.low() && !s.allows(0));
        s.disk_available_bytes = Some(4 * gib);
        assert!(!s.low() && s.allows(2 * gib) && !s.allows(2 * gib + 1));
        s.disk_available_bytes = Some(4 * gib - 1);
        assert!(s.low() && s.allows(0) && !s.allows(u64::MAX));
        s.disk_total_bytes = None;
        s.reserve_bytes = 5 * gib;
        assert!(s.low() && !s.allows(0));
        s.disk_available_bytes = Some(0);
        assert!(!s.unknown() && s.low() && !s.allows(0));
    }
}
