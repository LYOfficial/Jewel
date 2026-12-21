// SPDX-License-Identifier: GPL-3.0-or-later
//! One-shot forge imports. Only the server can select the source URL, author,
//! owner, visibility, queue state and publication path.
use super::*;
use anyhow::{bail, ensure};
use jewel_core::{validate_import_repository_name as valid_name, validate_import_source};
use jewel_store::{
    imports::{
        Credential, GrantOwner, ImportAuthorization, Job, Plan, Publication, IMPORT_QUOTA_EXCEEDED,
        IMPORT_QUOTA_UNKNOWN, OCCUPIED_DESTINATION,
    },
    ImportItemRecord, ImportJobRecord,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs};
use tokio::time::sleep;

mod budget;
mod git;
pub(super) mod install;
mod provider;
pub(super) use git::askpass;
pub(super) use install::{recover, MARKER};
use provider::Forge;
pub(super) static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
type ApiResult = Result<Response, Response>;

fn max_size() -> u64 {
    config::get().import.max_mib * 1024 * 1024
}
const STORAGE_ERROR: &str = "import_storage_full";
const SIZE_ERROR: &str = "import_size_limit";
const READ_ONLY: &str = "只读仓库需确认复制权限，且实例策略必须允许";
const CHANGED: &str = "清单已变化，请重新预览并确认";
const OCCUPIED: &str = "目标仓库重名，请调整名称或选择跳过";

fn require_space(bytes: u64) -> Result<()> {
    ensure!(
        data_disk::sample().allows(bytes),
        provider::Diagnostic(STORAGE_ERROR)
    );
    Ok(())
}
fn directory() -> PathBuf {
    data_path().parent().unwrap().to_path_buf()
}
fn error(message: &str) -> Response {
    api_error::response(StatusCode::BAD_REQUEST, message)
}
fn reader(auth: &server_access::Session, headers: &HeaderMap) -> Result<ReplayReader, Response> {
    ReplayReader::capture(Some(server_access::member_session(auth, headers)?)).map_err(store_error)
}

fn quota_error(err: &StoreError) -> Option<&'static str> {
    match err {
        StoreError::InvalidValue(reason) => [IMPORT_QUOTA_EXCEEDED, IMPORT_QUOTA_UNKNOWN]
            .into_iter()
            .find(|code| reason == code),
        _ => None,
    }
}

fn failure(err: StoreError) -> Response {
    if let Some(code) = quota_error(&err) {
        return api_error::response(StatusCode::INSUFFICIENT_STORAGE, code);
    }
    match err {
        StoreError::Database(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        StoreError::Conflict => StatusCode::CONFLICT.into_response(),
        other => store_error(other),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ImportAccess)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Access {
    Personal {
        provider: ExternalProvider,
        #[schema(write_only, min_length = 8, max_length = 4096)]
        pat: String,
    },
    Authorized {
        provider: ExternalProvider,
        grant: String,
    },
}

// A Gitee refresh token can be single-use. Keep another tab from racing a
// rotation or claiming a grant mid-refresh. Never hold a DB lock over HTTP.
static IN_USE: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());
struct GrantUse(String);
impl Drop for GrantUse {
    fn drop(&mut self) {
        IN_USE.lock().unwrap().remove(&self.0);
    }
}

impl Access {
    async fn acquire(
        &self,
        store: &Store,
        reader: &ReplayReader,
    ) -> Result<Option<GrantUse>, Response> {
        let Self::Authorized { grant, .. } = self else {
            return Ok(None);
        };
        self.recheck(store, reader).await?;
        if !IN_USE.lock().unwrap().insert(grant.clone()) {
            return Err(StatusCode::CONFLICT.into_response());
        }
        Ok(Some(GrantUse(grant.clone())))
    }

    async fn connect(
        &self,
        store: &Store,
        reader: &ReplayReader,
        history: bool,
    ) -> Result<Forge, Response> {
        match self {
            Self::Personal { provider, pat } => {
                Forge::new(*provider, pat).map_err(|_| error("请填写有效的访问令牌"))
            }
            Self::Authorized { provider, grant } => {
                let owner = GrantOwner::Session(reader.clone(), grant.clone());
                let allowed = store
                    .import_grant(&owner, &configured_master_key().map_err(failure)?)
                    .await
                    .map_err(failure)?;
                if allowed.info.provider != oauth::name(*provider)
                    || (history && !allowed.info.history)
                {
                    return Err(failure(StoreError::Forbidden));
                }
                Forge::authorized(store, owner, *provider, &allowed.info.external_id)
                    .map_err(provider::failure)
            }
        }
    }

    async fn recheck(&self, store: &Store, reader: &ReplayReader) -> Result<(), Response> {
        if let Self::Authorized { grant, .. } = self {
            store
                .import_grant(
                    &GrantOwner::Session(reader.clone(), grant.clone()),
                    &configured_master_key().map_err(failure)?,
                )
                .await
                .map_err(failure)?;
        }
        Ok(())
    }
}

/// List unused one-shot authorizations of this session. No provider tokens are returned.
#[utoipa::path(get,path="/api/v1/import-authorizations",operation_id="import_authorizations",tag="Imports",
    responses((status=200,body=openapi::Items<ImportAuthorization>)))]
