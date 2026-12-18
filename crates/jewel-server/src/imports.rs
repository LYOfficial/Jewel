// SPDX-License-Identifier: GPL-3.0-or-later
//! One-shot forge imports. Only the server can select the source URL, author,
//! owner, visibility, queue state and publication path.
use super::*;
use anyhow::{bail, ensure};
use jewel_core::{validate_import_repository_name as valid_name, validate_import_source};
use jewel_store::{
    imports::{Job, Plan, Publication},
    ImportItemRecord, ImportJobRecord, UserRecord,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs};
use tokio::time::sleep;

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
    (StatusCode::BAD_REQUEST, Json(json!({"error":message}))).into_response()
}
pub(super) async fn actor(store: &Store, headers: &HeaderMap) -> Result<UserRecord, Response> {
    store
        .session_auth_user(bearer_token(headers).unwrap_or_default())
        .await
        .map_err(store_error)?
        .filter(|a| !a.must_change_password)
        .map(|a| a.user)
        .ok_or_else(|| StatusCode::FORBIDDEN.into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Access {
    provider: ExternalProvider,
    pat: String,
}

impl Access {
    fn connect(&self) -> Result<Forge, Response> {
        Forge::new(self.provider, &self.pat).map_err(|_| error("请填写有效的访问令牌"))
    }
}

pub(super) async fn discover(
    State(store): State<Store>,
    headers: HeaderMap,
    Json(input): Json<Access>,
) -> ApiResult {
    let user = actor(&store, &headers).await?;
    let mut forge = input.connect()?;
    let sources = store
        .imported_sources(&user.id)
        .await
        .map_err(store_error)?;
    let owners = store.import_owners(&user.id).await.map_err(store_error)?;
    let mut page = forge.discover(&sources).await.map_err(provider::failure)?;
    page["owners"] = json!(owners);
    page["default_owner"] = json!(user.username);
    page["max_mib"] = json!(max_size() >> 20);
    Ok(Json(page).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    source: String,
    owner: String,
    name: String,
    #[serde(default)]
    allow_readonly: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Collision {
    Skip,
    Rename,
    Fail,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestPlan {
    access: Access,
    repositories: Vec<Selection>,
    history: bool,
    collision: Collision,
    confirmation: Option<String>,
}

async fn prepare(
    store: &Store,
    user: &UserRecord,
    request: &RequestPlan,
) -> Result<(String, Vec<Plan>, String), Response> {
    if !(1..=20).contains(&request.repositories.len()) {
        return Err(error("每次请选择 1–20 个仓库"));
    }
    let forge = request.access.connect()?;
    let owners = store.import_owners(&user.id).await.map_err(store_error)?;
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
    let mut plans = Vec::new();
    let mut taken: HashSet<_> = store
        .repositories()
        .await
        .map_err(store_error)?
        .into_iter()
        .map(|r| format!("{}/{}", r.owner, r.name).to_ascii_lowercase())
        .collect();
    let mut total = 0u64;
    for s in &request.repositories {
        let repo = forge
            .repository(&s.source, &account)
            .await
            .map_err(provider::failure)?;
        if repo.permission == "read" && (!s.allow_readonly || !config::get().import.readonly) {
            return Err(error(READ_ONLY));
        }
        let mut name = s.name.clone();
        let mut skip = false;
        for n in 2..=1001 {
            let key = format!("{}/{name}", s.owner).to_ascii_lowercase();
            if taken.insert(key)
                && !bare_repo_path(&directory(), &s.owner, &name)
                    .map_err(|_| error("无效仓库名"))?
                    .exists()
            {
                break;
            }
            match request.collision {
                Collision::Skip => {
                    skip = true;
                    break;
                }
                Collision::Fail => return Err(error("目标仓库重名，请调整名称或选择跳过")),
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
    let digest = hex::encode(Sha256::digest(json!([user.id, account, plans]).to_string()));
    Ok((account, plans, digest))
}

pub(super) async fn preview(
    State(store): State<Store>,
    headers: HeaderMap,
    Json(input): Json<RequestPlan>,
) -> ApiResult {
    let user = actor(&store, &headers).await?;
    let (_, plans, confirmation) = prepare(&store, &user, &input).await?;
    let size: u64 = plans.iter().filter(|p| !p.skip).map(|p| p.size_kib).sum();
    Ok(Json(
        json!({"items":plans,"size_kib":size,"confirmation":confirmation,"visibility":"private"}),
    )
    .into_response())
}

pub(super) async fn submit(
    State(store): State<Store>,
    headers: HeaderMap,
    Json(input): Json<RequestPlan>,
) -> ApiResult {
    let user = actor(&store, &headers).await?;
    let (account, plans, digest) = prepare(&store, &user, &input).await?;
    if input.confirmation.as_ref() != Some(&digest) {
        return Err((StatusCode::CONFLICT, Json(json!({"error":CHANGED}))).into_response());
    }
    let estimated_kib: u64 = plans.iter().filter(|p| !p.skip).map(|p| p.size_kib).sum();
    if require_space(estimated_kib * 1024).is_err() {
        return Err((
            StatusCode::INSUFFICIENT_STORAGE,
            Json(json!({"error": STORAGE_ERROR})),
        )
            .into_response());
    }
    let id = uuid::Uuid::now_v7().to_string();
    let job = Job {
        id: id.clone(),
        user: user.id,
        provider: oauth::name(input.access.provider).into(),
        account,
        plans,
        secret: input.access.pat,
        seconds: config::get().import.timeout as i64,
    };
    store
        .enqueue_import(job, &configured_master_key().map_err(store_error)?)
        .await
        .map_err(store_error)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"id":id}))).into_response())
}

pub(super) async fn list(State(store): State<Store>, headers: HeaderMap) -> ApiResult {
    let user = actor(&store, &headers).await?;
    Ok(
        Json(json!({"items":store.user_imports(&user.id).await.map_err(store_error)?}))
            .into_response(),
    )
}
async fn own(store: &Store, headers: &HeaderMap, id: &str) -> Result<ImportJobRecord, Response> {
    let user = actor(store, headers).await?;
    let job = store.import_job(id).await.map_err(store_error)?;
    if job.user_id != user.id {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    Ok(job)
}
pub(super) async fn report(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let job = own(&store, &headers, &id).await?;
    let mut items = vec![];
    for item in store.import_items(&id).await.map_err(store_error)? {
        let summary = store.import_summary(&item.id).await.map_err(store_error)?;
        items.push(json!({"item":item,"summary":summary}));
    }
    Ok(Json(json!({"job":job,"items":items,"excluded":["Release 与附件","Wiki","Git LFS 对象（仅保留指针）","Actions 历史","Projects","Discussions","Star","Webhook","分支保护","Secrets（无法导出）","团队和成员","标签与里程碑","头像"]})).into_response())
}
pub(super) async fn cancel(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    own(&store, &headers, &id).await?;
    store.finish_import(&id, true).await.map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT.into_response())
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
pub(super) async fn events(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    own(&store, &headers, &id).await?;
    let (tx, rx) = mpsc::channel::<Result<Event, std::convert::Infallible>>(4);
    tokio::spawn(async move {
        let mut last = String::new();
        let mut sequence = headers
            .get("last-event-id")
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
            .unwrap_or_default();
        while !tx.is_closed() {
            let Ok(job) = own(&store, &headers, &id).await else {
                break;
            };
            let data = json!(job).to_string();
            if data != last {
                sequence = sequence.saturating_add(1);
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
            sleep(Duration::from_millis(500)).await;
        }
    });
    Ok(Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::default())
        .into_response())
}

pub(super) async fn scheduler(store: Store) {
    let mut cleanup = std::time::Instant::now();
    loop {
        if cleanup.elapsed() >= Duration::from_secs(60) {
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
            let _ = store.finish_import(&id, false).await;
        }
        sleep(Duration::from_millis(750)).await;
    }
}
async fn run(store: &Store, id: &str) -> Result<()> {
    let job = store.import_job(id).await?;
    let (pat, account, seconds) = store.import_access(id, &configured_master_key()?).await?;
    ensure!(seconds > 0);
    let provider = serde_json::from_value(json!(job.provider))?;
    let forge = Forge::new(provider, &pat)?;
    let work = async {
        let items = store.import_items(id).await?;
        // Only charge successfully published Git trees, including those from
        // before a restart. Never trust the provider's estimate as actual usage.
        let mut remaining = config::get().import.batch_mib << 20;
        for item in items.iter().filter(|i| i.state == "succeeded") {
            let bytes = store.import_git_bytes(&item.id).await?;
            remaining = remaining.saturating_sub(bytes);
        }
        for item in items {
            if !matches!(item.state.as_str(), "queued" | "running") {
                continue;
            }
            let plan = store.import_plan(&item.id).await?;
            store.import_progress(&item, "核对来源").await?;
            let result = tokio::select! {
                outcome = migrate(store, &item, &plan, &job.user_id, &account, &forge, remaining.min(max_size())) => outcome,
                _ = async {
                    loop {
                        sleep(Duration::from_millis(500)).await;
                        if !store.import_job(id).await.is_ok_and(|j| j.state == "running") {
                            break;
                        }
                    }
                } => Err(anyhow::anyhow!("cancelled")),
            };
            match result {
                Ok(bytes) => remaining = remaining.saturating_sub(bytes),
                Err(e) => {
                    let message = if let Some(d) = e.downcast_ref::<provider::Diagnostic>() {
                        d.0
                    } else if matches!(e.downcast_ref::<StoreError>(), Some(StoreError::Forbidden))
                    {
                        "server_access_denied"
                    } else {
                        "迁入失败，请检查 Git 读取权限、来源版本、历史完整性与体积限额"
                    };
                    // Preserve the actual refusal even if cleanup encounters a
                    // transient file lock. A committed item cannot be failed.
                    store.fail_import_item(&item.id, message).await?;
                }
            }
            install::finish(store, &item.id).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(seconds as u64), work).await;
    result??;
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
    plan: &Plan,
    actor: &str,
    account: &str,
    forge: &Forge,
    limit: u64,
) -> Result<u64> {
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
    let estimate = verify_source(forge, plan, account, limit).await?;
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
    let (summary, authors) = git::transfer(forge, plan, &history, &repo, limit).await?;
    let bytes = summary["bytes"].as_u64().context("import size")?;
    let publication = Publication {
        branch: plan.branch.clone(),
        discussions: history,
        authors,
        summary,
    };
    // History pagination and Git transfer can run for minutes. Recheck the
    // live provider without the history cache before taking the writer lock.
    verify_source(forge, plan, account, limit).await?;
    store.import_progress(item, "发布私有仓库").await?;
    install::publish(store, item, &nonce, publication).await?;
    Ok(bytes)
}