pub(super) async fn authorizations(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> ApiResult {
    let items = store
        .import_authorizations(&reader(&auth, &headers)?)
        .await
        .map_err(failure)?;
    Ok(private_json(openapi::Items { items }))
}

/// Discard the unused credential locally. Cancel a submitted job instead once claimed.
#[utoipa::path(post,path="/api/v1/import-authorizations/{id}/revoke",operation_id="revoke_import_authorization",tag="Imports",
    responses((status=204),(status=404),(status=500)))]
pub(super) async fn revoke(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    store
        .revoke_import_grant(&reader(&auth, &headers)?, &id)
        .await
        .map_err(failure)?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "private, no-store")],
    )
        .into_response())
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportCatalog {
    items: Vec<provider::Repository>,
    diagnostics: Vec<String>,
    owners: Vec<String>,
    default_owner: String,
    max_mib: u64,
}

/// Discover accessible repositories and currently authorized destinations.
#[utoipa::path(post,path="/api/v1/import-jobs/discover",operation_id="discover_imports",tag="Imports",request_body=Access,
    responses((status=200,body=ImportCatalog),(status=400),(status=409),(status=413),(status=422)))]
pub(super) async fn discover(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<Access>,
) -> ApiResult {
    let reader = reader(&auth, &headers)?;
    let _guard = input.acquire(&store, &reader).await?;
    store.import_destinations(&reader).await.map_err(failure)?;
    let (mut items, diagnostics) = input
        .connect(&store, &reader, false)
        .await?
        .discover()
        .await
        .map_err(provider::failure)?;
    let (default_owner, owners, sources) = store.import_catalog(&reader).await.map_err(failure)?;
    input.recheck(&store, &reader).await?;
    for repo in &mut items {
        repo.imported = sources.contains(&repo.source);
    }
    Ok(private_json(ImportCatalog {
        items,
        diagnostics,
        owners,
        default_owner,
        max_mib: max_size() >> 20,
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ImportSelection)]
#[serde(deny_unknown_fields)]
struct Selection {
    source: String,
    owner: String,
    name: String,
    #[serde(default)]
    allow_readonly: bool,
}
#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ImportCollision)]
#[serde(rename_all = "lowercase")]
enum Collision {
    Skip,
    Rename,
    Fail,
}
#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = ImportRequest)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestPlan {
    access: Access,
    #[schema(min_items = 1, max_items = 20)]
    repositories: Vec<Selection>,
    history: bool,
    collision: Collision,
    /// Retry one failed item from the caller's completed report, keeping its destination.
    retry_item: Option<String>,
    confirmation: Option<String>,
}

fn retry_failure(err: StoreError) -> Response {
    match err {
        StoreError::InvalidValue(reason) if reason == OCCUPIED_DESTINATION => error(OCCUPIED),
        StoreError::Conflict => api_error::response(StatusCode::CONFLICT, CHANGED),
        other => failure(other),
    }
}

async fn retry_source(
    store: &Store,
    reader: &ReplayReader,
    request: &RequestPlan,
) -> Result<Option<(String, String)>, Response> {
    let Some(item) = &request.retry_item else {
        return Ok(None);
    };
    if request.repositories.len() != 1 || !matches!(request.collision, Collision::Fail) {
        return Err(error(CHANGED));
    }
    let (provider, account, original) = store
        .import_retry_source(reader, item)
        .await
        .map_err(retry_failure)?;
    let selection = &request.repositories[0];
    let requested_provider = match &request.access {
        Access::Personal { provider, .. } | Access::Authorized { provider, .. } => *provider,
    };
    if provider != oauth::name(requested_provider)
        || original.source != selection.source
        || original.owner != selection.owner
        || original.name != selection.name
        || original.history != request.history
        || original.skip
    {
        return Err(retry_failure(StoreError::Conflict));
    }
    Ok(Some((account, original.remote_id)))
}

async fn prepare(
    store: &Store,
    reader: &ReplayReader,
    request: &RequestPlan,
) -> Result<(String, Vec<Plan>, String), Response> {
    if !(1..=20).contains(&request.repositories.len()) {
        return Err(error("每次请选择 1–20 个仓库"));
    }
    let retry = retry_source(store, reader, request).await?;
    let owners = store.import_destinations(reader).await.map_err(failure)?;
    let forge = request
        .access
        .connect(store, reader, request.history)
        .await?;
    let mut seen = HashSet::new();
    for s in &request.repositories {
        if !owners.contains(&s.owner)
            || valid_name(&s.owner).is_err()
            || valid_name(&s.name).is_err()
            || !seen.insert(s.source.to_ascii_lowercase())
            || validate_import_source(forge.provider, &s.source).is_err()
        {
            return Err(error("来源重复、地址或目标命名空间无效"));
        }
    }
    let account = forge.account().await.map_err(provider::failure)?;
    if retry
        .as_ref()
        .is_some_and(|(expected, _)| *expected != account)
    {
        return Err(retry_failure(StoreError::Conflict));
    }
    let mut plans = Vec::new();
    let mut taken: HashSet<_> = store
        .occupied_import_paths()
        .await
        .map_err(store_error)?
        .into_iter()
        .collect();
    let mut total = 0u64;
    for s in &request.repositories {
        let repo = forge
            .repository(&s.source, &account)
            .await
            .map_err(provider::failure)?;
        if retry.as_ref().is_some_and(|(_, id)| *id != repo.id) {
            return Err(retry_failure(StoreError::Conflict));
        }
        if repo.permission == "read" && (!s.allow_readonly || !config::get().import.readonly) {
            return Err(error(READ_ONLY));
        }
        let mut name = s.name.clone();
        let mut skip = false;
        for n in 2..=1001 {
            let key = format!("{}/{name}", s.owner).to_ascii_lowercase();
            if taken.insert(key)
                && !install::present(
                    &bare_repo_path(&directory(), &s.owner, &name)
                        .map_err(|_| error("无效仓库名"))?,
                )
                .map_err(|_| error(OCCUPIED))?
            {
                break;
            }
            match request.collision {
                Collision::Skip => {
                    skip = true;
                    break;
                }
                Collision::Fail => return Err(error(OCCUPIED)),
                Collision::Rename => {
                    name = format!("{}-{n}", s.name);
                    if n == 1001 || valid_name(&name).is_err() {
                        return Err(error("自动改名失败，请缩短仓库名"));
                    }
                }
            }
        }
        if !skip {
            total = total.saturating_add(repo.size_kib);
            if repo.size_kib > max_size() / 1024 || total > config::get().import.batch_mib * 1024 {
                return Err(error("预计大小超过单仓库或批次限额"));
            }
        }
        plans.push(Plan {
            source: repo.source,
            owner: s.owner.clone(),
            name,
            remote_id: repo.id,
            branch: repo.branch,
            size_kib: repo.size_kib,
            allow_readonly: repo.permission == "read" && s.allow_readonly,
            history: request.history,
            skip,
        });
    }
    let mut confirmation = json!([reader.actor(), account, plans]);
    if let Access::Authorized { grant, .. } = &request.access {
        confirmation.as_array_mut().unwrap().push(json!(grant));
    }
    // A normal import of the same repository cannot confirm a retry, or vice versa.
    if let Some(item) = &request.retry_item {
        confirmation = json!({"retry_item": item, "plan": confirmation});
    }
    let digest = hex::encode(Sha256::digest(confirmation.to_string()));
    Ok((account, plans, digest))
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportPreview {
    items: Vec<Plan>,
    size_kib: u64,
    confirmation: String,
    visibility: &'static str,
}

/// Preview the exact sources, permissions and destination names. Does not reserve names.
#[utoipa::path(post,path="/api/v1/import-jobs/preview",operation_id="preview_import",tag="Imports",request_body=RequestPlan,
    responses((status=200,body=ImportPreview),(status=400),(status=403),(status=404),(status=409),(status=413),(status=422)))]
pub(super) async fn preview(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<RequestPlan>,
) -> ApiResult {
    let reader = reader(&auth, &headers)?;
    let _guard = input.access.acquire(&store, &reader).await?;
    let (_, plans, confirmation) = prepare(&store, &reader, &input).await?;
    // Another tab can finish a retry while we are fetching provider metadata.
    retry_source(&store, &reader, &input).await?;
    let allowed = store.import_destinations(&reader).await.map_err(failure)?;
    input.access.recheck(&store, &reader).await?;
    if plans.iter().any(|p| !allowed.contains(&p.owner)) {
        return Err(failure(StoreError::Forbidden));
    }
    let size: u64 = plans.iter().filter(|p| !p.skip).map(|p| p.size_kib).sum();
    Ok(private_json(ImportPreview {
        items: plans,
        size_kib: size,
        confirmation,
        visibility: "private",
    }))
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportTicket {
    id: String,
    confirmation: String,
}

/// Submit the preview request with its confirmation. Only the owner may inspect or cancel it.
#[utoipa::path(post,path="/api/v1/import-jobs",operation_id="submit_import",tag="Imports",request_body=RequestPlan,
    responses((status=202,body=ImportTicket),(status=400),(status=403),(status=404),(status=409),(status=413),(status=422),(status=500),(status=507)))]
pub(super) async fn submit(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<RequestPlan>,
) -> ApiResult {
    let reader = reader(&auth, &headers)?;
    let _guard = input.access.acquire(&store, &reader).await?;
    let (account, plans, digest) = prepare(&store, &reader, &input).await?;
    if input.confirmation.as_ref() != Some(&digest) {
        return Err(api_error::response(StatusCode::CONFLICT, CHANGED));
    }
    let estimated_kib: u64 = plans.iter().filter(|p| !p.skip).map(|p| p.size_kib).sum();
    if require_space(estimated_kib * 1024).is_err() {
        return Err(api_error::response(
            StatusCode::INSUFFICIENT_STORAGE,
            STORAGE_ERROR,
        ));
    }
    let id = uuid::Uuid::now_v7().to_string();
    let (provider, secret) = match input.access {
        Access::Personal { provider, pat } => (provider, Credential::Pat(pat)),
        Access::Authorized { provider, grant } => (provider, Credential::Grant(grant)),
    };
    let job = Job {
        id: id.clone(),
        user: reader.actor().to_owned(),
        provider: oauth::name(provider).into(),
        account,
        plans,
        secret,
        seconds: config::get().import.timeout as i64,
    };
    let key = configured_master_key().map_err(store_error)?;
    let total_bytes = config::get().import.total_mib << 20;
    if let Some(item) = input.retry_item {
        store
            .enqueue_import_retry_with_quota(&reader, job, &key, &item, total_bytes)
            .await
            .map_err(retry_failure)?;
    } else {
        store
            .enqueue_import_with_quota(&reader, job, &key, total_bytes)
            .await
            .map_err(failure)?;
    }
    Ok((
        StatusCode::ACCEPTED,
        private_json(ImportTicket {
            id,
            confirmation: digest,
        }),
    )
        .into_response())
}

/// List this account's imports, newest first.
#[utoipa::path(get,path="/api/v1/import-jobs",operation_id="list_imports",tag="Imports",
    responses((status=200,body=openapi::Items<ImportJobRecord>)))]
pub(super) async fn list(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> ApiResult {
    let items = store
        .user_imports(&reader(&auth, &headers)?)
        .await
        .map_err(failure)?;
    Ok(private_json(openapi::Items { items }))
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportReport {
    job: ImportJobRecord,
    items: Vec<jewel_store::imports::ImportResult>,
    excluded: Vec<&'static str>,
}

/// Read the job and contributor mappings from one authorization snapshot.
#[utoipa::path(get,path="/api/v1/import-jobs/{id}",operation_id="import_report",tag="Imports",
    responses((status=200,body=ImportReport),(status=404)))]
pub(super) async fn report(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let (job, items) = store
        .import_report(&reader(&auth, &headers)?, &id)
        .await
        .map_err(failure)?;
    Ok(private_json(ImportReport {
        job,
        items,
        excluded: vec![
            "Release 与附件",
            "Wiki",
            "Git LFS 对象（仅保留指针）",
            "Actions 历史",
            "Projects",
            "Discussions",
            "Star",
            "Webhook",
            "分支保护",
            "Secrets（无法导出）",
            "团队和成员",
            "标签与里程碑",
            "头像",
        ],
    }))
}

/// Cancel pending work, retaining already published repositories.
#[utoipa::path(post,path="/api/v1/import-jobs/{id}/cancel",operation_id="cancel_import",tag="Imports",
    responses((status=204),(status=404),(status=409),(status=500)))]
pub(super) async fn cancel(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    store
        .finish_import(&id, Some(&reader(&auth, &headers)?))
        .await
        .map_err(failure)?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "private, no-store")],
    )
        .into_response())
}

#[derive(Serialize, utoipa::ToSchema)]
struct PullHistory {
    pr_id: String,
    items: Vec<jewel_store::imports::HistoricalNote>,
}

/// Read archived discussion in chronological order. Imported reviews do not grant approval.
#[utoipa::path(get, path = "/api/v1/pull-requests/{id}/history", operation_id = "pull_history", tag = "Pull requests",
    responses((status = 200, body = PullHistory), (status = 404)))]
pub(super) async fn history(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> ApiResult {
    let items = store
        .import_notes(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(PullHistory { pr_id: id, items }),
    )
        .into_response())
}
/// Snapshot stream. Each connection starts with the latest job above the supplied event ID.
#[utoipa::path(get,path="/api/v1/import-jobs/{id}/events",operation_id="import_events",tag="Imports",
    params(("Last-Event-ID"=Option<String>,Header,description="Previous nonnegative snapshot number")),
    responses((status=200,body=String,content_type="text/event-stream"),(status=400),(status=404)))]
pub(super) async fn events(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let reader = reader(&auth, &headers)?;
    let mut job = store.own_import(&reader, &id).await.map_err(failure)?;
    const MAX_SEQUENCE: u64 = (1 << 53) - 1;
    let mut sequence = match headers.get("last-event-id").filter(|v| !v.is_empty()) {
        None => 0,
        Some(raw) => raw
            .to_str()
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v < MAX_SEQUENCE)
            .ok_or_else(|| error("Last-Event-ID"))?,
    };
    let (tx, rx) = mpsc::channel::<Result<Event, std::convert::Infallible>>(4);
    tokio::spawn(async move {
        let mut last = String::new();
        while !tx.is_closed() && sequence < MAX_SEQUENCE {
            let data = json!(job).to_string();
            if data != last {
                sequence += 1;
                let mut snapshot = json!(job);
                snapshot["sequence"] = json!(sequence);
                if tx
                    .send(Ok(Event::default()
                        .id(sequence.to_string())
                        .data(snapshot.to_string())))
                    .await
                    .is_err()
                {
                    break;
                }
                last = data;
            }
            if !matches!(job.state.as_str(), "queued" | "running") {
                break;
            }
            tokio::select! {
                _=tx.closed()=>break,
                _=sleep(Duration::from_millis(500))=>(),
            }
            let Ok(next) = store.own_import(&reader, &id).await else {
                break;
            };
            job = next;
        }
    });
    let mut response = Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::default())
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store, no-transform"),
    );
    Ok(response)
}

pub(super) async fn scheduler(store: Store) {
    let mut cleanup = std::time::Instant::now();
    loop {
        if cleanup.elapsed() >= Duration::from_secs(60) {
            if repository_rename::recover(&store).await.is_err() {
                tracing::warn!("repository rename pending; preserving evidence");
            }
            if repository_creation::recover(&store).await.is_err() {
                tracing::warn!("repository creation recovery unavailable");
            }
            if default_branch::recover(&store).await.is_err() {
                tracing::warn!("default branch recovery unavailable");
            }
            cleanup = std::time::Instant::now();
        }
        if let Ok(Some(id)) = store.next_import().await {
            let _ = run(&store, &id).await;
            // Outside the job timeout: a cancelled future may have already
            // renamed a fully checked repo or queued a SQLite COMMIT.
            if recover(&store).await.is_err() {
                tracing::warn!(job=%id, "import install recovery unavailable");
            }
            let _ = store.finish_import(&id, None).await;
        }
        sleep(Duration::from_millis(750)).await;
    }
}
async fn run(store: &Store, id: &str) -> Result<()> {
    use futures_util::{stream, StreamExt};

    let job = store.import_job(id).await?;
    let (pat, account, seconds) = store.import_access(id, &configured_master_key()?).await?;
    ensure!(seconds > 0);
    let provider = serde_json::from_value(json!(job.provider))?;
    let forge = match pat {
        Some(pat) => Forge::new(provider, &pat)?,
        None => Forge::authorized(store, GrantOwner::Job(id.to_owned()), provider, &account)?,
    };
    let work = async {
        let items = store.import_items(id).await?;
        // Only charge successfully published Git trees, including those from
        // before a restart. Never trust the provider's estimate as actual usage.
        let mut remaining = config::get().import.batch_mib << 20;
        for item in items.iter().filter(|i| i.state == "succeeded") {
            let bytes = store.import_git_bytes(&item.id).await?;
            remaining = remaining.saturating_sub(bytes);
        }
        let budget = budget::Budget::new(remaining, max_size());
        let pending = items
            .into_iter()
            .filter(|i| matches!(i.state.as_str(), "queued" | "running"));
        // Borrow the same Forge and budget. Drop every in-flight future before
        // scheduler recovery, including on timeout. No detached worker may
        // race with recovery of its installation intent.
        let mut work = stream::iter(pending)
            .map(|item| run_item(store, item, &job.user_id, &account, &forge, &budget))
            .buffer_unordered(config::get().import.parallelism);
        while let Some(result) = work.next().await {
            result?;
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        outcome = timeout(Duration::from_secs(seconds as u64), work) => outcome?,
        _ = async {
            loop {
                sleep(Duration::from_millis(500)).await;
                if !store.import_active(id).await.unwrap_or(false) {
                    break;
                }
            }
        } => bail!("import cancelled or expired"),
    }
}

async fn run_item(
    store: &Store,
    item: ImportItemRecord,
    actor: &str,
    account: &str,
    forge: &Forge,
    budget: &budget::Budget,
) -> Result<()> {
    // A restart can interrupt a history-page retry. Respect its persisted
    // deadline even before the first account or repository lookup.
    wait_for_history(store, &item).await?;
    store.import_progress(&item, "核对来源").await?;
    if let Err(e) = migrate(store, &item, actor, account, forge, budget).await {
        let message = if let Some(d) = e.downcast_ref::<provider::Diagnostic>() {
            d.0
        } else if matches!(e.downcast_ref::<StoreError>(), Some(StoreError::Forbidden)) {
            "server_access_denied"
        } else {
            "迁入失败，请检查 Git 读取权限、来源版本、历史完整性与体积限额"
        };
        // Record the refusal even if a file lock prevents immediate cleanup.
        store.fail_import_item(&item.id, message).await?;
    }
    install::finish(store, &item.id).await
}

async fn wait_for_history(store: &Store, item: &ImportItemRecord) -> Result<()> {
    // The enclosing job still owns cancellation, expiry and the concurrency
    // slot. Recheck the absolute deadline after waking (including clock steps).
    while let Some(at) = store.import_history_retry_at(item).await? {
        let millis = at
            .saturating_mul(1000)
            .saturating_sub(jiff::Timestamp::now().as_millisecond());
        sleep(Duration::from_millis(millis.clamp(1, 86_400_000) as u64)).await;
    }
    Ok(())
}

async fn verify_source(forge: &Forge, plan: &Plan, account: &str, limit: u64) -> Result<u64> {
    ensure!(
        forge.account().await? == account,
        provider::Diagnostic(CHANGED)
    );
    let remote = forge.repository(&plan.source, account).await?;
    ensure!(
        remote.id == plan.remote_id && remote.branch == plan.branch,
        provider::Diagnostic(CHANGED)
    );
    ensure!(
        remote.permission != "read" || (plan.allow_readonly && config::get().import.readonly),
        provider::Diagnostic(READ_ONLY)
    );
    ensure!(
        remote.size_kib <= limit / 1024,
        provider::Diagnostic(SIZE_ERROR)
    );
    Ok(remote.size_kib * 1024)
}

async fn migrate(
    store: &Store,
    item: &ImportItemRecord,
    actor: &str,
    account: &str,
    forge: &Forge,
    budget: &budget::Budget,
) -> Result<()> {
    let plan = &store.import_plan(&item.id).await?;
    ensure!(
        plan.owner == item.target_owner
            && plan.name == item.target_name
            && plan.source == item.source_url
    );
    ensure!(
        store.import_owners(actor).await?.contains(&plan.owner),
        StoreError::Forbidden
    );
    let (stage, nonce) = install::begin(store, item).await?;
    let repo = stage.join("repo");
    require_space(0)?;
    let estimate = verify_source(forge, plan, account, budget.limit()).await?;
    require_space(estimate)?;
    let history = if plan.history {
        forge.discussions(store, item, plan).await?
    } else {
        Vec::new()
    };
    store
        .import_progress(item, "抓取分支、标签与校验对象")
        .await?;
    require_space(estimate)?;
    let mut charge = budget.start();
    let (summary, authors) = git::transfer(forge, plan, &history, &repo, &mut charge).await?;
    let publication = Publication {
        branch: plan.branch.clone(),
        discussions: history,
        authors,
        summary,
    };
    // History pagination and Git transfer can run for minutes. Recheck the
    // live provider without the history cache before taking the writer lock.
    verify_source(forge, plan, account, budget.limit()).await?;
    store.import_progress(item, "发布私有仓库").await?;
    install::publish(store, item, &nonce, publication).await?;
    charge.commit();
    Ok(())
}
