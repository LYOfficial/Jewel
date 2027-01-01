// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::{Context, Result};
use axum::{
    body::{to_bytes, Body},
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{any, get, post},
    Json, Router,
};
use base64::Engine;
use clap::{Parser, Subcommand};
use jewel_actions::{build_job_plan, parse_deployment_config, parse_workflow, DeployCommandConfig};
use jewel_core::{ExternalProvider, MergeMethod, RunState};
use jewel_git::{
    append_checkpoint_checked, bare_repo_path, branch_head, branches, checkpoint_head,
    commit_edit_cas, create_branch_cas, diff_branches, list_tree, read_blob, read_edit_snapshot,
    EditTarget, FileChange, GitError,
};
use jewel_node::{
    ArtifactGetChunkRequest, ArtifactPutChunkRequest, DeployIdRequest, DeployPlanRequest,
    DeployRenewRequest, DeployStep, DeploymentPlan, DockerRpcParams, RpcRequest,
};
use jewel_ssh::{NodeSession, SshConnectOptions, SshServer};
use jewel_store::{
    CreateArtifactInput, CreateDeploymentInput, CreateIssueCommentInput, CreateIssueInput,
    CreateJobInput, CreateModelProfileInput, CreateOrganizationInput, CreatePullRequestInput,
    CreateReviewInput, CreateServerInput, CreateTaskInput, CreateUserInput, DeploymentAccess,
    DeploymentControl, JobAction, MasterKey, ReplayReader, RunOptions, ServerAccess, Store,
    StoreError, UpdateIssueInput,
};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
    process::Stdio,
};
use tokio::{
    io::AsyncWriteExt,
    net::TcpListener as TokioListener,
    process::Command as TokioCommand,
    sync::mpsc,
    time::{timeout, Duration},
};
use tokio_stream::wrappers::ReceiverStream;
use tower_http::cors::CorsLayer;

mod adaptation;
mod agents;
mod api_error;
mod backup;
mod checkpoints;
mod code_search;
mod config;
mod container_history;
mod data_disk;
mod default_branch;
mod deployment_follow_up;
mod doctor;
mod enrollment;
mod git_http;
mod git_ssh;
mod git_tokens;
mod imports;
mod logging;
mod login;
mod merge_pool;
mod metrics;
mod model_probe;
mod model_wire;
mod oauth;
mod openapi;
mod path_approvals;
mod probes;
mod proxy;
mod pushes;
mod registries;
mod registry_pulls;
mod relay;
mod releases;
mod repository_creation;
mod repository_rename;
mod repository_trash;
use repository_rename::RepositoryPath;
mod responses;
mod reviewer;
mod schedules;
mod server_access;
mod server_revocation;
mod server_rotation;
mod webhooks;
mod workflow_checks;
mod workflow_dispatch;
mod workflow_values;

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(RustEmbed)]
#[folder = "../../web/dist/"]
struct WebAssets;

#[derive(Debug, Parser)]
#[command(name = "jewel", version, about = "Agent-native private code forge")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Debug, Subcommand)]
enum Command {
    Serve,
    /// Write the OpenAPI JSON for this build without opening a data directory.
    #[command(name = "openapi")]
    OpenApi,
    Migrate,
    Doctor,
    GenMasterKey,
    Backup {
        #[arg(long)]
        output: PathBuf,
    },
    /// Rehearse a restore on a temporary copy without opening the live instance.
    VerifyBackup {
        #[arg(long)]
        input: PathBuf,
        /// Existing private directory with space for a full copy (default: system temp).
        #[arg(long)]
        scratch_dir: Option<PathBuf>,
        /// Also check JEWEL_MASTER_KEY against stored credential samples.
        #[arg(long)]
        check_key: bool,
        /// Print a machine-readable summary on success.
        #[arg(long)]
        json: bool,
    },
    Restore {
        #[arg(long)]
        input: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__jewel_receive")) {
        if pushes::receive().await.is_err() {
            anyhow::bail!("Jewel receive check failed");
        }
        return Ok(());
    }
    if let Ok(value) = std::env::var("JEWEL_IMPORT_ASKPASS") {
        return imports::askpass(value);
    }
    let command = Cli::parse().command;
    if matches!(command, Command::OpenApi) {
        serde_json::to_writer_pretty(std::io::stdout().lock(), &openapi::routes().1)?;
        return Ok(());
    }
    logging::init();
    if !matches!(
        command,
        Command::GenMasterKey | Command::VerifyBackup { .. }
    ) {
        config::init()?;
    }
    match command {
        Command::GenMasterKey => println!("{}", MasterKey::generate().to_base64()),
        Command::Doctor => doctor::check().await?,
        Command::Migrate => {
            let _lock = backup::lock_data()?;
            backup::preflight().await?;
            Store::connect(data_path())
                .await
                .context("connect database")?;
            println!("database migrations are ready");
        }
        Command::Backup { output } => backup::create(&output).await?,
        Command::VerifyBackup {
            input,
            scratch_dir,
            check_key,
            json,
        } => backup::verify(&input, scratch_dir.as_deref(), check_key, json).await?,
        Command::Restore { input } => backup::restore(&input).await?,
        Command::Serve => serve().await?,
        Command::OpenApi => unreachable!(),
    }
    Ok(())
}

async fn serve() -> Result<()> {
    let (host, port) = http_bind();
    let relay_rate = std::num::NonZeroU32::new(config::get().relay.bytes_per_second);
    let _lock = backup::lock_data()?;
    let store = Store::connect(data_path())
        .await
        .context("connect database")?
        .with_workflow_parallelism(config::get().jobs.max_parallel_per_workflow)
        .with_workflow_workspace_mib(config::get().jobs.workspace_mib_per_workflow)
        .with_workflow_artifact_bytes(config::get().jobs.workflow_artifact_bytes());
    repository_trash::recover(&store)
        .await
        .context("secure recycled repositories")?;
    repository_rename::recover(&store)
        .await
        .context("reconcile repository renames")?;
    repository_creation::recover(&store)
        .await
        .context("reconcile repository creations")?;
    imports::recover(&store)
        .await
        .context("reconcile repository imports")?;
    default_branch::recover(&store)
        .await
        .context("reconcile default branch changes")?;
    checkpoints::reconcile(&store, true)
        .await
        .context("reconcile interrupted checkpoint appends")?;
    agents::reconcile(&store, true)
        .await
        .context("reconcile interrupted agent publications")?;
    merge_pool::reconcile(&store, true)
        .await
        .context("reconcile interrupted PR merges")?;
    adaptation::flag_changes(&store).await?;
    if let Some(password) = store
        .ensure_bootstrap_admin()
        .await
        .context("ensure bootstrap administrator")?
    {
        let bootstrap_file = data_path()
            .parent()
            .unwrap_or_else(|| FsPath::new("data"))
            .join("bootstrap-admin.txt");
        if !bootstrap_file.exists() {
            std::fs::write(
                &bootstrap_file,
                format!("username=admin\npassword={password}\n"),
            )
            .context("write bootstrap administrator credentials")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(bootstrap_file, std::fs::Permissions::from_mode(0o600))
                    .context("protect bootstrap administrator credentials")?;
            }
        }
    }
    let _hooks = pushes::install()?;
    let proxy = proxy::start(&store).await?;
    let status = InstanceStatus {
        name: "Jewel",
        git_ssh: git_ssh::start(store.clone()).await?,
        version: env!("CARGO_PKG_VERSION"),
        status: "early-development",
    };
    let (forge, contract) = openapi::routes();
    let document = axum::body::Bytes::from(serde_json::to_vec(&contract)?);
    let app = Router::new()
        .route(
            "/api/v1/openapi.json",
            get(move || async move { ([(header::CONTENT_TYPE, "application/json")], document) }),
        )
        .route("/_next/{*path}", get(next_asset))
        .route("/logo.svg", get(logo))
        .route("/favicon.ico", get(logo))
        .fallback(get(index))
        .layer(tower_http::compression::CompressionLayer::new())
        .merge(forge)
        .layer(axum::Extension(status))
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/readyz", get(metrics::ready))
        .route("/metrics", get(metrics::scrape))
        .route("/manifest.webmanifest", get(manifest))
        .route("/sw.js", get(service_worker))
        .route("/assets/{*path}", get(asset))
        .layer(tower_http::limit::RequestBodyLimitLayer::new(
            2 * 1024 * 1024,
        ))
        .route("/git/{*path}", any(git_dispatch))
        .layer(axum::Extension(proxy.clone()))
        .layer(axum::Extension(oauth::Flows::default()))
        .layer(CorsLayer::new())
        .layer(axum::middleware::from_fn_with_state(
            store.clone(),
            require_api_token,
        ))
        .layer(axum::middleware::from_fn(security_headers))
        .layer(axum::middleware::from_fn(logging::access))
        .with_state(store.clone());
    let scheduler_store = store.clone();
    tokio::spawn(async move { job_scheduler(scheduler_store).await });
    tokio::spawn(artifact_collector(store.clone()));
    tokio::spawn(workflow_checks::scheduler(store.clone()));
    tokio::spawn(workflow_checks::watch::scheduler(store.clone()));
    tokio::spawn(schedules::scheduler(store.clone()));
    tokio::spawn(pushes::scheduler(store.clone()));
    tokio::spawn(webhooks::scheduler(store.clone()));
    tokio::spawn(releases::scheduler(store.clone(), relay_rate, proxy));
    let retention = config::get().relay.archive_retention_days;
    if retention != 0 {
        tokio::spawn(releases::collect_archives(store.clone(), retention));
    }
    tokio::spawn(agents::scheduler(store.clone()));
    tokio::spawn(checkpoints::cleanup(store.clone()));
    tokio::spawn(adaptation::cleanup(store.clone()));
    tokio::spawn(reviewer::scheduler(store.clone()));
    tokio::spawn(merge_pool::scheduler(store.clone()));
    tokio::spawn(imports::scheduler(store.clone()));
    tokio::spawn(oauth::expire_grants(store.clone()));
    let listener = TokioListener::bind((host, port))
        .await
        .context("bind HTTP listener")?;
    tokio::spawn(probes::scheduler(
        store,
        config::get().probes.interval_seconds,
    ));
    tracing::info!(port, "Jewel HTTP server started");
    axum::serve(listener, app).await.context("serve HTTP")?;
    Ok(())
}

fn public_api(path: &str) -> bool {
    matches!(
        path,
        "/api/v1/auth/status"
            | "/api/v1/auth/login"
            | "/api/v1/oauth/providers"
            | "/api/v1/oauth/start"
            | "/api/v1/oauth/finish"
    )
}

async fn require_api_token(
    State(store): State<Store>,
    mut request: Request<Body>,
    next: axum::middleware::Next,
) -> Response {
    let protected =
        request.uri().path().starts_with("/api/") || request.uri().path().starts_with("/git/");
    if protected {
        // Axum supplies MatchedPath for registered routes, including dynamic
        // ones, but not the SPA fallback. Never dispatch an unmatched API read.
        if request.uri().path().starts_with("/api/v1/")
            && matches!(
                *request.method(),
                axum::http::Method::GET | axum::http::Method::HEAD
            )
            && request
                .extensions()
                .get::<axum::extract::MatchedPath>()
                .is_none()
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        if public_api(request.uri().path()) {
            return next.run(request).await;
        }
        {
            let expected = std::env::var("JEWEL_API_TOKEN").unwrap_or_default();
            let supplied = request
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "));
            let gateway_token = request
                .headers()
                .get("x-jewel-gateway-token")
                .and_then(|value| value.to_str().ok());
            let static_token_valid = !expected.is_empty()
                && supplied.is_some_and(|value| {
                    constant_time_equal(value.as_bytes(), expected.as_bytes())
                });
            let session_auth = if static_token_valid {
                None
            } else if let Some(value) = supplied {
                store.session_auth_user(value).await.ok().flatten()
            } else {
                None
            };
            let session_token_valid = session_auth.is_some();
            let git = request.uri().path().starts_with("/git/");
            if git && !static_token_valid && !session_token_valid {
                if let Some(grant) = git_tokens::authenticate(&store, request.headers()).await {
                    let actor = grant.user_id.clone();
                    request.extensions_mut().insert(grant);
                    return jewel_store::with_request_actor(actor, next.run(request)).await;
                }
            }
            let git_token_valid = if request.uri().path().starts_with("/git/")
                && ((request.method() == axum::http::Method::POST
                    && request.uri().path().ends_with("/git-upload-pack"))
                    || (request.method() == axum::http::Method::GET
                        && request.uri().path().ends_with("/info/refs")
                        && request.uri().query() == Some("service=git-upload-pack")))
                && !static_token_valid
                && !session_token_valid
            {
                let parts: Vec<&str> = request.uri().path()[5..].split('/').collect();
                match (supplied, parts.first(), parts.get(1)) {
                    (Some(token), Some(owner), Some(repository)) => {
                        let repository = repository.strip_suffix(".git").unwrap_or(repository);
                        store
                            .job_git_token_allows(token, owner, repository)
                            .await
                            .unwrap_or(false)
                    }
                    _ => false,
                }
            } else {
                false
            };
            if session_auth
                .as_ref()
                .is_some_and(|user| user.must_change_password)
                && !matches!(
                    request.uri().path(),
                    "/api/v1/auth/change-password" | "/api/v1/auth/me" | "/api/v1/auth/logout"
                )
            {
                return api_error::response(StatusCode::FORBIDDEN, "password change required");
            }
            let gateway_token_valid = if request
                .uri()
                .path()
                .strip_prefix("/api/v1/models/")
                .and_then(|path| path.strip_suffix("/chat"))
                .is_some_and(|id| !id.is_empty() && !id.contains('/'))
            {
                match gateway_token {
                    Some(token) => store.gateway_token_is_valid(token).await.unwrap_or(false),
                    None => false,
                }
            } else {
                false
            };
            if !static_token_valid
                && !session_token_valid
                && !git_token_valid
                && !gateway_token_valid
            {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(
                        header::WWW_AUTHENTICATE,
                        if git {
                            "Basic realm=\"Jewel Git\""
                        } else {
                            "Bearer"
                        },
                    )],
                    if git {
                        Json(json!({"error":"authentication required"})).into_response()
                    } else {
                        api_error::response(StatusCode::UNAUTHORIZED, "authentication required")
                    },
                )
                    .into_response();
            }
            if let Err(error) = server_access::authorize(
                &store,
                session_auth.as_ref(),
                request.uri().path(),
                !request.method().is_safe(),
            )
            .await
            {
                return store_error(error);
            }
            // A search body or a history walk can outlive the original grant.
            // Recheck the same session before returning any code to the caller.
            let read_pin = session_auth.as_ref().and_then(|auth| {
                let route = request.uri().path().strip_prefix("/api/v1/repositories/")?;
                let mut parts = route.split('/');
                let (owner, name, action) = (parts.next()?, parts.next()?, parts.next()?);
                if parts.next().is_some()
                    || !(action == "search"
                        || (request.method().is_safe()
                            && matches!(action, "tree" | "blob" | "commits" | "branches" | "tags")))
                {
                    return None;
                }
                Some(jewel_store::GitGrant::session(
                    supplied?, &auth.user, owner, name,
                ))
            });
            let actor = if let Some(auth) = session_auth {
                let id = auth.user.id.clone();
                request.extensions_mut().insert(auth);
                id
            } else if static_token_valid {
                "api-token".to_owned()
            } else {
                "service".to_owned()
            };
            let response = jewel_store::with_request_actor(actor, next.run(request)).await;
            // A missing or unpublished repository has no grant to recheck.
            // Preserve its generic 404 instead of turning it into a 403.
            if let Some(pin) = read_pin.filter(|_| response.status() != StatusCode::NOT_FOUND) {
                if !pin.check(&store, false).await.unwrap_or(false) {
                    return store_error(StoreError::Forbidden);
                }
            }
            return response;
        }
    }
    next.run(request).await
}

async fn security_headers(request: Request<Body>, next: axum::middleware::Next) -> Response {
    let path = request.uri().path();
    let api = path.starts_with("/api/v1/");
    let sensitive = path.starts_with("/api/") || path.starts_with("/git/");
    let mut response = if sensitive
        && !request.method().is_safe()
        && request
            .headers()
            .get("sec-fetch-site")
            .is_some_and(|site| site != "same-origin")
    {
        if api {
            api_error::response(StatusCode::FORBIDDEN, "cross_origin_write")
        } else {
            (
                StatusCode::FORBIDDEN,
                Json(json!({"error":"cross_origin_write"})),
            )
                .into_response()
        }
    } else {
        next.run(request).await
    };
    if api {
        api_error::normalize(&mut response);
    }
    let headers = response.headers_mut();
    if sensitive {
        headers
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
    }
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
        ),
    );
    response
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    for index in 0..left.len().max(right.len()) {
        difference |= usize::from(
            left.get(index).copied().unwrap_or_default()
                ^ right.get(index).copied().unwrap_or_default(),
        );
    }
    difference == 0
}

#[derive(Deserialize, utoipa::ToSchema)]
struct AuthChangePasswordRequest {
    username: String,
    #[schema(write_only, min_length = 12)]
    password: String,
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

/// Check local login availability.
#[utoipa::path(get, path = "/api/v1/auth/status", tag = "Session", responses((status = 200, body = openapi::AuthStatus)))]
async fn auth_status(State(store): State<Store>) -> impl IntoResponse {
    match store.setup_required().await {
        Ok(setup_required) => Json(openapi::AuthStatus {
            setup_required,
            login_available: true,
        })
        .into_response(),
        Err(error) => store_error(error),
    }
}

/// Read the current identity. An automation credential has no user identity.
#[utoipa::path(get, path = "/api/v1/auth/me", tag = "Session", responses((status = 200, body = openapi::Identity)))]
async fn auth_me(State(store): State<Store>, headers: HeaderMap) -> Response {
    match store
        .session_auth_user(bearer_token(&headers).unwrap_or_default())
        .await
    {
        Ok(identity) => Json(openapi::Identity { identity }).into_response(),
        Err(error) => store_error(error),
    }
}

async fn dashboard(
    store: &Store,
    auth: &server_access::Session,
    headers: &HeaderMap,
) -> Result<jewel_store::DashboardRead, Response> {
    store
        .dashboard(server_access::optional_session(auth, headers)?)
        .await
        .map_err(store_error)
}

fn private_json(value: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(value)).into_response()
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
struct NotificationQuery {
    #[param(minimum = 1, default = 1)]
    page: Option<u32>,
    #[param(minimum = 1, maximum = 50, default = 12)]
    limit: Option<u32>,
    #[param(default = false)]
    unread: Option<bool>,
}

/// Human inbox. Totals cover all visible items before filtering and paging.
#[utoipa::path(get, path = "/api/v1/notifications", tag = "Dashboard", params(NotificationQuery),
    responses((status = 200, body = jewel_store::Inbox), (status = 400, description = "Invalid page or limit")))]
async fn notifications(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(query): Query<NotificationQuery>,
) -> Result<Response, Response> {
    let inbox = dashboard(&store, &auth, &headers)
        .await?
        .inbox(
            query.page.unwrap_or(1),
            query.limit.unwrap_or(12),
            query.unread.unwrap_or(false),
        )
        .await
        .map_err(store_error)?;
    Ok(private_json(inbox))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct ReadNotifications {
    /// Occurrence IDs, each 32 hexadecimal characters.
    #[schema(min_items = 1, max_items = 50)]
    ids: Vec<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct NotificationReceipt {
    changed: u64,
}

/// Mark still-visible occurrences read for the original human session.
#[utoipa::path(post, path = "/api/v1/notifications/read", tag = "Dashboard", request_body = ReadNotifications,
    responses((status = 200, body = NotificationReceipt), (status = 400, description = "Invalid notification IDs"),
    (status = 413, description = "Body exceeds 16 KiB")))]
async fn read_notifications(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<ReadNotifications>,
) -> Result<Response, Response> {
    let changed = store
        .mark_notifications_read(server_access::member_session(&auth, &headers)?, &input.ids)
        .await
        .map_err(store_error)?;
    Ok(private_json(NotificationReceipt { changed }))
}

#[derive(Clone, Serialize, utoipa::ToSchema)]
struct InstanceStatus {
    name: &'static str,
    git_ssh: Option<git_ssh::Endpoint>,
    version: &'static str,
    status: &'static str,
}

/// Read build information and the optional Git SSH endpoint.
#[utoipa::path(get, path = "/api/v1/status", tag = "Instance", responses((status = 200, body = InstanceStatus)))]
async fn instance_status(
    axum::Extension(status): axum::Extension<InstanceStatus>,
) -> Json<InstanceStatus> {
    Json(status)
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
struct Dashboard {
    status: InstanceStatus,
    identity: Option<jewel_store::AuthUserRecord>,
    repositories: Vec<jewel_store::VisibleRepository>,
    tasks: Vec<jewel_store::TaskRecord>,
    runs: Vec<jewel_store::RunRecord>,
    /// Visible runs with unreadable state, excluded from the list and its metrics.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = usize, required = false, minimum = 1)]
    omitted_runs: Option<usize>,
    servers: Vec<probes::ServerView>,
    models: Vec<jewel_store::ModelProfileRecord>,
    deployments: Vec<jewel_store::DeploymentRecord<Option<String>>>,
    deployment_counts: jewel_store::DeploymentCounts,
    pull_requests: Vec<jewel_store::PullRequestRecord>,
    users: Vec<jewel_store::UserRecord>,
    organizations: Vec<jewel_store::OrganizationRecord>,
    inbox: Option<jewel_store::Inbox>,
}

/// One authorized snapshot, including the four newest visible deployments and first five notifications.
#[utoipa::path(get, path = "/api/v1/bootstrap", tag = "Dashboard", responses((status = 200, body = Dashboard)))]
async fn bootstrap(
    State(store): State<Store>,
    axum::Extension(status): axum::Extension<InstanceStatus>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let identity = view.identity().await.map_err(store_error)?;
    let directory = identity.is_none() || view.admin();
    let inbox = if identity.is_some() {
        Some(view.inbox(1, 5, false).await.map_err(store_error)?)
    } else {
        None
    };
    let recent = view
        .deployment_history(&jewel_store::DeploymentQuery {
            limit: Some(4),
            ..Default::default()
        })
        .await
        .map_err(store_error)?;
    let runs = view.runs().await.map_err(store_error)?;
    let result = Dashboard {
        status,
        identity,
        inbox,
        deployments: recent.items,
        deployment_counts: recent.counts,
        repositories: view.repositories().await.map_err(store_error)?,
        tasks: view.tasks().await.map_err(store_error)?,
        runs: runs.items,
        omitted_runs: runs.omitted,
        servers: probes::server_rows(view.servers().await.map_err(store_error)?, view.admin()),
        models: view.models().await.map_err(store_error)?,
        pull_requests: view.pulls().await.map_err(store_error)?,
        users: if directory {
            view.users().await.map_err(store_error)?
        } else {
            vec![]
        },
        organizations: if directory {
            view.organizations().await.map_err(store_error)?
        } else {
            vec![]
        },
    };
    drop(view);
    Ok(private_json(result))
}

/// Change the password and invalidate other sessions.
#[utoipa::path(post, path = "/api/v1/auth/change-password", tag = "Session", request_body = AuthChangePasswordRequest,
    responses((status = 200, body = openapi::PasswordReceipt), (status = 409, description = "Username taken")))]
async fn auth_change_password(
    State(store): State<Store>,
    headers: HeaderMap,
    Json(request): Json<AuthChangePasswordRequest>,
) -> impl IntoResponse {
    let token = match bearer_token(&headers) {
        Some(token) => token,
        None => return api_error::response(StatusCode::UNAUTHORIZED, "session token required"),
    };
    let user = match store.session_user(token).await {
        Ok(Some(user)) => user,
        Ok(None) => return api_error::response(StatusCode::UNAUTHORIZED, "session expired"),
        Err(error) => return store_error(error),
    };
    match store
        .change_credentials(&user.id, &request.username, &request.password, Some(token))
        .await
    {
        Ok(user) => (
            StatusCode::OK,
            Json(openapi::PasswordReceipt {
                user,
                must_change_password: false,
            }),
        )
            .into_response(),
        Err(StoreError::Conflict) => {
            api_error::response(StatusCode::CONFLICT, "username already exists")
        }
        Err(error) => store_error(error),
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct AuditReceipt {
    accepted: bool,
}

/// Submit JSON as the payload of a client.submitted event. Administrator or automation only.
#[utoipa::path(post, path = "/api/v1/audit", tag = "Administration", request_body = serde_json::Value,
    responses((status = 202, body = AuditReceipt), (status = 400, description = "Invalid JSON"),
        (status = 413, description = "Body exceeds 16 KiB"), (status = 500, body = AuditReceipt)))]
async fn audit(
    axum::extract::State(store): axum::extract::State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::optional_session(&auth, &headers)?;
    match store.submit_audit(session, body).await {
        Ok(()) => Ok((StatusCode::ACCEPTED, Json(AuditReceipt { accepted: true }))),
        Err(StoreError::Forbidden) => Err(store_error(StoreError::Forbidden)),
        Err(_) => Err(api_error::with(
            StatusCode::INTERNAL_SERVER_ERROR,
            "audit_failed",
            AuditReceipt { accepted: false },
        )),
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct CreateUserRequest {
    username: String,
    display_name: String,
    #[serde(default = "default_user_kind")]
    kind: String,
}

fn default_user_kind() -> String {
    "human".into()
}

/// List identities as an administrator.
#[utoipa::path(get, path = "/api/v1/users", tag = "Administration", responses((status = 200, body = openapi::Items<jewel_store::UserRecord>)))]
async fn list_users(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let items = view.users().await.map_err(store_error)?;
    drop(view);
    Ok(private_json(openapi::Items { items }))
}

/// Create an identity without password credentials, or return the matching identity.
#[utoipa::path(post, path = "/api/v1/users", tag = "Administration", request_body = CreateUserRequest,
    responses((status = 201, body = jewel_store::UserRecord), (status = 200, body = jewel_store::UserRecord)))]
async fn create_user(
    State(store): State<Store>,
    Json(request): Json<CreateUserRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_user(
            &id,
            &CreateUserInput {
                username: &request.username,
                display_name: &request.display_name,
                kind: &request.kind,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(StoreError::Conflict) => match store.user_by_username(&request.username).await {
            Ok(item) if item.kind == request.kind => (StatusCode::OK, Json(item)).into_response(),
            Ok(_) | Err(StoreError::NotFound) => store_error(StoreError::Conflict),
            Err(error) => store_error(error),
        },
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct CreateOrganizationRequest {
    name: String,
    slug: String,
}

/// List organizations as an administrator.
#[utoipa::path(get, path = "/api/v1/organizations", tag = "Administration", responses((status = 200, body = openapi::Items<jewel_store::OrganizationRecord>)))]
async fn list_organizations(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let items = view.organizations().await.map_err(store_error)?;
    drop(view);
    Ok(private_json(openapi::Items { items }))
}

/// Reserve an organization namespace.
#[utoipa::path(post, path = "/api/v1/organizations", tag = "Administration", request_body = CreateOrganizationRequest,
    responses((status = 201, body = jewel_store::OrganizationRecord), (status = 400, description = "Invalid or occupied namespace")))]
async fn create_organization(
    State(store): State<Store>,
    Json(request): Json<CreateOrganizationRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_organization(
            &id,
            &CreateOrganizationInput {
                name: &request.name,
                slug: &request.slug,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn git_info_refs(
    Path((owner, repo)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let service = match query.get("service").map(String::as_str) {
        Some("git-upload-pack") => "git-upload-pack",
        Some("git-receive-pack") => "git-receive-pack",
        _ => return git_error(StatusCode::BAD_REQUEST),
    };
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return git_error(status),
    };
    advertise_git(path, service, headers).await
}

async fn advertise_git(path: RepositoryPath, service: &str, headers: HeaderMap) -> Response {
    let command = if service == "git-upload-pack" {
        "upload-pack"
    } else {
        "receive-pack"
    };
    let Ok((mut process, _guard)) = git_ssh::pack(&path, command, None).await else {
        return git_error(StatusCode::INTERNAL_SERVER_ERROR);
    };
    process
        .args(["--stateless-rpc", "--advertise-refs", "--"])
        .arg(&*path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(protocol) = headers
        .get("git-protocol")
        .and_then(|value| value.to_str().ok())
    {
        process.env("GIT_PROTOCOL", protocol);
    }
    match timeout(Duration::from_secs(30), process.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            let service_line = format!("# service={service}\n");
            let prefix = format!("{:04x}{service_line}0000", 4 + service_line.len());
            let mut body = prefix.into_bytes();
            body.extend(output.stdout);
            let content_type =
                HeaderValue::from_str(&format!("application/x-{service}-advertisement"))
                    .expect("static git service content type");
            (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], body).into_response()
        }
        _ => git_error(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn git_dispatch(
    State(store): State<Store>,
    Path(path): Path<String>,
    request: Request<Body>,
) -> Response {
    let mut parts = path.split('/');
    let owner = match parts.next() {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => return git_error(StatusCode::NOT_FOUND),
    };
    let repo = match parts.next() {
        Some(value) if !value.is_empty() => value.strip_suffix(".git").unwrap_or(value).to_owned(),
        _ => return git_error(StatusCode::NOT_FOUND),
    };
    let action = match (parts.next(), parts.next(), parts.next()) {
        (Some("info"), Some("refs"), None) => "info/refs",
        (Some("git-upload-pack"), None, None) => "git-upload-pack",
        (Some("git-receive-pack"), None, None) => "git-receive-pack",
        _ => return git_error(StatusCode::NOT_FOUND),
    };
    let (request_parts, body) = request.into_parts();
    let write = action == "git-receive-pack"
        || (action == "info/refs" && request_parts.uri.query() != Some("service=git-upload-pack"));
    let session;
    let grant = if let Some(auth) = request_parts
        .extensions
        .get::<jewel_store::AuthUserRecord>()
    {
        let Some(secret) = bearer_token(&request_parts.headers) else {
            return git_error(StatusCode::FORBIDDEN);
        };
        session = jewel_store::GitGrant::session(secret, &auth.user, &owner, &repo);
        Some(&session)
    } else {
        request_parts.extensions.get::<jewel_store::GitGrant>()
    };
    if let Some(token) = grant {
        if token.owner != owner
            || token.name != repo
            || !token.check(&store, write).await.unwrap_or(false)
        {
            return git_error(StatusCode::FORBIDDEN);
        }
    }
    if action == "info/refs" && request_parts.method == axum::http::Method::GET {
        let query: HashMap<String, String> = request_parts
            .uri
            .query()
            .unwrap_or_default()
            .split('&')
            .filter_map(|item| item.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        return git_info_refs(
            Path((owner, repo)),
            axum::extract::Query(query),
            request_parts.headers,
        )
        .await
        .into_response();
    }
    if request_parts.method != axum::http::Method::POST || action == "info/refs" {
        return git_error(StatusCode::METHOD_NOT_ALLOWED);
    }
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return git_error(status),
    };
    let command = if action == "git-receive-pack" {
        "receive-pack"
    } else {
        "upload-pack"
    };
    let hook = if command != "receive-pack" {
        None
    } else {
        let (actor, transport) = match grant {
            None => ("", "static"),
            Some(g) if g.agent_prefix.is_some() => (g.user_id.as_str(), "agent"),
            Some(g) => (g.user_id.as_str(), "http"),
        };
        match pushes::Hook::load(&store, &owner, &repo, actor, transport).await {
            Ok(hook) => Some(hook),
            Err(_) => return git_error(StatusCode::INTERNAL_SERVER_ERROR),
        }
    };
    git_http::rpc(
        path,
        command,
        request_parts.headers,
        body,
        hook,
        grant.map(|g| (&store, g)),
    )
    .await
}

fn git_error(status: StatusCode) -> Response {
    (
        status,
        Json(json!({ "error": "git transport request failed" })),
    )
        .into_response()
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct CreateRepositoryRequest {
    owner: String,
    name: String,
    /// Initial branch name, up to 128 characters and 250 UTF-8 bytes per path segment.
    /// The agent namespace is reserved for Run publications.
    #[serde(default = "default_branch")]
    #[schema(default = "main", min_length = 1, max_length = 128)]
    default_branch: String,
    #[serde(default = "default_visibility")]
    #[schema(default = "private", pattern = "^(private|internal|public)$")]
    visibility: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateIssueRequest {
    /// Nonblank. Maximum 200 UTF-8 bytes.
    title: String,
    #[serde(default)]
    body: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct UpdateIssueRequest {
    expected_revision: i64,
    title: String,
    body: String,
    #[schema(pattern = "^(open|closed)$")]
    state: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateIssueCommentRequest {
    body: String,
}

fn default_branch() -> String {
    "main".into()
}
fn default_visibility() -> String {
    "private".into()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
struct RepositoryResponse {
    repository: jewel_store::RepositoryRecord,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct GitBrowseQuery {
    /// Branch, tag or reachable full commit ID. Omit for the repository default branch.
    ref_name: Option<String>,
    /// Literal repository-relative file or directory path.
    #[serde(default)]
    path: String,
    /// Page size, clamped to 1–100.
    #[serde(default = "default_history_limit")]
    #[param(default = 20)]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct RepositoryCommitRequest {
    branch: String,
    #[serde(default)]
    initialize: bool,
    create_from: Option<String>,
    expected_head: String,
    message: String,
    #[schema(max_items = 100)]
    changes: Vec<RepositoryFileChange>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct RepositoryFileChange {
    path: String,
    /// Required. Use null to delete, an empty string to write an empty file.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    content: Option<String>,
    #[serde(default)]
    create_only: bool,
    #[serde(default)]
    previous_path: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct NewFileRequest {
    branch: String,
    #[serde(default)]
    initialize: bool,
    expected_head: String,
    path: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct RepositoryBranchRequest {
    name: String,
    /// Omit to branch from the repository default. Explicit null is invalid.
    #[serde(default, deserialize_with = "provided_branch")]
    #[schema(value_type = String, required = false, min_length = 1)]
    from_branch: Option<String>,
}

fn provided_branch<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn browse_reference(path: &FsPath, requested: Option<String>) -> Result<String, GitError> {
    if let Some(reference) = requested {
        return Ok(reference);
    }
    let head = git_ssh::default_ref(path).map_err(|_| GitError::InvalidRef)?;
    Ok(jewel_git::browse_branch_name(&head)?.to_owned())
}

fn default_history_limit() -> usize {
    20
}

fn browse_repository_path(owner: &str, repo: &str) -> Result<RepositoryPath, StatusCode> {
    let database_path = data_path();
    let data_dir = database_path
        .parent()
        .unwrap_or_else(|| FsPath::new("data"));
    let path = bare_repo_path(data_dir, owner, repo).map_err(|_| StatusCode::BAD_REQUEST)?;
    if owner.ends_with('.') || repository_trash::hidden(&path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let path = RepositoryPath::open(path).ok_or(StatusCode::CONFLICT)?;
    if repository_trash::physical_path(&path)
        && default_branch::visible(&path)
        && matches!(std::fs::symlink_metadata(path.join(imports::MARKER)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        Ok(path)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

async fn browse_code(
    (owner, repo): (String, String),
    read: impl FnOnce(&FsPath) -> Result<serde_json::Value, GitError> + Send + 'static,
) -> Response {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return api_error::response(status, "repository not found"),
    };
    let Ok(slot) = SLOTS.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        match read(&path) {
            Ok(value) => {
                ([(header::CACHE_CONTROL, "private, no-store")], Json(value)).into_response()
            }
            Err(error) => api_error::response(StatusCode::BAD_REQUEST, &api_error::git(&error)),
        }
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// List a directory. The initial branch of an empty repository has an empty root.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/tree", tag = "Code",
    params(("ref_name" = Option<String>, Query, description = "Defaults to the repository default branch"), ("path" = Option<String>, Query)),
    responses((status = 200, body = openapi::Tree), (status = 429, description = "Browse capacity reached")))]
async fn repository_tree(
    Path(repo): Path<(String, String)>,
    Query(query): Query<GitBrowseQuery>,
) -> Response {
    browse_code(repo, move |path| {
        let reference = browse_reference(path, query.ref_name)?;
        let oid = match jewel_git::browse_commit(path, &reference) {
            Err(GitError::NotFound)
                if query.path.is_empty()
                    && !reference.starts_with("refs/tags/")
                    && jewel_git::check_initial_branch(
                        path,
                        reference.strip_prefix("refs/heads/").unwrap_or(&reference),
                    )
                    .is_ok() =>
            {
                return Ok(json!(openapi::Tree {
                    items: vec![],
                    r#ref: reference,
                    path: query.path,
                    empty_repository: Some(true)
                }));
            }
            result => result?,
        };
        let items = list_tree(path, &oid, &query.path)?;
        Ok(json!(openapi::Tree {
            items,
            r#ref: reference,
            path: query.path,
            empty_repository: None
        }))
    })
    .await
}

/// Read a text file of at most 1 MiB.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/blob", tag = "Code",
    params(("ref_name" = Option<String>, Query, description = "Defaults to the repository default branch"), ("path" = String, Query)),
    responses((status = 200, body = openapi::Blob), (status = 429, description = "Browse capacity reached")))]
async fn repository_blob(
    Path(repo): Path<(String, String)>,
    Query(query): Query<GitBrowseQuery>,
) -> Response {
    browse_code(repo, move |path| {
        let reference = browse_reference(path, query.ref_name)?;
        let oid = jewel_git::browse_commit(path, &reference)?;
        let content = read_blob(path, &oid, &query.path, 1024 * 1024)?;
        Ok(json!(openapi::Blob {
            content,
            r#ref: reference,
            path: query.path
        }))
    })
    .await
}

/// Page through history. Pass the returned head as ref_name on subsequent pages.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/commits", tag = "Code", params(GitBrowseQuery),
    responses((status = 200, body = openapi::History), (status = 429, description = "Browse capacity reached")))]
async fn repository_commits(
    Path(repo): Path<(String, String)>,
    Query(query): Query<GitBrowseQuery>,
) -> Response {
    browse_code(repo, move |path| {
        let reference = browse_reference(path, query.ref_name)?;
        let oid = jewel_git::browse_commit(path, &reference)?;
        let (items, more) =
            jewel_git::commit_page(path, &oid, &query.path, query.offset, query.limit)?;
        Ok(json!(openapi::History {
            items,
            more,
            head: oid
        }))
    })
    .await
}

/// List visible branches and the initial branch when the repository is empty.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/branches", tag = "Code",
    responses((status = 200, body = openapi::Branches), (status = 429, description = "Browse capacity reached")))]
async fn repository_branches(Path(repo): Path<(String, String)>) -> Response {
    browse_code(repo, |path| {
        let items = branches(path)?;
        let initial_branch = if items.is_empty() {
            git_ssh::default_ref(path).ok().and_then(|head| {
                let branch = head.strip_prefix("refs/heads/")?;
                jewel_git::check_initial_branch(path, branch).ok()?;
                Some(branch.to_owned())
            })
        } else {
            None
        };
        Ok(json!(openapi::Branches {
            items,
            initial_branch
        }))
    })
    .await
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct TagQuery {
    #[serde(default)]
    offset: usize,
    /// Page size, clamped to 1–100.
    #[param(default = 25)]
    limit: Option<usize>,
    /// Literal tag name substring.
    #[serde(default)]
    #[param(max_length = 128)]
    q: String,
}

/// List tags in descending creator date order.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/tags", tag = "Code", params(TagQuery),
    responses((status = 200, body = openapi::Tags), (status = 429, description = "Browse capacity reached")))]
async fn repository_tags(
    Path(repo): Path<(String, String)>,
    Query(query): Query<TagQuery>,
) -> Response {
    static TAG_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let Ok(slot) = TAG_SLOTS.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    browse_code(repo, move |path| {
        let _slot = slot;
        let (items, more) =
            jewel_git::tags(path, query.offset, query.limit.unwrap_or(25), &query.q)?;
        Ok(json!(openapi::Tags { items, more }))
    })
    .await
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum TagRequest {
    Create {
        name: String,
        branch: String,
        expected_head: String,
        message: Option<String>,
    },
    Delete {
        name: String,
        expected_object: String,
    },
}

/// Create a tag at a reviewed branch tip or delete the exact tag object. Requires a human writer.
#[utoipa::path(post, path = "/api/v1/repositories/{owner}/{repo}/tags", tag = "Code", request_body = TagRequest,
    responses((status = 201, description = "Tag created", body = openapi::TagReceipt), (status = 200, description = "Tag deleted", body = openapi::TagReceipt),
        (status = 409, description = "tag_changed"), (status = 503, description = "tag_authorization_unavailable"), (status = 507, description = "git_storage_full")))]
async fn repository_tag_edit(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<TagRequest>,
) -> Response {
    let Some(actor) = auth.as_ref().filter(|u| u.user.kind == "human") else {
        return store_error(StoreError::Forbidden);
    };
    let writer = match WebWriter::authorize(store, &auth, &headers, &owner, &repo).await {
        Ok(writer) => writer,
        Err(response) => return response,
    };
    let author = actor.user.username.clone();
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return api_error::response(status, "repository not found"),
    };
    tokio::task::spawn_blocking(move || {
        use jewel_git::TagEdit;
        if let Err(error) = data_disk::publish(&path) {
            return git_edit_error(error);
        }
        let email = format!("{author}@users.noreply.jewel");
        let (name, edit, source) = match &request {
            TagRequest::Create {
                name,
                branch,
                expected_head,
                message,
            } => (
                name,
                TagEdit::Create {
                    branch,
                    expected_head,
                    annotation: message
                        .as_deref()
                        .map(|m| (m, author.as_str(), email.as_str())),
                },
                Some((branch.as_str(), expected_head.as_str())),
            ),
            TagRequest::Delete {
                name,
                expected_object,
            } => (name, TagEdit::Delete { expected_object }, None),
        };
        let result = jewel_git::edit_tag(&path, name, edit, |path, object| {
            data_disk::publish(path)?;
            let pin = writer.pin.as_ref().ok_or(GitError::AccessRevoked)?;
            match tokio::runtime::Handle::current().block_on(timeout(
                Duration::from_secs(2),
                pin.prepare_web_tag(&writer.store, name, object, source),
            )) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(StoreError::Forbidden)) => Err(GitError::AccessRevoked),
                _ => Err(GitError::TagAuthorizationUnavailable),
            }
        });
        match result {
            Ok(oid) => (
                if source.is_some() {
                    StatusCode::CREATED
                } else {
                    StatusCode::OK
                },
                Json(openapi::TagReceipt {
                    name: name.clone(),
                    object_id: oid,
                }),
            )
                .into_response(),
            Err(GitError::CasRejected | GitError::NotFound) => {
                api_error::response(StatusCode::CONFLICT, "tag_changed")
            }
            Err(error) => git_edit_error(error),
        }
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// Body extraction may have taken arbitrarily long since middleware authorization.
// Keep only a scoped pin through the blocking Git work, never the bearer token.
struct WebWriter {
    store: Store,
    pin: Option<jewel_store::GitGrant>,
}

impl WebWriter {
    async fn authorize(
        store: Store,
        auth: &server_access::Session,
        headers: &HeaderMap,
        owner: &str,
        repo: &str,
    ) -> Result<Self, Response> {
        let pin = if let Some(actor) = auth {
            let token = bearer_token(headers).ok_or_else(|| store_error(StoreError::Forbidden))?;
            let grant = jewel_store::GitGrant::session(token, &actor.user, owner, repo);
            if !grant.check(&store, true).await.map_err(store_error)? {
                return Err(store_error(StoreError::Forbidden));
            }
            Some(grant)
        } else {
            // Only the static API token can reach these endpoints without a session.
            None
        };
        Ok(Self { store, pin })
    }

    // Called only inside spawn_blocking. Bound the wait while refs are locked.
    fn recheck(&self) -> Result<(), GitError> {
        if let Some(pin) = &self.pin {
            let allowed = tokio::runtime::Handle::current().block_on(timeout(
                Duration::from_secs(2),
                pin.check(&self.store, true),
            ));
            if !matches!(allowed, Ok(Ok(true))) {
                return Err(GitError::AccessRevoked);
            }
        }
        Ok(())
    }

    fn publish(&self, path: &FsPath, branch: &str) -> Result<(), GitError> {
        if git_ssh::default_ref(path)
            .ok()
            .is_none_or(|head| head == format!("refs/heads/{branch}"))
        {
            return Err(GitError::ProtectedBranch);
        }
        data_disk::publish(path)?;
        self.recheck()
    }
}

/// Create a branch from an existing direct branch.
#[utoipa::path(post, path = "/api/v1/repositories/{owner}/{repo}/branches", tag = "Code", request_body = RepositoryBranchRequest,
    responses((status = 201, body = jewel_git::BranchSummary), (status = 409, description = "Branch changed or occupied"), (status = 507, description = "git_storage_full")))]
async fn repository_branch(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<RepositoryBranchRequest>,
) -> Response {
    let writer = match WebWriter::authorize(store, &auth, &headers, &owner, &repo).await {
        Ok(writer) => writer,
        Err(response) => return response,
    };
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return api_error::response(status, "repository not found"),
    };
    let Ok(head) = git_ssh::default_ref(&path) else {
        return git_edit_error(GitError::ProtectedBranch);
    };
    if head == format!("refs/heads/{}", request.name) {
        return git_edit_error(GitError::ProtectedBranch);
    }
    if let Err(error) = data_disk::publish(&path) {
        return git_edit_error(error);
    }
    match tokio::task::spawn_blocking(move || {
        let source = request.from_branch.as_deref().unwrap_or(
            head.strip_prefix("refs/heads/")
                .ok_or(GitError::InvalidRef)?,
        );
        create_branch_cas(&path, &request.name, source, |repo| {
            if request.from_branch.is_none()
                && git_ssh::default_ref(repo).ok().as_ref() != Some(&head)
            {
                return Err(GitError::CasRejected);
            }
            writer.publish(repo, &request.name)
        })
    })
    .await
    {
        Ok(Ok(branch)) => (StatusCode::CREATED, Json(branch)).into_response(),
        Ok(Err(error)) => git_edit_error(error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Check availability of a new file path without reserving it.
#[utoipa::path(post, path = "/api/v1/repositories/{owner}/{repo}/new-file", tag = "Code", request_body = NewFileRequest,
    responses((status = 204), (status = 409, description = "Branch changed or path occupied", body = openapi::EditConflict)))]
async fn repository_new_file(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<NewFileRequest>,
) -> Response {
    let writer = match WebWriter::authorize(store, &auth, &headers, &owner, &repo).await {
        Ok(writer) => writer,
        Err(response) => return response,
    };
    let Ok(repo) = browse_repository_path(&owner, &repo) else {
        return git_edit_error(GitError::NotFound);
    };
    match tokio::task::spawn_blocking(move || {
        if request.initialize {
            if !request.expected_head.is_empty() {
                return Err(GitError::InvalidRef);
            }
            jewel_git::validate_new_path(&request.path)?;
            jewel_git::check_initial_branch(&repo, &request.branch)?;
            writer.recheck()?;
            return Ok(None);
        }
        let head = branch_head(&repo, &request.branch)?;
        if head != request.expected_head {
            writer.recheck()?;
            return Ok(Some(head));
        }
        jewel_git::check_new_file(&repo, &head, &request.path)?;
        writer.recheck()?;
        Ok(None)
    })
    .await
    {
        Ok(Ok(None)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(Some(head))) => api_error::with(
            StatusCode::CONFLICT,
            "branch changed while editing",
            openapi::EditConflict {
                current_head: Some(head),
                items: None,
            },
        ),
        Ok(Err(error)) => git_edit_error(error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Commit text edits atomically. The first commit requires initialize, an empty expected_head and create_only changes.
#[utoipa::path(post, path = "/api/v1/repositories/{owner}/{repo}/commit", tag = "Code", request_body = RepositoryCommitRequest,
    responses((status = 201, body = jewel_git::CommitResult), (status = 409, description = "Branch or path changed; compare current_head and snapshots if supplied", body = openapi::EditConflict),
        (status = 507, description = "git_storage_full")))]
async fn repository_commit(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<RepositoryCommitRequest>,
) -> Response {
    let writer = match WebWriter::authorize(store, &auth, &headers, &owner, &repo).await {
        Ok(writer) => writer,
        Err(response) => return response,
    };
    // Older clients send author fields. Only the authenticated principal can
    // supply Git identity. The static API token has no personal account.
    let (author, email) = match auth.as_deref() {
        Some(actor) if actor.user.kind == "human" => {
            let name = actor.user.username.clone();
            let address = format!("{name}@users.noreply.jewel");
            (name, address)
        }
        Some(_) => return store_error(StoreError::Forbidden),
        None => ("Jewel [API]".to_owned(), "api@automation.jewel".to_owned()),
    };
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return api_error::response(status, "repository not found"),
    };
    tokio::task::spawn_blocking(move || commit_response(&path, request, &author, &email, &writer))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn commit_response(
    path: &FsPath,
    request: RepositoryCommitRequest,
    author: &str,
    email: &str,
    writer: &WebWriter,
) -> Response {
    if request.initialize {
        if !request.expected_head.is_empty()
            || request.create_from.is_some()
            || request.changes.iter().any(|change| !change.create_only)
        {
            return git_edit_error(GitError::InvalidRef);
        }
    } else if git_ssh::default_ref(path)
        .ok()
        .is_none_or(|head| head == format!("refs/heads/{}", request.branch))
    {
        return git_edit_error(GitError::ProtectedBranch);
    }
    if request.changes.len() > 100 {
        return api_error::response(StatusCode::BAD_REQUEST, "too many file changes");
    }
    let create_only: Vec<_> = request
        .changes
        .iter()
        .filter(|c| c.create_only)
        .map(|c| c.path.clone())
        .collect();
    let target = EditTarget {
        branch: &request.branch,
        create_from: request.create_from.as_deref(),
        create_only: &create_only,
        before_publish: &|repo| writer.publish(repo, &request.branch),
    };
    let base = target.create_from.unwrap_or(target.branch);
    let changes: Vec<FileChange> = request
        .changes
        .into_iter()
        .map(|change| FileChange {
            path: change.path,
            content: change.content,
            previous_path: change.previous_path,
        })
        .collect();
    if let Err(error) = data_disk::changes(path, &changes) {
        return git_edit_error(error);
    }
    if request.initialize {
        // Hold the receive-pack reservation until the Git transaction exits,
        // even if the HTTP client disconnects during the blocking work.
        let Ok(_seed) = git_ssh::Seed::reserve(path) else {
            return git_edit_error(GitError::CasRejected);
        };
        return match jewel_git::commit_initial_cas(
            path,
            &request.branch,
            &request.message,
            author,
            email,
            &changes,
            |repo| {
                data_disk::publish(repo)?;
                writer.recheck()
            },
        ) {
            Ok(result) => (StatusCode::CREATED, Json(result)).into_response(),
            Err(error) => git_edit_error(error),
        };
    }
    match commit_edit_cas(
        path,
        target,
        &request.expected_head,
        &request.message,
        author,
        email,
        &changes,
    ) {
        Ok(result) => (StatusCode::CREATED, Json(result)).into_response(),
        Err(GitError::CasRejected) => {
            let current_head = match branch_head(path, base) {
                Ok(head) if head == request.expected_head => {
                    return git_edit_error(GitError::CasRejected)
                }
                Ok(head) => head,
                Err(error) => return git_edit_error(error),
            };
            let mut remaining = 4 * 1024 * 1024;
            let mut snapshot = |file: &str| {
                let (mode, content) = read_edit_snapshot(path, &current_head, file, remaining)
                    .ok()
                    .unzip();
                remaining -= content.as_ref().map_or(0, String::len);
                openapi::EditSnapshot {
                    path: file.into(),
                    content,
                    mode,
                }
            };
            let mut items = Vec::with_capacity(changes.len());
            for change in &changes {
                // A free destination is not evidence that the original file
                // survived. Pin both checks to the same tree and byte budget.
                let previous = change.previous_path.as_deref().map(&mut snapshot);
                let missing = (previous.is_some() || create_only.contains(&change.path))
                    && jewel_git::check_new_file(path, &current_head, &change.path).is_ok();
                let destination = if missing {
                    openapi::EditSnapshot {
                        path: change.path.clone(),
                        content: None,
                        mode: None,
                    }
                } else {
                    snapshot(&change.path)
                };
                items.push(openapi::EditConflictItem {
                    destination,
                    missing: missing.then_some(true),
                    previous,
                });
            }
            // A stale base skips the publication callback. Check again before
            // returning file contents from the newer, possibly private tree.
            if let Err(error) = writer.recheck() {
                return git_edit_error(error);
            }
            api_error::with(
                StatusCode::CONFLICT,
                "branch changed while editing",
                openapi::EditConflict {
                    current_head: Some(current_head),
                    items: Some(items),
                },
            )
        }
        Err(error) => git_edit_error(error),
    }
}

fn git_edit_error(error: GitError) -> Response {
    let status = match error {
        GitError::TagAuthorizationUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        GitError::StorageFull => StatusCode::INSUFFICIENT_STORAGE,
        GitError::ProtectedBranch | GitError::AgentBranch | GitError::AccessRevoked => {
            StatusCode::FORBIDDEN
        }
        GitError::CasRejected | GitError::PathOccupied => StatusCode::CONFLICT,
        GitError::NotFound => StatusCode::NOT_FOUND,
        GitError::InvalidPath | GitError::InvalidRef => StatusCode::BAD_REQUEST,
        GitError::ChangedPathLimit | GitError::WorkflowFileLimit => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    api_error::response(status, &api_error::git(&error))
}

/// List accessible repositories with the caller's code and project permissions.
#[utoipa::path(get, path = "/api/v1/repositories", tag = "Repositories", responses((status = 200, body = openapi::Items<jewel_store::VisibleRepository>)))]
async fn list_repositories(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let items = view.repositories().await.map_err(store_error)?;
    drop(view);
    Ok(private_json(openapi::Items { items }))
}

/// Create a bare repository in an authorized namespace.
#[utoipa::path(post, path = "/api/v1/repositories", tag = "Repositories", request_body = CreateRepositoryRequest,
    responses((status = 201, body = RepositoryResponse), (status = 400, description = "Invalid or occupied repository"), (status = 500, description = "Repository publication failed; check repository list before retrying"), (status = 507, description = "git_storage_full")))]
async fn create_repository(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreateRepositoryRequest>,
) -> impl IntoResponse {
    if !server_access::owns_namespace(&store, &auth, &request.owner).await {
        return store_error(StoreError::Forbidden);
    }
    if !default_branch::valid(&request.default_branch) {
        return store_error(StoreError::InvalidValue("default branch".into()));
    }
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    match repository_creation::create(&store, session, request).await {
        Ok(repository) => {
            (StatusCode::CREATED, Json(RepositoryResponse { repository })).into_response()
        }
        Err(response) => response,
    }
}

/// List full issues, or summaries with title counts if summary=true or a filter is present.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/issues", tag = "Issues", params(jewel_store::IssueQuery),
    responses((status = 200, body = openapi::IssueList), (status = 400, description = "Invalid issue query")))]
async fn list_issues(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    Query(query): Query<jewel_store::IssueQuery>,
) -> impl IntoResponse {
    if query.summary == Some(true)
        || query.state.is_some()
        || query.q.is_some()
        || query.offset.is_some()
    {
        return match store.issue_page(&owner, &repo, query).await {
            Ok(page) => Json(openapi::IssueList::Page(page)).into_response(),
            Err(error) => store_error(error),
        };
    }
    match store.issues_for_repository(&owner, &repo).await {
        Ok(items) => Json(openapi::IssueList::Full(openapi::FullIssues { items })).into_response(),
        Err(error) => store_error(error),
    }
}

/// Open a local issue as the current user.
#[utoipa::path(post, path = "/api/v1/repositories/{owner}/{repo}/issues", tag = "Issues", request_body = CreateIssueRequest,
    responses((status = 201, body = jewel_store::IssueRecord)))]
async fn create_issue(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreateIssueRequest>,
) -> Result<impl IntoResponse, Response> {
    let id = uuid::Uuid::now_v7().to_string();
    store
        .create_issue(
            &id,
            &CreateIssueInput {
                owner: &owner,
                repository: &repo,
                title: &request.title,
                body: &request.body,
                session: server_access::member_session(&auth, &headers)?,
            },
        )
        .await
        .map(|issue| (StatusCode::CREATED, Json(issue)))
        .map_err(store_error)
}

/// Read an issue, its revision and linked work.
#[utoipa::path(get, path = "/api/v1/issues/{id}", tag = "Issues", responses((status = 200, body = jewel_store::IssueRecord), (status = 404, description = "Issue not found")))]
async fn get_issue(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.issue(&id).await {
        Ok(issue) => (StatusCode::OK, Json(issue)).into_response(),
        Err(error) => store_error(error),
    }
}

/// Replace a local issue's title, description and state at the reviewed revision.
#[utoipa::path(patch, path = "/api/v1/issues/{id}", tag = "Issues", request_body = UpdateIssueRequest,
    responses((status = 200, body = jewel_store::IssueRecord), (status = 409, description = "issue_changed")))]
async fn update_issue(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<UpdateIssueRequest>,
) -> Result<Json<jewel_store::IssueRecord>, Response> {
    store
        .update_issue(
            &id,
            &UpdateIssueInput {
                session: server_access::member_session(&auth, &headers)?,
                expected_revision: request.expected_revision,
                title: &request.title,
                body: &request.body,
                state: &request.state,
            },
        )
        .await
        .map(Json)
        .map_err(issue_error)
}

fn issue_error(error: StoreError) -> Response {
    match error {
        StoreError::Conflict => api_error::response(StatusCode::CONFLICT, "issue_changed"),
        other => store_error(other),
    }
}

/// Add or remove one same-repository link. Each issue can have up to 64 links.
#[utoipa::path(post, path = "/api/v1/issues/{id}/links", tag = "Issues", request_body = jewel_store::IssueLink,
    responses((status = 200, body = jewel_store::IssueRecord), (status = 409, description = "issue_changed")))]
async fn change_issue_link(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::IssueLink>,
) -> Result<Json<jewel_store::IssueRecord>, Response> {
    store
        .change_issue_link(server_access::member_session(&auth, &headers)?, &id, change)
        .await
        .map(Json)
        .map_err(issue_error)
}

/// Read local and imported comments, oldest first.
#[utoipa::path(get, path = "/api/v1/issues/{id}/comments", tag = "Issues", responses((status = 200, body = openapi::Items<jewel_store::IssueCommentRecord>)))]
async fn list_issue_comments(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store.issue_comments(&id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

/// Append a local comment without changing the issue revision.
#[utoipa::path(post, path = "/api/v1/issues/{id}/comments", tag = "Issues", request_body = CreateIssueCommentRequest,
    responses((status = 201, body = jewel_store::IssueCommentRecord)))]
async fn create_issue_comment(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreateIssueCommentRequest>,
) -> Result<impl IntoResponse, Response> {
    let comment_id = uuid::Uuid::now_v7().to_string();
    store
        .create_issue_comment(
            &comment_id,
            &CreateIssueCommentInput {
                issue_id: &id,
                session: server_access::member_session(&auth, &headers)?,
                body: &request.body,
            },
        )
        .await
        .map(|comment| (StatusCode::CREATED, Json(comment)))
        .map_err(store_error)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateServerRequest {
    /// Omit for legacy file-key registration. A null or invalid login must never select that fallback.
    #[serde(default, deserialize_with = "provided_login")]
    #[schema(value_type = enrollment::Login, required = false, write_only)]
    login: Option<enrollment::Login>,
    name: String,
    host: String,
    #[serde(default = "default_ssh_port")]
    #[schema(default = 22, minimum = 1, maximum = 65535)]
    port: u16,
    user: String,
    #[serde(default = "default_server_role")]
    #[schema(default = "worker", pattern = "^(worker|deploy|trusted)$")]
    role: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    host_key_confirmed: bool,
    #[serde(default)]
    host_key_fingerprint: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default = "default_server_capacity")]
    #[schema(default = 1, minimum = 1, maximum = 1024)]
    capacity: i64,
}

fn provided_login<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<enrollment::Login>, D::Error> {
    enrollment::Login::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct DockerActionRequest {
    #[schema(
        pattern = "^(info|df|listeners|ps|inspect|logs|stats|start|stop|restart|kill|rm|images[.](ls|prune)|volumes[.]ls|networks[.]ls)$"
    )]
    method: String,
    resource: Option<String>,
    confirmation: Option<String>,
    keep: Option<u16>,
    tail: Option<u16>,
    since: Option<u64>,
}

fn normalize_docker_method(method: &str) -> Option<&'static str> {
    Some(match method {
        "info" => "docker.info",
        "df" => "docker.df",
        "listeners" => "node.listeners",
        "ps" => "docker.ps",
        "inspect" => "docker.inspect",
        "logs" => "docker.logs",
        "stats" => "docker.stats",
        "start" => "docker.start",
        "stop" => "docker.stop",
        "restart" => "docker.restart",
        "kill" => "docker.kill",
        "rm" => "docker.rm",
        "images.ls" => "docker.images.ls",
        "images.prune" => "docker.images.prune",
        "volumes.ls" => "docker.volumes.ls",
        "networks.ls" => "docker.networks.ls",
        _ => return None,
    })
}

fn default_ssh_port() -> u16 {
    22
}

fn default_server_role() -> String {
    "worker".into()
}

fn default_server_capacity() -> i64 {
    1
}

/// List visible servers. Only managers and superadmins see live upload progress.
#[utoipa::path(get, path = "/api/v1/servers", tag = "Servers",
    responses((status = 200, body = openapi::Items<probes::ServerView>)))]
async fn list_servers(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let items = view.servers().await.map_err(store_error)?;
    let items = probes::server_rows(items, view.admin());
    drop(view);
    Ok(private_json(openapi::Items { items }))
}

impl CreateServerRequest {
    fn input<'a>(&'a self, labels: &'a str) -> CreateServerInput<'a> {
        CreateServerInput {
            name: &self.name,
            host: &self.host,
            port: self.port,
            user: &self.user,
            role: &self.role,
            region: &self.region,
            host_key_confirmed: self.host_key_confirmed,
            host_key_fingerprint: &self.host_key_fingerprint,
            labels,
            capacity: self.capacity,
        }
    }
}

/// Register a server as a human superadmin. Verify registration before retrying an uncertain SSH write.
#[utoipa::path(post, path = "/api/v1/servers", tag = "Servers", request_body = CreateServerRequest,
    responses((status = 201, body = jewel_store::ServerRecord), (status = 400, description = "Invalid server or login"),
        (status = 404, description = "Saved key unavailable"), (status = 409, description = "Name, host identity or trust conflict"),
        (status = 413, description = "Body exceeds 128 KiB"), (status = 422, description = "Invalid request fields"),
        (status = 429, description = "Enrollment or key parser busy"), (status = 502, description = "SSH failure or uncertain registration"),
        (status = 503, description = "Master key unavailable")))]
async fn create_server(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<CreateServerRequest>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    let session = match server_access::admin(&auth, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    let Json(mut request) = match body {
        Ok(request) => request,
        Err(e) => return enrollment::invalid_body(e),
    };
    let id = uuid::Uuid::now_v7().to_string();
    if let Some(login) = request.login.take() {
        return enrollment::create(store, id, request, login, session).await;
    }
    let labels = serde_json::to_string(&request.labels).unwrap_or_else(|_| "[]".into());
    let result = store
        .enroll_server(session, &id, &request.input(&labels), None, None)
        .await;
    match result {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct DockerActionReceipt {
    /// Method-specific inventory, usage, logs, cleanup preview or action receipt.
    #[schema(value_type = Object)]
    docker: serde_json::Value,
}

/// Requires operator access to a ready deployment host. Check the inventory before a mutation.
#[utoipa::path(post, path = "/api/v1/servers/{id}/docker", tag = "Servers", request_body = DockerActionRequest,
    responses((status = 200, body = DockerActionReceipt), (status = 400, description = "Unsupported method or host locked"),
        (status = 404, description = "Unknown server"), (status = 409, description = "Host not ready, missing confirmation or stale inventory"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid action fields"),
        (status = 502, description = "Connection or engine action failed; refresh inventory")))]
async fn server_docker(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<DockerActionRequest>,
) -> impl IntoResponse {
    let Some(token) = bearer_token(&headers) else {
        return store_error(StoreError::Forbidden);
    };
    let actor = match store
        .check_server_access(token, &id, ServerAccess::Operate)
        .await
    {
        Ok(actor) => actor,
        Err(e) => return store_error(e),
    };
    let method = match normalize_docker_method(&request.method) {
        Some(method) => method,
        None => return api_error::response(StatusCode::BAD_REQUEST, "unsupported docker method"),
    };
    if method == "docker.stats"
        && !request
            .resource
            .as_deref()
            .is_some_and(container_history::valid_id)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(_access) = server_revocation::access(&id) else {
        return store_error(StoreError::Conflict);
    };
    let server = match store.server(&id).await {
        Ok(server) => server,
        Err(error) => return store_error(error),
    };
    if server.role != "deploy"
        || server.status != "ready"
        || server.host_key_confirmed == 0
        || server.host_key_fingerprint.trim().is_empty()
    {
        return api_error::response(StatusCode::CONFLICT, "请先确认部署机指纹并探测至就绪状态");
    }
    let options = match enrollment::options(&store, &server).await {
        Ok(options) => options,
        Err(error) => return store_error(error),
    };
    let mut session = match NodeSession::connect(options).await {
        Ok(session) => session,
        Err(_) => {
            let _ = store.update_server_status(&id, "offline").await;
            return api_error::with(
                StatusCode::BAD_GATEWAY,
                "probe_connection",
                json!({"status":"offline"}),
            );
        }
    };
    // Older nodes used caller-provided ownership. Never issue a Docker RPC to one.
    let capable = session
        .request_object(
            RpcRequest {
                id: 1,
                method: "node.info".into(),
                params: json!({}),
            },
            Duration::from_secs(30),
        )
        .await
        .is_ok_and(|v| {
            if method == "node.listeners" {
                return v["port_audit"] == 1;
            }
            v["docker_rpc"] == 2
                && v["docker"] == true
                && (method != "docker.df" || v["docker_df"] == 1)
                && (!matches!(method, "docker.images.ls" | "docker.images.prune")
                    || v["image_retention"] == 1)
        });
    if !capable {
        let _ = session.close().await;
        return api_error::response(
            StatusCode::CONFLICT,
            "请升级部署机 jewel-node 并检查本地 Docker Engine 套接字权限",
        );
    }
    let pins = if matches!(method, "docker.images.ls" | "docker.images.prune") {
        match store
            .protected_revisions(&id, request.keep.unwrap_or(5))
            .await
        {
            Ok(p) => p,
            Err(e) => return store_error(e),
        }
    } else {
        vec![]
    };
    let target = request
        .resource
        .as_deref()
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()));
    let action = uuid::Uuid::now_v7().to_string();
    let audit = json!({"event":"docker.request","id":action,"actor":actor,"server":id,"method":method,"resource":target,"confirmed":request.confirmation.is_some(),"keep":request.keep});
    if let Err(e) = store
        .admit_server_action(token, &server, ServerAccess::Operate, &audit.to_string())
        .await
    {
        let _ = session.close().await;
        return store_error(e);
    }
    let params = DockerRpcParams {
        resource: request.resource,
        confirmation: request.confirmation,
        tail: request.tail,
        since: request.since,
        keep: request.keep,
        pins,
    };
    let reply = session
        .request(RpcRequest {
            id: 2,
            method: method.into(),
            params: if method == "node.listeners" {
                json!({})
            } else {
                json!(params)
            },
        })
        .await;
    let _ = session.close().await;
    let sample = if method == "docker.stats" {
        reply
            .as_ref()
            .ok()
            .and_then(|r| r.result.as_ref())
            .and_then(container_history::decode)
    } else {
        None
    };
    let ok = reply
        .as_ref()
        .is_ok_and(|r| r.error.is_none() && r.result.is_some())
        && (method != "docker.stats" || sample.is_some());
    if let Err(e) = store
        .append_audit(&json!({"event":"docker.result","id":action,"success":ok}).to_string())
        .await
    {
        return store_error(e);
    }
    if let Err(e) = store
        .check_server_access(token, &id, ServerAccess::Operate)
        .await
    {
        return store_error(e);
    }
    let mut result = match reply {
        Ok(r) if ok => r.result.unwrap_or_default(),
        Ok(r) => {
            let (code, msg) = match r.error.as_ref().map(|e| e.message.as_str()) {
                Some("destructive operation requires an explicitly managed resource") => {
                    (StatusCode::FORBIDDEN, "非受管资源不可操作")
                }
                Some("destructive operation requires administrator confirmation") => {
                    (StatusCode::CONFLICT, "请输入完整容器名确认")
                }
                Some("image inventory changed; preview again") => {
                    (StatusCode::CONFLICT, "镜像清单已变化，请重新预览")
                }
                _ => (
                    StatusCode::BAD_GATEWAY,
                    "部署机拒绝操作或 Docker Engine 请求失败，请刷新清单",
                ),
            };
            return api_error::response(code, msg);
        }
        Err(_) => {
            return api_error::response(
                StatusCode::BAD_GATEWAY,
                "部署机连接中断，请刷新确认实际状态",
            )
        }
    };
    if let Some(stats) = sample {
        let Some(container) = params.resource.as_deref() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if let Err(error) = store
            .record_container_stats(token, &server, container, &stats)
            .await
        {
            return store_error(error);
        }
        return private_json(DockerActionReceipt { docker: result });
    }
    if method == "node.listeners" {
        let Ok(inventory) = serde_json::from_value::<jewel_node::ListenerInventory>(result) else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        return (
            [(header::CACHE_CONTROL, "no-store")],
            Json(DockerActionReceipt {
                docker: json!(inventory),
            }),
        )
            .into_response();
    }
    if method == "docker.logs" {
        let profiles = match store.model_profiles().await {
            Ok(rows) => rows,
            Err(e) => return store_error(e),
        };
        let mut secrets: Vec<_> = ["JEWEL_API_TOKEN", "JEWEL_MASTER_KEY"]
            .into_iter()
            .filter_map(|k| std::env::var(k).ok())
            .collect();
        for profile in profiles {
            match model_key(&store, &profile.id).await {
                Ok(key) => secrets.push(key),
                Err(e) => return store_error(e),
            }
        }
        let Some(logs) = result["logs"].as_str() else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        result = json!({"logs":mask_container_logs(logs,&secrets)});
        if let Err(e) = store
            .check_server_access(token, &id, ServerAccess::Operate)
            .await
        {
            return store_error(e);
        }
    }
    Json(DockerActionReceipt { docker: result }).into_response()
}

fn mask_container_logs(logs: &str, secrets: &[String]) -> String {
    let secrets: Vec<_> = secrets.iter().map(String::as_str).collect();
    let text = redact_segment(&mut String::new(), logs, &secrets, true);
    text.lines()
        .map(|line| {
            let normalized = line
                .to_ascii_lowercase()
                .replace([' ', '\t', '\'', '"'], "");
            if jewel_agent_bridge::sensitive(line, &[])
                || [
                    "token:",
                    "password:",
                    "secret:",
                    "api_key:",
                    "api-key:",
                    "authorization:",
                    "token=",
                    "password=",
                    "secret=",
                    "api_key=",
                    "api-key=",
                ]
                .iter()
                .any(|key| normalized.contains(key))
            {
                "[REDACTED]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn container_logs_mask_overlapping_keys_and_structured_credentials() {
    let output = mask_container_logs(
        "service ready\nkey-prefix-long\n{\"password\" : \"hidden\"}\nAuthorization: Bearer hidden\nfinished",
        &["key-prefix".into(), "key-prefix-long".into()],
    );
    assert_eq!(
        output,
        "service ready\n[REDACTED]\n[REDACTED]\n[REDACTED]\nfinished"
    );
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct CreateModelRequest {
    name: String,
    base_url: String,
    model: String,
    /// openai_compatible (default), anthropic, or openai_responses (non-streaming Agent requests).
    #[serde(default = "default_model_protocol")]
    protocol: String,
    #[serde(default = "default_model_scope")]
    /// instance, organization:slug, repository:owner/name or personal:user-id.
    scope: String,
    #[serde(default = "default_harness")]
    harness: String,
    #[serde(default = "default_adaptation_status")]
    adaptation_status: String,
    #[serde(default)]
    api_key: String,
}

fn default_model_protocol() -> String {
    "openai_compatible".into()
}

fn default_model_scope() -> String {
    "instance".into()
}

fn default_harness() -> String {
    "jewel-native@1".into()
}

fn default_adaptation_status() -> String {
    "unadapted".into()
}

/// Replace the project's model bindings as a superadmin.
#[utoipa::path(put, path = "/api/v1/repositories/{owner}/{repo}/models", tag = "Tasks", request_body = jewel_store::RepositoryModels,
    responses((status = 200, body = jewel_store::ModelBindings), (status = 400, description = "Invalid roles or ineligible binding"),
        (status = 404), (status = 409, description = "Binding revision or selected profile changed"),
        (status = 413, description = "Body exceeds 32 KiB"), (status = 422)))]
async fn set_repository_models(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(input): Json<jewel_store::RepositoryModels>,
) -> Result<impl IntoResponse, Response> {
    let saved = store
        .bind_repository_models(
            &owner,
            &repo,
            &input,
            server_access::admin(&auth, &headers)?,
        )
        .await
        .map_err(|error| match error {
            StoreError::Conflict => {
                api_error::response(StatusCode::CONFLICT, "model_bindings_changed")
            }
            other => store_error(other),
        })?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(saved)))
}

/// Read the ordered model bindings for a task preview.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/models", tag = "Tasks", responses((status = 200, body = jewel_store::ModelBindings), (status = 404)))]
async fn repository_models(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let bindings = store
        .repository_models(
            &owner,
            &repo,
            server_access::optional_session(&auth, &headers)?,
        )
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(bindings),
    ))
}

#[derive(Serialize, utoipa::ToSchema)]
struct RunModelSnapshot {
    run_id: String,
    items: Vec<jewel_store::ModelSelection>,
}

/// Read the model snapshot retained for a run.
#[utoipa::path(get, path = "/api/v1/runs/{id}/models", tag = "Tasks", responses((status = 200, body = RunModelSnapshot), (status = 404)))]
async fn run_models(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let reader =
        jewel_store::ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
            .map_err(store_error)?;
    let items = store
        .read_run_models(&id, &reader)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(RunModelSnapshot { run_id: id, items }),
    ))
}

/// Human accounts eligible for a personal allocation. Administrator session only.
#[utoipa::path(get, path = "/api/v1/admin/model-recipients", tag = "Administration",
    responses((status = 200, body = openapi::Items<jewel_store::UserRecord>)))]
async fn model_recipients(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let items = store
        .model_recipients(server_access::admin(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::Items { items }),
    )
        .into_response())
}

/// First 100 eligible coding profiles, ordered by scope then name. No endpoint or credential metadata.
#[utoipa::path(get, path = "/api/v1/repositories/{owner}/{repo}/coding-options", tag = "Tasks",
    responses((status = 200, body = openapi::Items<jewel_store::CodingOption>), (status = 404, description = "Unknown repository")))]
async fn coding_options(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let items = store
        .coding_options(
            server_access::member_session(&auth, &headers)?,
            &owner,
            &repo,
        )
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::Items { items }),
    )
        .into_response())
}

/// List profiles visible to the caller. Member endpoints and key suffixes are redacted.
#[utoipa::path(get, path = "/api/v1/models", tag = "Gateway", responses((status = 200, body = openapi::Items<jewel_store::ModelProfileRecord>)))]
async fn list_models(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let items = store
        .visible_models(server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::Items { items }),
    ))
}

/// Register a model. Personal profiles require a human administrator session.
#[utoipa::path(post, path = "/api/v1/models", tag = "Gateway", request_body = CreateModelRequest,
    responses((status = 201, body = jewel_store::ModelProfileRecord), (status = 400, description = "Invalid model or scope"),
    (status = 409, description = "Model name taken")))]
async fn create_model(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreateModelRequest>,
) -> impl IntoResponse {
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if request.protocol == "openai_responses"
        && !model_wire::valid_responses_base(&request.base_url)
    {
        return store_error(StoreError::InvalidValue("model base URL".into()));
    }
    if request.adaptation_status != "unadapted"
        || !adaptation::available(&request.model, &request.harness)
    {
        return store_error(StoreError::InvalidValue(
            "请选择可用的 Harness 版本，新模型状态必须为未适配".into(),
        ));
    }
    let id = uuid::Uuid::now_v7().to_string();
    let last4 = request
        .api_key
        .chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    let api_key_ciphertext = match encrypt_model_key(&request.api_key) {
        Ok(value) => value,
        Err(error) => return store_error(error),
    };
    match store
        .register_model_profile(
            &id,
            &CreateModelProfileInput {
                name: &request.name,
                base_url: &request.base_url,
                model: &request.model,
                protocol: &request.protocol,
                scope: &request.scope,
                harness: &request.harness,
                adaptation_status: &request.adaptation_status,
                api_key_last4: &last4,
                api_key_ciphertext: &api_key_ciphertext,
            },
            session,
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(StoreError::Conflict) => {
            api_error::response(StatusCode::CONFLICT, "record already exists")
        }
        Err(error) => store_error(error),
    }
}

fn configured_master_key() -> Result<MasterKey, StoreError> {
    let value = std::env::var("JEWEL_MASTER_KEY").map_err(|_| StoreError::InvalidMasterKey)?;
    MasterKey::from_base64(&value)
}

fn encrypt_model_key(value: &str) -> Result<String, StoreError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    configured_master_key()
        .and_then(|key| key.seal(value.as_bytes(), b"model-profile-api-key"))
        .map(|ciphertext| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(ciphertext))
}

async fn model_key(store: &Store, id: &str) -> Result<String, StoreError> {
    let ciphertext = store.model_api_key_ciphertext(id).await?;
    if ciphertext.is_empty() {
        return Ok(String::new());
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(ciphertext)
        .map_err(|_| StoreError::Encryption)?;
    let key = configured_master_key()?.open(&bytes, b"model-profile-api-key")?;
    String::from_utf8(key).map_err(|_| StoreError::Encryption)
}

#[derive(Deserialize, utoipa::ToSchema)]
struct ModelChatRequest {
    #[schema(min_length = 1)]
    run_id: String,
    /// Legacy body credential for otherwise authenticated clients. Prefer the gateway header.
    #[serde(default)]
    #[schema(write_only)]
    gateway_token: String,
    #[serde(default)]
    #[schema(value_type = Vec<Object>, required = true, min_items = 1, max_items = 128)]
    messages: Vec<serde_json::Value>,
    #[serde(default)]
    #[schema(value_type = Vec<Object>, max_items = 128)]
    tools: Vec<serde_json::Value>,
    #[serde(default)]
    #[schema(minimum = 1, maximum = 8192, default = 256)]
    max_tokens: Option<u32>,
    #[serde(default)]
    stream: bool,
    // Legacy providers ignore extensions. Responses only accepts the native
    // client's redundant model hint; provider state controls must be rejected.
    #[schema(ignore)]
    #[serde(flatten)]
    extensions: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

impl ModelChatRequest {
    fn output_limit(&self) -> u32 {
        self.max_tokens.unwrap_or(256)
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct IssueModelTokenRequest {
    run_id: String,
    /// Optional stricter US cent cap at issuance prices, within the model's Run limit.
    #[schema(minimum = 0, maximum = 10000000)]
    max_cents: Option<i64>,
    #[serde(default = "default_gateway_ttl")]
    ttl_seconds: i64,
    #[serde(default = "default_gateway_input_budget")]
    input_budget: i64,
    #[serde(default = "default_gateway_output_budget")]
    output_budget: i64,
    #[serde(default = "default_gateway_rpm")]
    requests_per_minute: i64,
}

fn default_gateway_ttl() -> i64 {
    900
}
fn default_gateway_input_budget() -> i64 {
    100_000
}
fn default_gateway_output_budget() -> i64 {
    16_000
}
fn default_gateway_rpm() -> i64 {
    60
}

/// Issue a short-lived model credential. The plaintext is returned only once.
#[utoipa::path(post, path = "/api/v1/models/{id}/tokens", tag = "Gateway", request_body = IssueModelTokenRequest,
    responses((status = 201, body = jewel_store::ModelTokenReceipt), (status = 400, description = "Invalid limits or missing price"),
        (status = 404, description = "Unknown model or Run"), (status = 409, description = "Run or model not eligible"),
        (status = 413, description = "Body exceeds 4096 bytes"), (status = 422, description = "Invalid request fields")))]
async fn issue_model_token(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<IssueModelTokenRequest>,
) -> Result<Response, Response> {
    let receipt = store
        .issue_model_token(
            server_access::optional_session(&auth, &headers)?,
            &jewel_store::IssueGatewayTokenInput {
                max_cents: request.max_cents,
                model_id: &id,
                run_id: &request.run_id,
                ttl_seconds: request.ttl_seconds,
                input_budget: request.input_budget,
                output_budget: request.output_budget,
                requests_per_minute: request.requests_per_minute,
            },
        )
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, private_json(receipt)).into_response())
}

/// Revoke one credential. Prior usage stays charged to the Run.
#[utoipa::path(post, path = "/api/v1/models/{id}/tokens/{token_id}/revoke", tag = "Gateway",
    responses((status = 204), (status = 404, description = "Unknown token for this model")))]
async fn revoke_model_token(
    State(store): State<Store>,
    auth: server_access::Session,
    Path((model_id, token_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, Response> {
    store
        .revoke_model_token(
            server_access::optional_session(&auth, &headers)?,
            &model_id,
            &token_id,
        )
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Read usage and Harness counters in a single snapshot. Personal models require a human superadmin.
#[utoipa::path(get, path = "/api/v1/models/{id}/usage", tag = "Models",
    responses((status = 200, body = jewel_store::ModelUsage), (status = 404, description = "Unknown model")))]
async fn model_usage(
    State(store): State<Store>,
    auth: server_access::Session,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    store
        .model_usage(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map(private_json)
        .map_err(store_error)
}

/// Send a request using the Run's pinned model. The gateway header suffices without a Bearer.
/// A legacy body token requires separate administrator or automation authentication.
/// Set stream=true for provider SSE frames on Chat Completions and Anthropic profiles.
/// OpenAI Responses supports non-streaming text and one function call; replies use Chat Completions shape.
#[utoipa::path(post, path = "/api/v1/models/{id}/chat", tag = "Gateway", security(("gateway" = [])),
    request_body = ModelChatRequest,
    responses((status = 200, content((Object = "application/json"), (String = "text/event-stream"))),
        (status = 400, description = "Invalid chat request or provider rejection"),
        (status = 401, description = "Missing, ambiguous, expired or revoked credential"),
        (status = 403, description = "Wrong model or Run, or insufficient permission"),
        (status = 413, description = "Body exceeds 2 MiB"), (status = 422, description = "Invalid fields"),
        (status = 429, description = "Request, token, spending or provider limit"),
        (status = 502, description = "Provider unavailable or invalid response"),
        (status = 504, description = "Gateway timeout"), (status = "default", description = "Provider rejection or internal error")))]
async fn model_chat(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<ModelChatRequest>,
) -> Response {
    let mut credentials = headers.get_all("x-jewel-gateway-token").iter();
    let token = match credentials.next() {
        Some(value) if credentials.next().is_none() => value.to_str().unwrap_or_default(),
        Some(_) => return StatusCode::UNAUTHORIZED.into_response(),
        None => &request.gateway_token,
    };
    if token.is_empty() || (!request.gateway_token.is_empty() && token != request.gateway_token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if request.run_id.trim().is_empty()
        || request.messages.is_empty()
        || request.messages.len() > 128
        || request.tools.len() > 128
        || !request
            .messages
            .iter()
            .chain(&request.tools)
            .all(serde_json::Value::is_object)
    {
        return store_error(StoreError::InvalidValue("model chat request".into()));
    }
    let max_tokens = request.output_limit();
    if max_tokens == 0 || max_tokens > 8192 {
        return store_error(StoreError::InvalidValue("model chat token limit".into()));
    }
    let profile = match store.gateway_profile(token, &request.run_id, &id).await {
        Ok(profile) => profile,
        Err(StoreError::NotFound) => return StatusCode::UNAUTHORIZED.into_response(),
        Err(error) => return store_error(error),
    };
    let protocol = match model_wire::protocol(&store, &profile).await {
        Ok(protocol) => protocol,
        Err(error) => return store_error(error),
    };
    let body = match model_wire::provider_body(&profile.model, &request, max_tokens, protocol) {
        Ok(body) => body,
        Err(reason) => return store_error(StoreError::InvalidValue(reason.into())),
    };
    let api_key = match model_key(&store, &id).await {
        Ok(value) => value,
        Err(error) => return store_error(error),
    };
    let (response, usage_id) = match model_wire::send(
        &store, &profile, protocol, &api_key, &body, token, &request,
    )
    .await
    {
        Ok(result) => result,
        Err(response) => return response,
    };
    if response.status() != StatusCode::OK {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    if request.stream {
        if !model_wire::is_event_stream(response.headers()) {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "private, no-store, no-transform")
            .header("x-accel-buffering", "no")
            .body(model_wire::relay_stream(response, store, usage_id))
            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
    } else {
        match model_wire::chat_json(response, protocol)
            .await
            .and_then(|value| model_wire::reply(protocol, value, &request))
        {
            Some(value) => {
                if let Some((input, output)) = model_wire::usage(&value) {
                    if let Err(error) = store.settle_gateway_usage(&usage_id, input, output).await {
                        return store_error(error);
                    }
                }
                private_json(value)
            }
            None => api_error::response(StatusCode::BAD_GATEWAY, "invalid model provider response"),
        }
    }
}

/// Read newest-first reports and the current Harness counters in one snapshot.
#[utoipa::path(get, path = "/api/v1/models/{id}/adaptation-reports", tag = "Models",
    responses((status = 200, body = jewel_store::AdaptationReports), (status = 404, description = "Unknown model")))]
async fn list_adaptation_reports(
    State(store): State<Store>,
    auth: server_access::Session,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    store
        .harness_adaptation_reports(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map(private_json)
        .map_err(store_error)
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
struct CreateTaskRequest {
    owner: String,
    repository: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_mode")]
    #[schema(pattern = "^(single|group)$", default = "single")]
    mode: String,
    #[serde(default = "default_merge_policy")]
    #[schema(
        pattern = "^(human_required|agent_plus_human|auto)$",
        default = "human_required"
    )]
    merge_policy: String,
    #[serde(default = "default_rework")]
    #[schema(maximum = 20, default = 2)]
    max_rework: u8,
}

fn default_mode() -> String {
    "single".into()
}
fn default_merge_policy() -> String {
    "human_required".into()
}
fn default_rework() -> u8 {
    2
}

/// List tasks visible to this account.
#[utoipa::path(get, path = "/api/v1/tasks", tag = "Tasks", responses((status = 200, body = openapi::Items<jewel_store::TaskRecord>)))]
async fn list_tasks(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let items = view.tasks().await.map_err(store_error)?;
    drop(view);
    Ok(private_json(openapi::Items { items }))
}

/// Read a task and its merge policy.
#[utoipa::path(get, path = "/api/v1/tasks/{id}", tag = "Tasks", responses((status = 200, body = jewel_store::TaskRecord)))]
async fn get_task(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let task = dashboard(&store, &auth, &headers)
        .await?
        .task(&id)
        .await
        .map_err(store_error)?;
    Ok(private_json(task))
}

impl CreateTaskRequest {
    fn input(&self) -> CreateTaskInput<'_> {
        CreateTaskInput {
            owner: &self.owner,
            repository: &self.repository,
            title: &self.title,
            description: &self.description,
            mode: &self.mode,
            merge_policy: &self.merge_policy,
            max_rework: self.max_rework,
        }
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateTaskRunRequest {
    /// Use the same ID and fields to retrieve an unconfirmed response.
    #[schema(pattern = "^[0-9a-fA-F]{32}$")]
    request_id: String,
    task: CreateTaskRequest,
    preview: jewel_store::TaskPreview,
}

/// Create a task and its first run together. An optional issue link requires a human session. Dispatch is separate.
#[utoipa::path(post, path = "/api/v1/task-runs", tag = "Tasks", request_body = CreateTaskRunRequest,
    responses((status = 201, body = jewel_store::RunRecord), (status = 400, description = "Invalid role or Harness"), (status = 409, description = "task_preview_changed")))]
async fn create_task_run(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreateTaskRunRequest>,
) -> Response {
    if !server_access::owns_namespace(&store, &auth, &request.task.owner).await
        || (request.task.merge_policy == "auto" && !auth.as_ref().is_some_and(|u| u.is_superadmin))
    {
        return store_error(StoreError::Forbidden);
    }
    match store
        .create_task_run(
            auth.as_ref().and_then(|_| bearer_token(&headers)),
            &request.request_id,
            &request.task.input(),
            &request.preview,
        )
        .await
    {
        Ok(run) => (StatusCode::CREATED, Json(run)).into_response(),
        Err(StoreError::Conflict) => {
            api_error::response(StatusCode::CONFLICT, "task_preview_changed")
        }
        Err(error) => store_error(error),
    }
}

/// Create a task without a run.
#[utoipa::path(post, path = "/api/v1/tasks", tag = "Tasks", request_body = CreateTaskRequest, responses((status = 201, body = jewel_store::TaskRecord)))]
async fn create_task(
    State(store): State<Store>,
    auth: server_access::Session,
    Json(request): Json<CreateTaskRequest>,
) -> impl IntoResponse {
    if !server_access::owns_namespace(&store, &auth, &request.owner).await {
        return store_error(StoreError::Forbidden);
    }
    let id = uuid::Uuid::now_v7().to_string();
    match store.create_task(&id, &request.input()).await {
        Ok(task) => (StatusCode::CREATED, Json(task)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreatePullRequestRequest {
    owner: String,
    repository: String,
    title: String,
    #[serde(default)]
    body: String,
    source_branch: String,
    /// Omit for the repository default branch. Explicit null is invalid.
    #[serde(default, deserialize_with = "provided_branch")]
    #[schema(value_type = String, required = false, min_length = 1)]
    target_branch: Option<String>,
}

/// List pull requests visible to this account.
#[utoipa::path(get, path = "/api/v1/pull-requests", tag = "Pull requests", responses((status = 200, body = openapi::Items<jewel_store::PullRequestRecord>)))]
async fn list_pull_requests(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let items = store
        .list_pulls(server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::Items { items }),
    ))
}

/// Open a pull request between branches of the same repository.
#[utoipa::path(post, path = "/api/v1/pull-requests", tag = "Pull requests", request_body = CreatePullRequestRequest,
    responses((status = 201, body = jewel_store::PullRequestRecord)))]
async fn create_pull_request(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreatePullRequestRequest>,
) -> impl IntoResponse {
    if !server_access::owns_namespace(&store, &auth, &request.owner).await {
        return store_error(StoreError::Forbidden);
    }
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    if jewel_git::validate_branch(&request.source_branch).is_err()
        || request
            .target_branch
            .as_deref()
            .is_some_and(|b| jewel_git::validate_branch(b).is_err())
    {
        return store_error(StoreError::InvalidValue("pull request fields".into()));
    }
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_pull_request(
            &id,
            session,
            &CreatePullRequestInput {
                owner: &request.owner,
                repository: &request.repository,
                title: &request.title,
                body: &request.body,
                source_branch: &request.source_branch,
                target_branch: request.target_branch.as_deref(),
            },
        )
        .await
    {
        Ok(item) => (
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(item),
        )
            .into_response(),
        Err(error) => store_error(error),
    }
}

/// Read a pull request. Agent publications may include additional publication metadata.
#[utoipa::path(get, path = "/api/v1/pull-requests/{id}", tag = "Pull requests", responses((status = 200, body = openapi::PullDetail)))]
async fn get_pull_request(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let (pull, publication) = store
        .pull_detail(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::PullDetail { pull, publication }),
    ))
}

fn pr_change_error(error: StoreError) -> Response {
    match error {
        StoreError::Conflict => api_error::response(StatusCode::CONFLICT, "pull_request_changed"),
        other => store_error(other),
    }
}

/// Edit, close or reopen a local pull request. Old approvals remain historical.
#[utoipa::path(patch, path = "/api/v1/pull-requests/{id}", tag = "Pull requests", request_body = jewel_store::PullRequestChange,
    responses((status = 200, body = jewel_store::PullRequestRecord), (status = 409, description = "pull_request_changed")))]
async fn update_pull_request(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(change): Json<jewel_store::PullRequestChange>,
) -> Result<impl IntoResponse, Response> {
    let updated = store
        .change_pull_request(server_access::member_session(&auth, &headers)?, &id, change)
        .await
        .map_err(pr_change_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(updated),
    ))
}

/// List review history including decisions on previous revisions.
#[utoipa::path(get, path = "/api/v1/pull-requests/{id}/reviews", tag = "Pull requests", responses((status = 200, body = openapi::Items<reviewer::ReviewDetail>)))]
async fn list_reviews(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let rows = store
        .read_reviews(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::Items {
            items: rows.into_iter().map(reviewer::ReviewDetail::from).collect(),
        }),
    ))
}

const PR_DIFF_LIMIT: usize = 2 * 1024 * 1024;

/// Read the patch with its exact source and target IDs. Merged requests retain the reviewed pair.
#[utoipa::path(get, path = "/api/v1/pull-requests/{id}/diff", tag = "Pull requests", responses((status = 200, body = openapi::PullDiff), (status = 404), (status = 409, description = "Pull request changed during Git inspection")))]
async fn pull_request_diff(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> impl IntoResponse {
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let pull_request = match store.read_pull(&id, session).await {
        Ok(item) => item,
        Err(error) => return store_error(error),
    };
    let repository_path = match browse_repository_path(
        &pull_request.repository_owner,
        &pull_request.repository_name,
    ) {
        Ok(path) => path,
        Err(status) => return status.into_response(),
    };
    let revisions = if pull_request.state == "merged" {
        match store.merged_revisions(&id).await {
            Ok(Some(pair)) => Some(pair),
            Ok(None) => {
                return api_error::response(StatusCode::NOT_FOUND, "reviewed_revisions_unavailable")
            }
            Err(error) => return store_error(error),
        }
    } else {
        None
    };
    let source_branch = pull_request.source_branch.clone();
    let target_branch = pull_request.target_branch.clone();
    match tokio::task::spawn_blocking(move || {
        let source = &source_branch;
        let target = &target_branch;
        if let Some((before, base, merged, method)) = revisions {
            let diff = jewel_git::diff_revisions(
                &repository_path,
                source,
                target,
                before,
                base,
                PR_DIFF_LIMIT,
            )?;
            Ok((diff, Some((merged, method)), repository_path))
        } else {
            diff_branches(&repository_path, source, target, PR_DIFF_LIMIT)
                .map(|diff| (diff, None, repository_path))
        }
    })
    .await
    {
        Ok(Ok((diff, merged, repo))) => {
            let path_approvals = if merged.is_none() {
                match path_approvals::preview(&store, &id, repo, &diff).await {
                    Ok(v) => Some(v),
                    Err(err) => return store_error(err),
                }
            } else {
                None
            };
            let (merge_oid, merge_method) = merged.unzip();
            match store.read_pull(&id, session).await {
                Ok(current) if current == pull_request => (),
                Ok(_) => return store_error(StoreError::PullRequestChanged),
                Err(error) => return store_error(error),
            }
            (
                [(header::CACHE_CONTROL, "private, no-store")],
                Json(openapi::PullDiff {
                    pr_id: id,
                    edit_revision: pull_request.edit_revision,
                    diff,
                    path_approvals,
                    merge_oid,
                    merge_method,
                }),
            )
                .into_response()
        }
        Ok(Err(error)) => git_edit_error(error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateReviewRequest {
    #[serde(default)]
    expected_revision: i64,
    source_oid: String,
    target_oid: String,
    #[schema(pattern = "^(approve|request_changes|comment)$")]
    decision: String,
    #[serde(default)]
    body: String,
    anchor: Option<jewel_store::ReviewAnchor>,
    /// Requires an inline comment. File, line and message come from the verified anchor and body.
    annotation: Option<jewel_store::ReviewAnnotation>,
}

/// Review both exact commits and the current revision as a human. Anchors require a nonempty comment.
#[utoipa::path(post, path = "/api/v1/pull-requests/{id}/reviews", tag = "Pull requests", request_body = CreateReviewRequest,
    responses((status = 201, body = reviewer::ReviewDetail), (status = 409, description = "Pull request or commit changed"), (status = 422, description = "Invalid anchor or annotation")))]
async fn create_review(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreateReviewRequest>,
) -> impl IntoResponse {
    let (Some(user), Ok(session)) = (
        auth.as_ref(),
        server_access::member_session(&auth, &headers),
    ) else {
        return api_error::response(
            StatusCode::UNAUTHORIZED,
            "sign in and change the initial password before reviewing",
        );
    };
    let (pr, repo, source, target) = match pull_request_heads(&store, &id, Some(session)).await {
        Ok(heads) => heads,
        Err(response) => return response,
    };
    if request.source_oid != source || request.target_oid != target {
        return git_edit_error(GitError::CasRejected);
    }
    if request
        .annotation
        .as_ref()
        .is_some_and(|note| request.anchor.is_none() || !note.valid())
    {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if let Some(anchor) = request.anchor.clone() {
        if request.decision != "comment" || request.body.trim().is_empty() {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        }
        let before = source.clone();
        let base = target.clone();
        match tokio::task::spawn_blocking(move || {
            let diff = jewel_git::diff_revisions(
                &repo,
                &pr.source_branch,
                &pr.target_branch,
                before,
                base,
                PR_DIFF_LIMIT,
            )?;
            Ok::<_, GitError>(diff.changed_line(&anchor.path, &anchor.side, anchor.line))
        })
        .await
        {
            Ok(Ok(true)) => (),
            Ok(Ok(false)) => {
                return api_error::response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_review_anchor",
                )
            }
            Ok(Err(err)) => return git_edit_error(err),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
    let review_id = uuid::Uuid::now_v7().to_string();
    match store
        .create_review_at(
            &review_id,
            &CreateReviewInput {
                pull_request_id: &id,
                reviewer_id: &user.user.id,
                source_oid: &source,
                target_oid: &target,
                decision: &request.decision,
                body: &request.body,
            },
            request
                .anchor
                .as_ref()
                .map(|anchor| jewel_store::InlineReview {
                    anchor,
                    annotation: request.annotation.as_ref(),
                }),
            request.expected_revision,
            session,
        )
        .await
    {
        Ok(item) => (
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(reviewer::ReviewDetail::from(item)),
        )
            .into_response(),
        Err(error) => pr_change_error(error),
    }
}

async fn pull_request_heads(
    store: &Store,
    id: &str,
    session: Option<&str>,
) -> Result<
    (
        jewel_store::PullRequestRecord,
        RepositoryPath,
        String,
        String,
    ),
    Response,
> {
    let pr = store.read_pull(id, session).await.map_err(store_error)?;
    inspect_pull_heads(pr).await
}

async fn inspect_pull_heads(
    pr: jewel_store::PullRequestRecord,
) -> Result<
    (
        jewel_store::PullRequestRecord,
        RepositoryPath,
        String,
        String,
    ),
    Response,
> {
    if pr.origin.imported_at.is_some() {
        return Err(StatusCode::CONFLICT.into_response());
    }
    tokio::task::spawn_blocking(move || {
        let path = browse_repository_path(&pr.repository_owner, &pr.repository_name)
            .map_err(IntoResponse::into_response)?;
        let source = branch_head(&path, &pr.source_branch).map_err(git_edit_error)?;
        let target = branch_head(&path, &pr.target_branch).map_err(git_edit_error)?;
        Ok((pr, path, source, target))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields)]
struct MergeRequest {
    expected_revision: i64,
    method: MergeMethod,
    source_oid: Option<String>,
    target_oid: Option<String>,
}

/// Merge a reviewed pull request. Squash and rebase require a human, both commit IDs and a local non-agent source.
#[utoipa::path(post, path = "/api/v1/pull-requests/{id}/merge", tag = "Pull requests", request_body = MergeRequest,
    responses((status = 200, body = jewel_store::PullRequestRecord), (status = 409, description = "Stale revision, conflict, imported pull request or missing approval.", body = openapi::MergeConflict),
        (status = 507, description = "git_storage_full")))]
async fn merge_pull_request(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    // Only a genuinely empty POST selects legacy defaults. Never silently
    // discard a requested method or pins due to a missing content type.
    let request = if body.is_empty() {
        MergeRequest::default()
    } else {
        match Json::<MergeRequest>::from_bytes(&body) {
            Ok(Json(input)) => input,
            Err(error) => return error.into_response(),
        }
    };
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    let (pr, path, source, target) = match pull_request_heads(&store, &id, session).await {
        Ok(heads) => heads,
        Err(response) => return response,
    };
    let pinned = match (&request.source_oid, &request.target_oid) {
        (Some(s), Some(t)) => s == &source && t == &target,
        (None, None) => request.method == MergeMethod::Merge,
        _ => false,
    };
    if pr.edit_revision != request.expected_revision || !pinned {
        return pr_change_error(StoreError::Conflict);
    }
    if request.method != MergeMethod::Merge
        && (session.is_none() || pr.source_branch.starts_with("agent/"))
    {
        return store_error(StoreError::Forbidden);
    }
    if pr.state != "open" {
        return pr_change_error(StoreError::Conflict);
    }
    match path_approvals::merge(&store, pr, path, source, target, session, request.method).await {
        Ok(item) => ([(header::CACHE_CONTROL, "private, no-store")], Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

/// Create another run for a task. Dispatch is separate.
#[utoipa::path(post, path = "/api/v1/tasks/{id}/runs", tag = "Tasks", request_body = RunOptions, responses((status = 201, body = jewel_store::RunRecord), (status = 409, description = "Coding profile unavailable"), (status = 400, description = "Invalid model combination")))]
async fn create_run(
    State(store): State<Store>,
    Path(task_id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    options: Option<Json<RunOptions>>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    let Json(options) = options.unwrap_or_default();
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match store
        .create_selected_run(&id, &task_id, session, &options)
        .await
    {
        Ok(run) => (StatusCode::CREATED, Json(run)).into_response(),
        Err(StoreError::Conflict) => {
            api_error::response(StatusCode::CONFLICT, "task_preview_changed")
        }
        Err(error) => store_error(error),
    }
}

/// Read the patch attached to an exact child.finished event.
#[utoipa::path(get, path = "/api/v1/runs/{id}/children/diff/{sequence}", tag = "Runs",
    responses((status = 200, body = openapi::ChildPatch), (status = 400, description = "Invalid sequence"),
        (status = 404, description = "Run or patch not found")))]
async fn run_child_diff(
    State(store): State<Store>,
    Path((id, sequence)): Path<(String, i64)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::optional_session(&auth, &headers)?;
    Ok(run_snapshot(store.child_diff(&id, sequence, session).await))
}

/// Read a verified full-file snapshot for an edit result event.
#[utoipa::path(get, path = "/api/v1/runs/{id}/edits/{sequence}", tag = "Runs",
    responses((status = 200, body = openapi::RunEditSnapshot), (status = 400, description = "Invalid sequence"),
        (status = 404, description = "Run or snapshot not found")))]
async fn run_edit_snapshot(
    State(store): State<Store>,
    Path((id, sequence)): Path<(String, i64)>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::optional_session(&auth, &headers)?;
    Ok(run_snapshot(
        store.edit_snapshot(&id, sequence, session).await,
    ))
}

fn run_snapshot(snapshot: Result<String, StoreError>) -> Response {
    match snapshot {
        Ok(diff) => (
            [
                (header::CACHE_CONTROL, "private, no-store"),
                (header::CONTENT_TYPE, "application/json"),
            ],
            diff,
        )
            .into_response(),
        Err(error) => store_error(error),
    }
}

/// Read group roles and states after checking the parent run.
#[utoipa::path(get, path = "/api/v1/runs/{id}/children", tag = "Tasks", responses((status = 200, body = openapi::Items<jewel_store::RunChildRecord>), (status = 404, description = "Run not found")))]
async fn run_children(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let items = store
        .read_children(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(private_json(openapi::Items { items }))
}

/// List visible runs.
#[utoipa::path(get, path = "/api/v1/runs", tag = "Tasks", responses((status = 200, body = jewel_store::RunList)))]
async fn list_runs(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let runs = view.runs().await.map_err(store_error)?;
    drop(view);
    Ok(private_json(runs))
}

/// Read a run with state-dependent controls for the caller.
#[utoipa::path(get, path = "/api/v1/runs/{id}", tag = "Tasks", responses((status = 200, body = jewel_store::RunDetail)))]
async fn get_run(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let detail = store
        .run_detail(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(detail)))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateRunJobsRequest {
    /// Inline YAML. Submitted workflows cannot request vault secrets.
    workflow: String,
    #[serde(default)]
    workflow_name: Option<String>,
    #[serde(default = "default_job_trust_level")]
    #[schema(default = "presubmit", pattern = "^(presubmit|postsubmit|periodic)$")]
    trust_level: String,
    #[serde(default)]
    runner_server_id: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct JobExecutionRequest {
    expected_version: Option<i64>,
    #[serde(default)]
    allow_secrets: bool,
    #[schema(min_items = 1, max_items = 256, write_only)]
    argv: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    /// Ignored on manual requests.
    #[serde(default)]
    env: HashMap<String, String>,
    /// Ignored on manual requests.
    #[serde(default)]
    step_env: Vec<HashMap<String, String>>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct JobExecutionReceipt {
    job: jewel_store::JobRecord,
    result: jewel_node::ExecSpawnResponse,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct RetryJobRequest {
    #[serde(default)]
    force: bool,
    expected_version: Option<i64>,
}

#[derive(Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CancelJobRequest {
    expected_version: Option<i64>,
}

fn default_job_trust_level() -> String {
    "presubmit".into()
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
enum RunJobs {
    Full(jewel_store::FullJobs),
    Page(jewel_store::JobHistory),
}

/// List saved plans, or compact history if any query parameter is provided.
#[utoipa::path(get, path = "/api/v1/runs/{id}/jobs", tag = "Jobs", params(jewel_store::JobQuery),
    responses((status = 200, body = RunJobs), (status = 400), (status = 404)))]
async fn list_run_jobs(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(query): Query<jewel_store::JobQuery>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::optional_session(&auth, &headers)?;
    let result = if query.limit.is_some()
        || query.level.is_some()
        || query.before.is_some()
        || query.after.is_some()
        || query.focus.is_some()
    {
        RunJobs::Page(
            store
                .job_history(&id, session, &query)
                .await
                .map_err(store_error)?,
        )
    } else {
        RunJobs::Full(
            store
                .visible_jobs(&id, session)
                .await
                .map_err(store_error)?,
        )
    };
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(result)))
}

/// Submit an inline workflow. Delegated users may enqueue presubmits only.
#[utoipa::path(post, path = "/api/v1/runs/{id}/jobs", tag = "Jobs", request_body = CreateRunJobsRequest,
    responses((status = 201, body = workflow_dispatch::WorkflowReceipt), (status = 400), (status = 404),
    (status = 409), (status = 413), (status = 415), (status = 422)))]
async fn create_run_jobs(
    State(store): State<Store>,
    Path(run_id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<CreateRunJobsRequest>,
) -> impl IntoResponse {
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    let delegated_by = server_access::member(&auth).map(|u| u.user.id.as_str());
    if delegated_by.is_some() && request.trust_level != "presubmit" {
        return store_error(StoreError::Forbidden);
    }
    let workflow = match parse_workflow(&request.workflow) {
        Ok(workflow) => workflow,
        Err(error) => {
            return api_error::response(StatusCode::BAD_REQUEST, &api_error::workflow(error))
        }
    };
    if workflow.jobs.values().any(|j| !j.secrets.is_empty()) {
        return api_error::response(
            StatusCode::BAD_REQUEST,
            "submitted workflows cannot request secrets",
        );
    }
    if !matches!(
        request.trust_level.as_str(),
        "presubmit" | "postsubmit" | "periodic"
    ) {
        return api_error::response(
            StatusCode::BAD_REQUEST,
            "trust_level must be presubmit, postsubmit, or periodic",
        );
    }
    let name = request
        .workflow_name
        .as_deref()
        .or(workflow.name.as_deref())
        .unwrap_or("workflow");
    let rows = match workflow_rows(&workflow, name, &request.labels, None) {
        Ok(rows) => rows,
        Err(error) => return api_error::response(StatusCode::BAD_REQUEST, &error),
    };
    WorkflowBatch {
        name,
        rows,
        trust: &request.trust_level,
        runner: request.runner_server_id.as_deref(),
        source: jewel_store::WorkflowSource::Direct { session },
    }
    .enqueue(&store, &run_id, delegated_by)
    .await
}

#[derive(Default)]
struct WorkflowBudget {
    jobs: usize,
    bytes: usize,
}

impl WorkflowBudget {
    fn accepts(&mut self, path: &str, rows: &[WorkflowRow]) -> bool {
        self.jobs += rows.len();
        self.bytes += rows.iter().map(|r| r.size(path)).sum::<usize>();
        self.jobs <= 256 && self.bytes <= 8 * 1024 * 1024
    }
}

fn workflow_rows(
    workflow: &jewel_actions::Workflow,
    workflow_name: &str,
    extra_labels: &[String],
    pin: Option<(&str, &str, &str)>,
) -> Result<Vec<WorkflowRow>, String> {
    let mut plan = build_job_plan(workflow).map_err(api_error::workflow)?;
    if let Some((batch, branch, revision)) = pin {
        workflow_checks::pin_plan(&mut plan, batch, branch, revision).map_err(|e| e.to_string())?;
    }
    if plan.is_empty() {
        return Err("empty workflow".into());
    }
    let mut rows = Vec::new();
    let mut budget = WorkflowBudget::default();
    for job in plan {
        let mut labels = job.required_labels;
        labels.extend(extra_labels.iter().cloned());
        labels.sort();
        labels.dedup();
        let labels = json!(labels).to_string();
        let needs = json!(job.needs).to_string();
        let commands = json!(job.commands).to_string();
        let env = json!(job.env).to_string();
        let step_env = json!(job.command_env).to_string();
        let instance = job.instance;
        let matrix = json!(instance.matrix).to_string();
        let row = WorkflowRow {
            id: uuid::Uuid::now_v7().to_string(),
            workflow_timeout_minutes: workflow.timeout_minutes,
            timeout_minutes: job.timeout_minutes,
            key: instance.key,
            matrix,
            labels,
            needs,
            commands,
            env,
            step_env,
            skipped: job.skipped,
        };
        if !budget.accepts(workflow_name, std::slice::from_ref(&row)) {
            return Err("expanded workflow exceeds 256 jobs or 8 MiB".into());
        }
        rows.push(row);
    }
    Ok(rows)
}

struct WorkflowBatch<'a> {
    name: &'a str,
    rows: Vec<WorkflowRow>,
    trust: &'a str,
    runner: Option<&'a str>,
    source: jewel_store::WorkflowSource<'a>,
}

impl WorkflowBatch<'_> {
    fn inputs<'a>(
        run_id: &'a str,
        name: &'a str,
        rows: &'a [WorkflowRow],
        trust: &'a str,
        runner: Option<&'a str>,
    ) -> Vec<(&'a str, CreateJobInput<'a>)> {
        rows.iter()
            .map(|row| {
                (
                    row.id.as_str(),
                    CreateJobInput {
                        run_id,
                        workflow_timeout_minutes: row.workflow_timeout_minutes,
                        timeout_minutes: row.timeout_minutes,
                        workflow_name: name,
                        job_key: &row.key,
                        skipped: row.skipped,
                        needs: &row.needs,
                        matrix: &row.matrix,
                        commands: &row.commands,
                        env: &row.env,
                        step_env: &row.step_env,
                        required_labels: &row.labels,
                        trust_level: trust,
                        runner_server_id: runner,
                        max_attempts: 3,
                    },
                )
            })
            .collect()
    }

    async fn persist(
        &self,
        store: &Store,
        run_id: &str,
        delegated_by: Option<&str>,
    ) -> Result<Vec<jewel_store::JobRecord>, StoreError> {
        let jobs = Self::inputs(run_id, self.name, &self.rows, self.trust, self.runner);
        store
            .enqueue_workflow(&jobs, delegated_by, self.source)
            .await
    }

    async fn enqueue(self, store: &Store, run_id: &str, delegated_by: Option<&str>) -> Response {
        match self.persist(store, run_id, delegated_by).await {
            Ok(created) => {
                let batch = workflow_dispatch::WorkflowReceipt {
                    workflow: self.name.to_owned(),
                    items: created,
                };
                let body = match self.source {
                    jewel_store::WorkflowSource::RequestedCheck { check, .. } => {
                        Json(workflow_checks::CheckReceipt {
                            pr_id: &check.pr_id,
                            edit_revision: check.edit_revision,
                            source_oid: &check.source_oid,
                            target_oid: &check.target_oid,
                            batch,
                        })
                        .into_response()
                    }
                    _ => Json(batch).into_response(),
                };
                (
                    StatusCode::CREATED,
                    [(header::CACHE_CONTROL, "no-store")],
                    body,
                )
                    .into_response()
            }
            Err(StoreError::Conflict) => {
                api_error::response(StatusCode::CONFLICT, "workflow_job_conflict")
            }
            Err(error) => store_error(error),
        }
    }
}

struct WorkflowRow {
    workflow_timeout_minutes: i64,
    timeout_minutes: i64,
    skipped: bool,
    id: String,
    key: String,
    matrix: String,
    labels: String,
    needs: String,
    commands: String,
    env: String,
    step_env: String,
}

impl WorkflowRow {
    fn size(&self, name: &str) -> usize {
        name.len()
            + self.key.len()
            + self.labels.len()
            + self.needs.len()
            + self.commands.len()
            + self.env.len()
            + self.step_env.len()
            + self.matrix.len()
    }
}

/// Read the saved plan and current execution state for one job.
#[utoipa::path(get, path = "/api/v1/jobs/{id}", tag = "Jobs", responses(
    (status = 200, body = jewel_store::JobRecord), (status = 404)))]
async fn get_job(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let job = store
        .job_detail(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(job)))
}

/// Read untrusted HTML from the last successful attempt of a presubmit PR check.
/// Requires a current human session with job log access. The HTML is JSON data;
/// render only after filtering, in a sandbox without scripts or network access.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/check-preview", tag = "Jobs", responses(
    (status = 200, body = jewel_store::CheckPreview), (status = 404)))]
async fn get_check_preview(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let reader = ReplayReader::capture(Some(server_access::member_session(&auth, &headers)?))
        .map_err(store_error)?;
    store
        .check_preview(&id, &reader)
        .await
        .map(private_json)
        .map_err(store_error)
}

/// Read worker assignments at claim time as a human superadmin.
/// Attempts predating recording are omitted. Assignment alone does not prove execution.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/attempts", tag = "Jobs", responses(
    (status = 200, body = jewel_store::JobAttempts), (status = 404)))]
async fn get_job_attempts(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    store
        .job_attempts(server_access::admin(&auth, &headers)?, &id)
        .await
        .map(private_json)
        .map_err(store_error)
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct JobStateRequest {
    /// Only cancelled is allowed. The dispatcher owns execution results.
    state: String,
    expected_version: Option<i64>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct ReplayQuery {
    /// Exclusive sequence cursor. A negative value starts at the first retained row.
    #[serde(default)]
    after: Option<i64>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct UploadJobArtifactRequest {
    #[schema(pattern = "^[0-9a-fA-F]{64}$")]
    digest: String,
    #[schema(min_length = 1, max_length = 255)]
    name: String,
    #[schema(minimum = 1, maximum = 4294967296u64)]
    total_size: u64,
    #[serde(default = "default_artifact_media_type")]
    #[schema(min_length = 1, max_length = 255, default = "application/octet-stream")]
    media_type: String,
    #[serde(default = "default_artifact_retention_days")]
    #[schema(minimum = 1, maximum = 3650, default = 30)]
    retention_days: i64,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    complete: bool,
    /// Base64 of a raw or zstd-compressed chunk. Decoded length: 1 to 4194304 bytes.
    #[schema(min_length = 1, write_only)]
    data: String,
    #[serde(default)]
    #[schema(pattern = "^(identity|zstd)$")]
    encoding: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ArtifactTransfer {
    artifact: jewel_store::ArtifactRecord,
    transfer: jewel_node::ArtifactPutChunkResponse,
}

fn default_artifact_media_type() -> String {
    "application/octet-stream".into()
}

const fn default_artifact_retention_days() -> i64 {
    30
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
struct DownloadJobArtifactQuery {
    #[serde(default)]
    #[param(required = false, default = 0)]
    offset: u64,
    #[serde(default = "default_artifact_chunk_size")]
    #[param(required = false, minimum = 1, maximum = 4194304, default = 4194304)]
    length: u64,
}

fn default_artifact_chunk_size() -> u64 {
    4 * 1024 * 1024
}

/// Read retained log segments in sequence order.
/// The one-based attempt is null for legacy output and retention boundaries.
/// Continue with the sequence cursor across attempts, including hidden segments.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/logs", tag = "Jobs", params(ReplayQuery),
    responses((status = 200, body = openapi::Items<jewel_store::JobLogRecord>), (status = 400), (status = 404)))]
async fn get_job_logs(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(query): Query<ReplayQuery>,
) -> Result<impl IntoResponse, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    let items = store
        .job_log_page(&id, query.after.unwrap_or(-1).max(-1), -1, &reader)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::Items { items }),
    ))
}

/// List verified artifacts by digest, in first binding order.
/// Human superadmins also see usage for enabled workflow limits.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/artifacts", tag = "Jobs",
    responses((status = 200, body = jewel_store::JobArtifactPage), (status = 404)))]
async fn list_job_artifacts(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    let page = store
        .job_artifact_page(&id, &reader)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(page)))
}

// serve() owns the data directory exclusively. Fence collection against an
// upload of the same digest without holding a SQLite writer during SSH I/O.
fn artifact_gate(digest: &str) -> &'static tokio::sync::Mutex<()> {
    static GATES: [tokio::sync::Mutex<()>; 256] =
        [const { tokio::sync::Mutex::const_new(()) }; 256];
    let index = digest
        .get(..2)
        .and_then(|prefix| u8::from_str_radix(prefix, 16).ok())
        .unwrap_or_default();
    &GATES[usize::from(index)]
}

/// Relay one chunk to the current runner. Only a verified final receipt binds the digest.
#[utoipa::path(post, path = "/api/v1/jobs/{id}/artifacts", tag = "Jobs", request_body = UploadJobArtifactRequest,
    responses((status = 200, body = ArtifactTransfer), (status = 400), (status = 404),
        (status = 409, description = "Missing or changed runner, changed job or incompatible node"),
        (status = 413, description = "JSON body exceeds 2 MiB"), (status = 422), (status = 502),
        (status = 507, description = "Workflow artifact quota exceeded or insufficient worker storage")))]
async fn upload_job_artifact(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<UploadJobArtifactRequest>,
) -> impl IntoResponse {
    let session = match server_access::optional_session(&auth, &headers) {
        Ok(session) => session,
        Err(error) => return error,
    };
    let total_size = match i64::try_from(request.total_size) {
        Ok(size) => size,
        Err(_) => return api_error::response(StatusCode::BAD_REQUEST, "artifact is too large"),
    };
    let input = CreateArtifactInput {
        digest: &request.digest,
        size: total_size,
        media_type: &request.media_type,
        retention_days: request.retention_days,
    };
    if let Err(error) = input.validate() {
        return store_error(error);
    }
    if let Err(error) = Store::validate_artifact_name(&request.name) {
        return store_error(error);
    }
    let chunk = ArtifactPutChunkRequest {
        digest: request.digest.to_ascii_lowercase(),
        offset: request.offset,
        total_size: request.total_size,
        data: request.data,
        encoding: request.encoding,
        complete: request.complete,
    };
    let end = match chunk.checked_end() {
        Ok(end) => end,
        Err(_) => return store_error(StoreError::InvalidValue("artifact chunk".into())),
    };
    let _gate = artifact_gate(&request.digest).lock().await;
    let job = match store.job_detail(&id, session).await {
        Ok(job) => job,
        Err(error) => return store_error(error),
    };
    let server_id = match job.runner_server_id.as_deref() {
        Some(server_id) => server_id,
        None => return api_error::response(StatusCode::CONFLICT, "job has no runner server"),
    };
    match store.artifact(&request.digest).await {
        Ok(record) if record.size != total_size => {
            return store_error(StoreError::InvalidValue("artifact size mismatch".into()));
        }
        Ok(_) | Err(StoreError::NotFound) => (),
        Err(error) => return store_error(error),
    }
    let result = relay_artifact_chunk(&store, &job, session, &input, chunk, end).await;
    match result {
        Ok((value, receipt)) => {
            let artifact = match store
                .record_artifact_copy(
                    &input,
                    &id,
                    server_id,
                    &receipt,
                    request.complete.then_some(request.name.as_str()),
                )
                .await
            {
                Ok(artifact) => artifact,
                Err(StoreError::Conflict) => {
                    return api_error::response(StatusCode::CONFLICT, "artifact_job_changed")
                }
                Err(error) => return store_error(error),
            };
            (
                [(header::CACHE_CONTROL, "private, no-store")],
                Json(ArtifactTransfer {
                    artifact,
                    transfer: value,
                }),
            )
                .into_response()
        }
        Err((status, error)) => api_error::response(status, error),
    }
}

/// Read a verified binding from the original worker, even if a retry moved the job.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/artifacts/{digest}", tag = "Jobs", params(DownloadJobArtifactQuery),
    responses((status = 200, body = jewel_node::ArtifactGetChunkResponse), (status = 400), (status = 404),
        (status = 409, description = "Artifact source changed"), (status = 502)))]
async fn download_job_artifact(
    State(store): State<Store>,
    Path((id, digest)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(query): Query<DownloadJobArtifactQuery>,
) -> Result<impl IntoResponse, Response> {
    let session = server_access::optional_session(&auth, &headers)?;
    if digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !(1..=default_artifact_chunk_size()).contains(&query.length)
    {
        return Err(store_error(StoreError::InvalidValue(
            "artifact range or digest".into(),
        )));
    }
    let digest = digest.to_ascii_lowercase();
    let source = || store.artifact_source(&id, &digest, session);
    let original = source().await.map_err(store_error)?;
    let size = u64::try_from(original.size).map_err(|_| artifact_relay_failed())?;
    if query.offset > size {
        return Err(store_error(StoreError::InvalidValue(
            "artifact offset".into(),
        )));
    }
    let request = ArtifactGetChunkRequest {
        digest: digest.clone(),
        offset: query.offset,
        length: query.length,
    };
    let _access =
        server_revocation::access(&original.server_id).ok_or_else(artifact_relay_failed)?;
    let mut node = node_session_for_server(&store, &original.server_id)
        .await
        .map_err(|_| artifact_relay_failed())?;
    let changed = || api_error::response(StatusCode::CONFLICT, "artifact_source_changed");
    if source().await.map_err(store_error)? != original {
        return Err(changed());
    }
    let value = relay_artifact_get_chunk(&mut node, original.receipt.is_some(), &request, size)
        .await
        .ok_or_else(artifact_relay_failed)?;
    if source().await.map_err(store_error)? != original {
        return Err(changed());
    }
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(value)))
}

fn artifact_relay_failed() -> Response {
    api_error::response(StatusCode::BAD_GATEWAY, "artifact relay failed")
}

async fn node_session_for_server(store: &Store, server_id: &str) -> Result<NodeSession, String> {
    let server = store
        .server(server_id)
        .await
        .map_err(|error| error.to_string())?;
    if server.role != "worker" || server.host_key_confirmed == 0 || server.status != "ready" {
        return Err("a ready, confirmed worker is required".into());
    }
    NodeSession::connect(
        enrollment::options(store, &server)
            .await
            .map_err(|e| e.to_string())?,
    )
    .await
    .map_err(|error| error.to_string())
}

async fn trusted_job_session(store: &Store, server_id: &str) -> Result<NodeSession, String> {
    let server = store
        .server(server_id)
        .await
        .map_err(|_| "trusted worker unavailable")?;
    if server.role != "trusted" || server.host_key_confirmed != 1 || server.status != "ready" {
        return Err("trusted worker unavailable".into());
    }
    let options = enrollment::options(store, &server)
        .await
        .map_err(|_| "trusted worker credentials unavailable")?;
    NodeSession::connect(options)
        .await
        .map_err(|_| "trusted worker connection failed".into())
}

async fn relay_artifact_chunk(
    store: &Store,
    job: &jewel_store::JobRecord,
    token: Option<&str>,
    input: &CreateArtifactInput<'_>,
    request: ArtifactPutChunkRequest,
    end: u64,
) -> Result<
    (
        jewel_node::ArtifactPutChunkResponse,
        jewel_store::ArtifactUpload,
    ),
    (StatusCode, &'static str),
> {
    let failed = (StatusCode::BAD_GATEWAY, "artifact relay failed");
    let server_id = job.runner_server_id.as_deref().ok_or(failed)?;
    let _access = server_revocation::access(server_id).ok_or(failed)?;
    let mut session = node_session_for_server(store, server_id)
        .await
        .map_err(|_| failed)?;
    let mut params = serde_json::to_value(&request).map_err(|_| failed)?;
    let receipt = store
        .begin_artifact_upload(input, job, token)
        .await
        .map_err(|error| match error {
            StoreError::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            StoreError::Conflict => (StatusCode::CONFLICT, "artifact_job_changed"),
            StoreError::WorkflowArtifactQuotaExceeded => (
                StatusCode::INSUFFICIENT_STORAGE,
                "workflow_artifact_quota_exceeded",
            ),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, "artifact intent failed"),
        })?;
    params["receipt"] = json!(receipt.receipt());
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "job_artifact.upload".into(),
            params,
        })
        .await
        .map_err(|_| failed)?;
    let _ = session.close().await;
    if response.result.is_some() && response.error.is_some() {
        return Err(failed);
    }
    if let Some(error) = response.error {
        // Only these errors prove the node never started writing. A generic
        // failure may have happened after rename (e.g. directory fsync).
        if matches!(error.code, jewel_node::STORAGE_FULL | -32601) {
            if let Err(e) = store
                .dismiss_artifact_upload(input.digest, server_id, receipt.receipt())
                .await
            {
                tracing::warn!(error=%e, "could not retire rejected artifact upload");
            }
        }
        return Err(if error.code == jewel_node::STORAGE_FULL {
            (StatusCode::INSUFFICIENT_STORAGE, "artifact_storage_full")
        } else if error.code == -32601 {
            (StatusCode::CONFLICT, "artifact_node_update_required")
        } else {
            failed
        });
    }
    let mut result = response.result.ok_or(failed)?;
    if result["receipt"] != receipt.receipt() {
        return Err(failed);
    }
    let ack: jewel_node::ArtifactPutChunkResponse =
        serde_json::from_value(result["transfer"].take()).map_err(|_| failed)?;
    if ack.digest != request.digest
        || ack.complete != request.complete
        || ack.received < end
        || ack.received > request.total_size
        || (ack.complete && ack.received != request.total_size)
    {
        return Err(failed);
    }
    Ok((ack, receipt))
}

async fn relay_artifact_get_chunk(
    session: &mut NodeSession,
    tracked: bool,
    request: &ArtifactGetChunkRequest,
    size: u64,
) -> Option<jewel_node::ArtifactGetChunkResponse> {
    use sha2::{Digest, Sha256};
    let response = session
        .request(RpcRequest {
            id: 1,
            method: if tracked {
                "job_artifact.get_chunk"
            } else {
                "artifact.get_chunk"
            }
            .into(),
            params: serde_json::to_value(request).ok()?,
        })
        .await
        .ok()?;
    let _ = session.close().await;
    if response.error.is_some() {
        return None;
    }
    let value: jewel_node::ArtifactGetChunkResponse =
        serde_json::from_value(response.result?).ok()?;
    let length = request.length.min(size.checked_sub(request.offset)?);
    if value.digest != request.digest
        || value.offset != request.offset
        || value.total_size != size
        || value.complete != (request.offset + length == size)
        || value.data.len() as u64 != length.div_ceil(3) * 4
    {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&value.data)
        .ok()?;
    if bytes.len() as u64 != length
        || (length == size && hex::encode(Sha256::digest(&bytes)) != request.digest)
    {
        return None;
    }
    Some(value)
}

async fn relay_artifact_remove(
    store: &Store,
    item: &jewel_store::ArtifactCleanup,
) -> Result<(), String> {
    let _access = server_revocation::access(&item.server_id).ok_or("worker unavailable")?;
    let mut session = node_session_for_server(store, &item.server_id).await?;
    let method = if item.pending {
        "job_artifact.abandon"
    } else {
        "job_artifact.remove"
    };
    let response = session
        .request(RpcRequest {
            id: 1,
            method: method.into(),
            params: json!({"digest":item.digest,"receipt":item.receipt}),
        })
        .await
        .map_err(|error| error.to_string())?;
    let _ = session.close().await;
    if let Some(error) = response.error {
        return Err(error.message);
    }
    let ack = response.result.ok_or("missing removal receipt")?;
    if ack["digest"] != item.digest
        || ack["receipt"] != item.receipt
        || !ack["removed"].is_boolean()
    {
        return Err("invalid removal receipt".into());
    }
    Ok(())
}

/// SSE: each data field is one JobLogRecord, with its sequence as id.
/// Attempt numbers match the JSON log. Filter after advancing the shared cursor.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/logs/stream", tag = "Jobs",
    params(ReplayQuery, ("Last-Event-ID" = Option<String>, Header, description = "Nonnegative sequence; nonempty values override after")),
    responses((status = 200, body = String, content_type = "text/event-stream"), (status = 400), (status = 404)))]
async fn job_logs_stream(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    Query(query): Query<ReplayQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    replay_stream(store, ReplayLog::Job(id), query, &auth, &headers).await
}

/// Cancel a job via the legacy state endpoint.
#[utoipa::path(post, path = "/api/v1/jobs/{id}/state", tag = "Jobs", request_body = JobStateRequest,
    responses((status = 200, body = jewel_store::JobRecord), (status = 400), (status = 404), (status = 409),
    (status = 413), (status = 415), (status = 422), (status = 428, description = "Job version required")))]
async fn update_job_state(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<JobStateRequest>,
) -> Result<Response, Response> {
    if request.state != "cancelled" {
        return Err(store_error(StoreError::InvalidTransition(
            "only the dispatcher can publish execution results".into(),
        )));
    }
    control_job(
        &store,
        &id,
        server_access::optional_session(&auth, &headers)?,
        JobAction::Cancel,
        request.expected_version,
    )
    .await
}

/// Preview all sibling versions and the subset eligible for a group retry.
#[utoipa::path(get, path = "/api/v1/jobs/{id}/retry-group", tag = "Jobs",
    responses((status = 200, body = jewel_store::RetryGroup), (status = 409)))]
async fn preview_group_retry(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let preview = store
        .preview_group_retry(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(preview),
    ))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct RetryGroupRequest {
    /// Exact ordered version vector from the preview, including untouched jobs.
    #[schema(min_items = 2, max_items = 256)]
    expected: Vec<jewel_store::JobVersion>,
    /// Exact targets displayed to the operator, in preview order. Legacy clients may omit this field.
    #[serde(default, deserialize_with = "provided_targets")]
    #[schema(value_type = Vec<String>, required = false, min_items = 1, max_items = 256)]
    target_ids: Option<Vec<String>>,
}

fn provided_targets<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(d).map(Some)
}

#[derive(Serialize, utoipa::ToSchema)]
struct RetryGroupReceipt {
    #[schema(min_items = 1, max_items = 256)]
    queued: Vec<jewel_store::JobVersion>,
}

/// Atomically requeue failed and cancelled jobs from the previewed invocation.
#[utoipa::path(post, path = "/api/v1/jobs/{id}/retry-group", tag = "Jobs", request_body = RetryGroupRequest,
    responses((status = 200, body = RetryGroupReceipt), (status = 400), (status = 409),
    (status = 413), (status = 415), (status = 422)))]
async fn retry_group(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<RetryGroupRequest>,
) -> Result<impl IntoResponse, Response> {
    let queued = store
        .retry_group(
            &id,
            &request.expected,
            request.target_ids.as_deref(),
            server_access::optional_session(&auth, &headers)?,
        )
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(RetryGroupReceipt { queued }),
    ))
}

/// Retry one job without extending the workflow deadline or resetting attempts.
#[utoipa::path(post, path = "/api/v1/jobs/{id}/retry", tag = "Jobs", request_body = RetryJobRequest,
    responses((status = 200, body = jewel_store::JobRecord), (status = 400), (status = 404), (status = 409),
    (status = 413), (status = 415), (status = 422), (status = 428, description = "Job version required")))]
async fn retry_job(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<RetryJobRequest>,
) -> Result<Response, Response> {
    control_job(
        &store,
        &id,
        server_access::optional_session(&auth, &headers)?,
        JobAction::Retry {
            force: request.force,
        },
        request.expected_version,
    )
    .await
}

/// Cancel a queued or running job at its displayed version.
#[utoipa::path(post, path = "/api/v1/jobs/{id}/cancel", tag = "Jobs", request_body = CancelJobRequest,
    responses((status = 200, body = jewel_store::JobRecord), (status = 400), (status = 404), (status = 409),
    (status = 413), (status = 428, description = "Job version required")))]
async fn cancel_job(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, Response> {
    // Treat legacy empty requests as missing a precondition, not as wildcards.
    let request = if body.is_empty() {
        CancelJobRequest::default()
    } else if let Ok(request) = serde_json::from_slice(&body) {
        request
    } else {
        return Err(StatusCode::BAD_REQUEST.into_response());
    };
    control_job(
        &store,
        &id,
        server_access::optional_session(&auth, &headers)?,
        JobAction::Cancel,
        request.expected_version,
    )
    .await
}

async fn control_job(
    store: &Store,
    id: &str,
    session: Option<&str>,
    action: JobAction,
    version: Option<i64>,
) -> Result<Response, Response> {
    let version = version.ok_or_else(|| store_error(StoreError::JobVersionRequired))?;
    let job = store
        .control_job(id, action, version, session)
        .await
        .map_err(store_error)?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(job)).into_response())
}

/// Claim a queued inline job at its displayed version and run one secret-free command.
#[utoipa::path(post, path = "/api/v1/jobs/{id}/execute", tag = "Jobs", request_body = JobExecutionRequest,
    responses((status = 200, body = JobExecutionReceipt), (status = 400), (status = 404), (status = 409),
    (status = 413), (status = 415), (status = 422), (status = 428, description = "Job version required"),
    (status = 502, description = "Execution interrupted; inspect the recorded attempt")))]
async fn execute_job(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<JobExecutionRequest>,
) -> Result<impl IntoResponse, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    if request.allow_secrets {
        return Err(api_error::response(
            StatusCode::FORBIDDEN,
            "manual jobs cannot request secrets",
        ));
    }
    if request.argv.len() > 256
        || request
            .argv
            .first()
            .is_none_or(|v| v.trim().is_empty() || v == "__jewel_checkout__")
        || request
            .argv
            .iter()
            .any(|v| v.is_empty() || v.contains('\0'))
    {
        return Err(store_error(StoreError::InvalidValue(
            "manual job argv".into(),
        )));
    }
    if request.cwd.is_some() {
        return Err(api_error::response(
            StatusCode::BAD_REQUEST,
            "manual jobs use the attempt workspace",
        ));
    }
    // Own the claim too: a disconnect during COMMIT must not abandon a running
    // attempt. Only the hashed session and the override command cross tasks.
    let receipt = tokio::spawn(async move {
        let job = store
            .claim_manual_job(&id, request.expected_version, &reader)
            .await
            .map_err(|e| match e {
                StoreError::Conflict => {
                    api_error::response(StatusCode::CONFLICT, "job_not_claimable")
                }
                other => store_error(other),
            })?;
        let attempt = job.attempts;
        let outcome = execute_job_claimed(
            store.clone(),
            job,
            vec![request.argv],
            JobExecutionRequest::default(),
            true,
        )
        .await;
        let current = store.read_job(&id, &reader).await.map_err(store_error)?;
        let (job, result) = outcome.map_err(|_| {
            api_error::response(StatusCode::BAD_GATEWAY, "job_execution_interrupted")
        })?;
        if job.attempts != attempt
            || job.state == "cancelled"
            || job.state_version != current.state_version
        {
            return Err(store_error(StoreError::InvalidTransition(
                "job changed".into(),
            )));
        }
        Ok(JobExecutionReceipt { job, result })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())??;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(receipt),
    ))
}

/// Claim and dispatch only runnable jobs, recovering expired attempts after restart.
async fn job_scheduler(store: Store) {
    let holder = format!("{}-{}", std::process::id(), uuid::Uuid::now_v7());
    let mut log_cleanup_ticks = 0_u8;
    loop {
        if !store
            .acquire_scheduler_lease("jobs", &holder, 10)
            .await
            .unwrap_or(false)
        {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        if let Err(error) = store.expire_jobs().await {
            tracing::warn!(%error, "cannot expire workflow jobs");
        }
        let _ = store.recover_orphaned_jobs(120).await;
        if log_cleanup_ticks == 0 {
            log_cleanup_ticks = match store
                .maintain_job_logs(config::get().jobs.log_retention_days)
                .await
            {
                Ok(true) => 0,
                Ok(false) => 29,
                Err(error) => {
                    tracing::warn!(%error, "cannot expire job logs");
                    29
                }
            };
        } else {
            log_cleanup_ticks -= 1;
        }
        if let Ok(jobs) = store.queued_jobs(16).await {
            for job in jobs {
                let commands: Vec<Vec<String>> =
                    match serde_json::from_str::<Vec<Vec<String>>>(&job.commands) {
                        Ok(commands) if !commands.is_empty() => commands,
                        _ => {
                            let _ = store
                                .update_job_state(&job.id, "cancelled", Some("job has no commands"))
                                .await;
                            continue;
                        }
                    };
                let env =
                    serde_json::from_str::<HashMap<String, String>>(&job.env).unwrap_or_default();
                let step_env = serde_json::from_str::<Vec<HashMap<String, String>>>(&job.step_env)
                    .unwrap_or_default();
                let Ok(job) = store.claim_job(&job.id).await else {
                    continue;
                };
                let execution = JobExecutionRequest {
                    env,
                    step_env,
                    ..Default::default()
                };
                let execution_store = store.clone();
                tokio::spawn(async move {
                    if let Err(error) =
                        execute_job_claimed(execution_store, job, commands, execution, false).await
                    {
                        tracing::warn!(%error, "job execution interrupted");
                    }
                });
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

// serve() holds the data directory lock. Keep SSH latency outside the job
// scheduler's ten-second lease and allow only one collection pass at a time.
async fn artifact_collector(store: Store) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        cleanup_expired_artifacts(&store).await;
    }
}

async fn cleanup_expired_artifacts(store: &Store) {
    let expired = match store.expired_copies().await {
        Ok(items) => items,
        Err(error) => {
            tracing::warn!(error = %error, "could not list expired artifacts");
            return;
        }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    for item in expired {
        let (digest, worker, receipt) = (&item.digest, &item.server_id, &item.receipt);
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let Ok(_gate) = artifact_gate(digest).try_lock() else {
            continue;
        };
        let due = if item.pending {
            store.check_abandoned_upload(&item).await
        } else {
            store.check_expired_copy(digest, worker, receipt).await
        };
        match due {
            Ok(true) => (),
            Ok(false) => continue,
            Err(error) => {
                tracing::warn!(%error,"could not verify artifact expiry");
                continue;
            }
        }
        match tokio::time::timeout_at(deadline, relay_artifact_remove(store, &item)).await {
            Ok(Ok(())) if item.pending => {
                if let Err(error) = store.dismiss_artifact_upload(digest, worker, receipt).await {
                    tracing::warn!(%digest,%worker,%error,"artifact intent could not be retired");
                }
            }
            Ok(Ok(())) => match store.forget_expired_copy(digest, worker, receipt).await {
                Ok(true) => tracing::info!(%digest,%worker,"expired job artifact copy collected"),
                Ok(false) => (),
                Err(error) => {
                    tracing::warn!(%digest,%worker,%error,"artifact receipt could not be retired")
                }
            },
            Ok(Err(error)) => tracing::warn!(%digest,%worker,%error,"artifact cleanup deferred"),
            Err(_) => break,
        }
    }
}

// Keep only an unfinished match between polls. stdout and stderr have separate tails.
fn redact_segment(tail: &mut String, chunk: &str, secrets: &[&str], finished: bool) -> String {
    tail.push_str(chunk);
    let mut output = String::new();
    let mut remaining = tail.as_str();
    while !remaining.is_empty() {
        if !finished
            && secrets
                .iter()
                .any(|s| s.len() > remaining.len() && s.starts_with(remaining))
        {
            break;
        }
        if let Some(secret) = secrets
            .iter()
            .filter(|s| !s.is_empty() && remaining.starts_with(**s))
            .max_by_key(|s| s.len())
        {
            output.push_str("[REDACTED]");
            remaining = &remaining[secret.len()..];
        } else {
            let ch = remaining.chars().next().expect("nonempty log segment");
            output.push(ch);
            remaining = &remaining[ch.len_utf8()..];
        }
    }
    tail.drain(..tail.len() - remaining.len());
    output
}

#[test]
fn log_redaction_spans_polls_and_preserves_partial_nonmatches() {
    let secrets = ["key-prefix", "key-prefix-long", "密钥🔒", "7", "短"];
    let line = "✅key-prefix-long密钥🔒key-prefix!7短key-pre";
    for (cut, _) in line.char_indices() {
        let mut tail = String::new();
        let mut output = redact_segment(&mut tail, &line[..cut], &secrets, false);
        output.push_str(&redact_segment(&mut tail, &line[cut..], &secrets, false));
        output.push_str(&redact_segment(&mut tail, "", &secrets, true));
        assert_eq!(
            output,
            "✅[REDACTED][REDACTED][REDACTED]![REDACTED][REDACTED]key-pre"
        );
        assert!(tail.is_empty());
    }
}

async fn execute_job_claimed(
    store: Store,
    job: jewel_store::JobRecord,
    commands: Vec<Vec<String>>,
    request: JobExecutionRequest,
    capture: bool,
) -> Result<(jewel_store::JobRecord, jewel_node::ExecSpawnResponse), String> {
    let attempt = job.attempts;
    let now = tokio::time::Instant::now();
    let remaining = job.attempt_deadline.ok_or("missing job deadline")? * 1000
        - jiff::Timestamp::now().as_millisecond();
    let deadline =
        now + Duration::from_millis(remaining.clamp(0, job.timeout_minutes * 60_000) as u64);
    let heartbeat_store = store.clone();
    let heartbeat_id = job.id.clone();
    let heartbeat_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            if heartbeat_store
                .heartbeat_job(&heartbeat_id, attempt)
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let _heartbeat_guard = AbortOnDrop(heartbeat_task);
    let result = async {
        let server = job.runner_server_id.as_deref().ok_or("missing worker")?;
        // A cancellation can release the database slot before SSH has closed.
        let _access = server_revocation::access(server).ok_or("worker unavailable")?;
        let policy = store
            .attempt_policy(&job.id, attempt, server)
            .await
            .map_err(|_| "job authorization failed")?;
        let trusted = policy.trusted;
        if trusted && capture {
            return Err("manual execution forbidden".into());
        }
        let mut session = tokio::time::timeout_at(deadline, async {
            if trusted {
                trusted_job_session(&store, server).await
            } else {
                node_session_for_server(&store, server).await
            }
        })
        .await
        .map_err(|_| "job timeout")??;
        let result = tokio::time::timeout_at(
            deadline,
            run_job_steps(
                &store,
                &job,
                commands,
                request,
                &mut session,
                capture,
                JobSandbox { deadline, policy },
            ),
        )
        .await;
        // Close even if an RPC was cancelled mid-frame. EOF makes the node
        // stop the active command; never reuse a timed-out channel.
        let _ = timeout(Duration::from_secs(3), session.close()).await;
        let result = result.map_err(|_| "job timeout")?;
        // A node error can contain arbitrary text, including an echoed RPC.
        if trusted {
            result.map_err(|_| "trusted job interrupted".to_owned())
        } else {
            result
        }
    }
    .await;
    let error = match &result {
        Ok(output) if output.status == 0 => None,
        Ok(output) if output.status == jewel_node::WORKSPACE_LIMIT => {
            Some("workspace limit".into())
        }
        Ok(output) => Some(format!("job command exited with status {}", output.status)),
        Err(message) if capture && message != "job timeout" => {
            Some("manual execution interrupted".into())
        }
        Err(message) => Some(message.clone()),
    };
    let updated = store
        .finish_job_attempt(&job.id, attempt, error.is_none(), error.as_deref())
        .await
        .map_err(|e| e.to_string())?;
    if let Some(reason @ ("job timeout" | "workflow timeout")) = updated.error.as_deref() {
        return Err(reason.into());
    }
    Ok((updated, result?))
}

struct JobSandbox {
    deadline: tokio::time::Instant,
    policy: jewel_store::workflow_values::AttemptPolicy,
}

impl JobSandbox {
    fn open(&self, id: &str, attempt: i64) -> RpcRequest {
        let remaining = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now());
        let mut params =
            json!({"job_id":id,"attempt":attempt,"budget_ms":remaining.as_millis() as u64});
        if let Some(bytes) = self.policy.workspace_limit_bytes {
            params["workspace_limit_bytes"] = json!(bytes);
        }
        RpcRequest {
            id: 0,
            method: "sandbox.open".into(),
            params,
        }
    }

    // Older nodes ignore unknown parameters. Require the exact integer before
    // issuing a checkout token, opening trusted values or sending a command.
    fn confirmed_root(&self, reply: jewel_node::RpcResponse) -> Option<String> {
        let value = reply.result?;
        if reply.error.is_some()
            || reply.id != 0
            || value["job_deadline"] != 1
            || (self.policy.trusted && value["job_env_pipe"] != 1)
            || self
                .policy
                .workspace_limit_bytes
                .is_some_and(|bytes| value["workspace_limit_bytes"].as_i64() != Some(bytes))
        {
            return None;
        }
        value["path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}

#[test]
fn sandbox_budget_requires_the_exact_worker_receipt_before_dispatch() {
    let bytes = 1_747_626;
    for trusted in [false, true] {
        let mut sandbox = JobSandbox {
            deadline: tokio::time::Instant::now() + Duration::from_secs(60),
            policy: jewel_store::workflow_values::AttemptPolicy {
                trusted,
                workspace_limit_bytes: None,
            },
        };
        let mut value = json!({"job_deadline":1,"job_env_pipe":1,"path":"/work"});
        let reply = |v: &serde_json::Value| jewel_node::RpcResponse {
            id: 0,
            result: Some(v.clone()),
            error: None,
        };
        assert!(sandbox
            .open("job", 1)
            .params
            .get("workspace_limit_bytes")
            .is_none());
        assert_eq!(
            sandbox.confirmed_root(reply(&value)).as_deref(),
            Some("/work")
        );
        sandbox.policy.workspace_limit_bytes = Some(bytes);
        let params = sandbox.open("job", 2).params;
        assert_eq!(params["workspace_limit_bytes"].as_i64(), Some(bytes));
        assert_eq!(params["attempt"], 2);
        assert!(sandbox.confirmed_root(reply(&value)).is_none());
        for bad in [
            json!(null),
            json!(false),
            json!("1747626"),
            json!(1747626.0),
            json!(bytes + 1),
            json!(bytes - 1),
        ] {
            value["workspace_limit_bytes"] = bad;
            assert!(sandbox.confirmed_root(reply(&value)).is_none());
        }
        value["workspace_limit_bytes"] = json!(bytes);
        assert_eq!(
            sandbox.confirmed_root(reply(&value)).as_deref(),
            Some("/work")
        );
        let mut conflict = reply(&value);
        conflict.error = Some(jewel_node::RpcError {
            code: -1,
            message: "denied".into(),
        });
        assert!(sandbox.confirmed_root(conflict).is_none());
        value["job_env_pipe"] = json!(0);
        assert_eq!(sandbox.confirmed_root(reply(&value)).is_none(), trusted);
        value["job_deadline"] = json!(0);
        assert!(sandbox.confirmed_root(reply(&value)).is_none());
    }
}

async fn run_job_steps(
    store: &Store,
    job: &jewel_store::JobRecord,
    commands: Vec<Vec<String>>,
    request: JobExecutionRequest,
    session: &mut NodeSession,
    capture: bool,
    sandbox: JobSandbox,
) -> Result<jewel_node::ExecSpawnResponse, String> {
    let id = job.id.as_str();
    let attempt = job.attempts;
    let mut output = jewel_node::ExecSpawnResponse {
        status: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    let task = store
        .task_for_run(&job.run_id)
        .await
        .map_err(|error| error.to_string())?;
    let public_base = config::get()
        .http
        .public_base_url
        .as_deref()
        .unwrap_or("http://127.0.0.1:3000")
        .trim_end_matches('/');
    let clone_url = format!(
        "{public_base}/git/{}/{}.git",
        task.repository_owner, task.repository_name
    );
    let opened = session
        .request(sandbox.open(id, attempt))
        .await
        .map_err(|e| e.to_string())?;
    if opened
        .error
        .as_ref()
        .is_some_and(|e| e.code == jewel_node::STORAGE_FULL)
    {
        output.status = jewel_node::WORKSPACE_LIMIT;
        return Ok(output);
    }
    let checkout_root = sandbox
        .confirmed_root(opened)
        .ok_or("job sandbox unavailable")?;
    let mut working_cwd = checkout_root.clone();
    let mut planned = Vec::new();
    let mut first_script = 0;
    for (index, argv) in commands.into_iter().enumerate() {
        if argv.first().map(String::as_str) == Some("__jewel_checkout__") {
            // Older persisted plans may predate the first-active-step rule.
            if index != 0 {
                return Err("checkout must be the first active step".into());
            }
            let reference = argv.get(1).cloned().unwrap_or_default();
            let relative_path = argv.get(2).cloned().unwrap_or_default();
            let checkout_path = if relative_path.is_empty() {
                "repo".to_owned()
            } else {
                relative_path
            };
            working_cwd = format!("{checkout_root}/{checkout_path}");
            let mode = argv.get(3).map(String::as_str);
            first_script = 2; // controlled clone followed by offline checkout
            planned.push((index, "sandbox.checkout", json!({
                "url":clone_url, "reference":reference, "path":checkout_path, "merge":mode==Some("merge")
            })));
            // Pinned and merge plans already include their exact checkout.
            if !matches!(mode, Some("pinned" | "merge")) {
                planned.push((index, "sandbox.start", json!({
                    "argv":["git","reset","--hard","HEAD"], "cwd":working_cwd,"timeout_ms":600_000
                })));
            }
        } else {
            if argv.is_empty() {
                return Err(format!("job command {index} is empty"));
            }
            planned.push((
                index,
                "sandbox.start",
                json!({
                    "argv":argv, "cwd":working_cwd, "timeout_ms":600_000,
                    "env":request.step_env.get(index).unwrap_or(&request.env)
                }),
            ));
        }
    }
    for (index, method, mut params) in planned {
        if !store
            .job_attempt_active(id, attempt)
            .await
            .map_err(|e| e.to_string())?
        {
            return Err("job attempt no longer active".into());
        }
        let checkout_token = if method == "sandbox.checkout" {
            let token = store
                .issue_job_git_token(id, attempt, 600)
                .await
                .map_err(|error| error.to_string())?;
            params["token"] = json!(token);
            Some(token)
        } else {
            None
        };
        let values = if sandbox.policy.trusted && method == "sandbox.start" && index >= first_script
        {
            let key = configured_master_key().map_err(|_| "workflow key unavailable")?;
            let values = store
                .open_job_values(
                    id,
                    attempt,
                    job.runner_server_id.as_deref().ok_or("missing worker")?,
                    &key,
                )
                .await
                .map_err(|_| "workflow grant unavailable")?;
            let env = params["env"]
                .as_object_mut()
                .ok_or("missing step environment")?;
            for (name, value) in &values {
                if env.insert(name.clone(), json!(value)).is_some() {
                    return Err("conflicting workflow binding".into());
                }
            }
            values
        } else {
            Default::default()
        };
        let mut secrets: Vec<&str> = request
            .env
            .values()
            .chain(request.step_env.iter().flat_map(|env| env.values()))
            .filter(|value| !value.is_empty() && (capture || value.len() >= 4))
            .map(String::as_str)
            .collect();
        secrets.extend(checkout_token.as_deref());
        secrets.extend(values.values().map(String::as_str));
        secrets.sort_unstable();
        secrets.dedup();
        let mut pending = [String::new(), String::new()];
        let result = session
            .request(RpcRequest {
                id: index as u64 + 1,
                method: method.into(),
                params,
            })
            .await;
        let session_id = match result {
            Ok(response)
                if response
                    .error
                    .as_ref()
                    .is_some_and(|e| e.code == jewel_node::STORAGE_FULL) =>
            {
                if let Some(token) = &checkout_token {
                    store
                        .revoke_job_git_token(token)
                        .await
                        .map_err(|error| error.to_string())?;
                }
                output.status = jewel_node::WORKSPACE_LIMIT;
                return Ok(output);
            }
            Ok(response) if response.error.is_none() => response
                .result
                .as_ref()
                .and_then(|value| value.get("session_id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| "node did not return an exec session".to_owned()),
            Ok(response) => Err(response
                .error
                .map(|error| error.message)
                .unwrap_or_else(|| "node execution failed".into())),
            Err(error) => Err(error.to_string()),
        };
        let session_id = session_id.map_err(|e| {
            if checkout_token.is_some() {
                "worker checkout failed".into()
            } else {
                e
            }
        })?;
        let mut stdout_after = 0_u64;
        let mut stderr_after = 0_u64;
        loop {
            if !store.job_attempt_active(id, attempt).await.unwrap_or(false) {
                let _ = session
                    .request(RpcRequest {
                        id: index as u64 + 10_000,
                        method: "exec.cancel".into(),
                        params: json!({"session_id": &session_id}),
                    })
                    .await;
                return Err("job attempt no longer active".into());
            }
            let response = session
                .request(RpcRequest {
                    id: index as u64 + 20_000,
                    method: "exec.poll".into(),
                    params: json!({
                        "session_id": &session_id,
                        "stdout_after": stdout_after,
                        "stderr_after": stderr_after,
                    }),
                })
                .await;
            let response = match response {
                Ok(response) if response.error.is_none() => response,
                _ if checkout_token.is_some() => return Err("worker checkout poll failed".into()),
                Ok(response) => {
                    let message = response
                        .error
                        .map(|error| error.message)
                        .unwrap_or_else(|| "node execution poll failed".into());
                    return Err(message);
                }
                Err(error) => {
                    let message = error.to_string();
                    return Err(message);
                }
            };
            if let Some(value) = response.result.as_ref() {
                let status = value.get("status").and_then(serde_json::Value::as_i64);
                for (stream, tail) in ["stdout", "stderr"].into_iter().zip(&mut pending) {
                    let chunk = value
                        .get(stream)
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let content = redact_segment(tail, chunk, &secrets, status.is_some());
                    if capture {
                        let target = if stream == "stdout" {
                            &mut output.stdout
                        } else {
                            &mut output.stderr
                        };
                        target.push_str(&content);
                    }
                    let mut rest = content.as_str();
                    while !rest.is_empty() {
                        let end = rest.floor_char_boundary(1_048_576.min(rest.len()));
                        store
                            .append_job_log(id, attempt, stream, &rest[..end])
                            .await
                            .map_err(|error| error.to_string())?;
                        rest = &rest[end..];
                    }
                }
                stdout_after = value
                    .get("stdout_next")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(stdout_after);
                stderr_after = value
                    .get("stderr_next")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(stderr_after);
                if let Some(status) = status {
                    if let Some(token) = &checkout_token {
                        store
                            .revoke_job_git_token(token)
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                    if status != 0 {
                        output.status = i32::try_from(status).unwrap_or(-1);
                        return Ok(output);
                    }
                    break;
                }
            } else {
                return Err("missing worker poll result".into());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    Ok(output)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateDeploymentRequest {
    run_id: String,
    server_id: String,
    revision: String,
    #[serde(default = "default_health")]
    health: String,
    rollback_revision: Option<String>,
}

fn default_health() -> String {
    "pending".into()
}

/// Visible deployment history. Providing any query parameter selects cursor pagination.
/// Filters narrow both the cursor window and counts to matching visible records.
#[utoipa::path(get, path = "/api/v1/deployments", tag = "Deployments", params(jewel_store::DeploymentQuery),
    responses((status = 200, body = openapi::DeploymentList), (status = 400, description = "Invalid limit, cursor or filter")))]
async fn list_deployments(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(query): Query<jewel_store::DeploymentQuery>,
) -> Result<Response, Response> {
    let mut view = dashboard(&store, &auth, &headers).await?;
    let result = if query.limit.is_some()
        || query.before.is_some()
        || query.after.is_some()
        || query.outcome.is_some()
        || query.prefix.is_some()
    {
        openapi::DeploymentList::Page(view.deployment_history(&query).await.map_err(store_error)?)
    } else {
        openapi::DeploymentList::Full(openapi::FullDeployments {
            items: view.deployments().await.map_err(store_error)?,
        })
    };
    drop(view);
    Ok(private_json(result))
}

/// Read a visible deployment. The Run link is null without repository access.
#[utoipa::path(get, path = "/api/v1/deployments/{id}", tag = "Deployments",
    responses((status = 200, body = jewel_store::DeploymentDetail), (status = 404, description = "Deployment unavailable")))]
async fn get_deployment(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    axum::Extension(control): axum::Extension<proxy::Control>,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    let item = store
        .visible_deployment_with_readers(
            &id,
            server_access::optional_session(&auth, &headers)?,
            &proxy::reader_routes(&auth),
            |host, generation, server, port| {
                proxy::loaded_site(&control, host, generation, server, port).is_some()
            },
        )
        .await
        .map_err(store_error)?;
    Ok(private_json(item))
}

fn deployment_error(error: StoreError) -> Response {
    match error {
        StoreError::Conflict => api_error::response(StatusCode::CONFLICT, "deployment_changed"),
        StoreError::Database(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        other => store_error(other),
    }
}

/// Create a queued manual deployment as a human superadmin.
#[utoipa::path(post, path="/api/v1/deployments",tag="Deployments",request_body=CreateDeploymentRequest,
    responses((status=201,body=jewel_store::DeploymentRecord<String>),(status=400),(status=404),(status=409),(status=413),(status=415),(status=422),(status=500)))]
async fn create_deployment(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<CreateDeploymentRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Response> {
    let token = server_access::admin(&auth, &headers)?;
    let Json(request) = deployment_json(body)?;
    let item = store
        .create_manual_deployment(
            token,
            &CreateDeploymentInput {
                run_id: &request.run_id,
                server_id: &request.server_id,
                revision: &request.revision,
                health: &request.health,
                rollback_revision: request.rollback_revision.as_deref(),
            },
        )
        .await
        .map_err(deployment_error)?;
    Ok((StatusCode::CREATED, private_json(item)).into_response())
}

fn deployment_json<T>(
    body: Result<Json<T>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<T>, Response> {
    body.map_err(|e| api_error::response(e.status(), "invalid_deployment_request"))
}

// The original ID must also fit into a 4 KiB inspection, even with JSON escaping.
fn valid_manual_plan_id(plan: &str, id: &str) -> bool {
    !plan.trim().is_empty() && plan.len() <= 512 && plan != format!("release-{id}")
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct DeploymentStateRequest {
    state: String,
    /// Only for marking a claimed deployment failed after checking the target.
    #[serde(default)]
    inspected: bool,
    /// Original plan ID for an inspection. Defaults to deployment-{id}.
    plan_id: Option<String>,
}

async fn deployment_node_session(
    store: &Store,
    deployment_id: &str,
) -> Result<
    (
        jewel_store::DeploymentRecord,
        jewel_store::ServerRecord,
        NodeSession,
        tokio::sync::OwnedRwLockReadGuard<()>,
    ),
    Response,
> {
    let deployment = store
        .deployment(deployment_id)
        .await
        .map_err(deployment_error)?;
    let access = server_revocation::access(&deployment.server_id)
        .ok_or_else(|| deployment_error(StoreError::Conflict))?;
    let server = store
        .server(&deployment.server_id)
        .await
        .map_err(deployment_error)?;
    if server.role != "deploy" {
        return Err(api_error::response(
            StatusCode::CONFLICT,
            "deployment target server must have the deploy role",
        ));
    }
    if server.host_key_confirmed == 0 || server.host_key_fingerprint.trim().is_empty() {
        return Err(api_error::response(
            StatusCode::CONFLICT,
            "host key fingerprint must be confirmed before deployment",
        ));
    }
    let options = enrollment::options(store, &server)
        .await
        .map_err(deployment_error)?;
    let session = NodeSession::connect_deployment(options)
        .await
        .map_err(|_| {
            api_error::with(
                StatusCode::BAD_GATEWAY,
                "deployment_target_unavailable",
                json!({"status":"offline"}),
            )
        })?;
    Ok((deployment, server, session, access))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct ExecuteDeploymentRequest {
    plan: jewel_node::DeploymentPlan,
    #[serde(default = "default_deployment_lease")]
    #[schema(minimum = 1, maximum = 86400, default = 300)]
    lease_seconds: u64,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct GenerateDeploymentPlanRequest {
    #[serde(default)]
    config: Option<String>,
    #[serde(default)]
    plan_id: Option<String>,
}

fn deployment_step(config: DeployCommandConfig) -> DeployStep {
    DeployStep {
        id: config.id,
        command: config.command,
        environment: config.environment,
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct DeploymentPreview {
    deployment: jewel_store::DeploymentRecord<String>,
    plan: DeploymentPlan,
    require_approval: bool,
}

/// Generate a plan from inline configuration or the recorded Git revision.
#[utoipa::path(post,path="/api/v1/deployments/{id}/plan",tag="Deployments",request_body=GenerateDeploymentPlanRequest,
    responses((status=200,body=DeploymentPreview),(status=400),(status=404),(status=409),(status=413),(status=415),(status=422),(status=500)))]
async fn generate_deployment_plan(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<GenerateDeploymentPlanRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let Json(request) = deployment_json(body)?;
    let pin = store
        .deployment_access(session, &id)
        .await
        .map_err(deployment_error)?;
    let deployment = pin.deployment;
    let source = if request.config.is_none() {
        let task = store
            .task_for_run(&deployment.run_id)
            .await
            .map_err(deployment_error)?;
        let repo = browse_repository_path(&task.repository_owner, &task.repository_name)
            .map_err(IntoResponse::into_response)?;
        Some((repo, deployment.revision.clone()))
    } else {
        None
    };
    let result = tokio::task::spawn_blocking(move || {
        let config = match source {
            Some((repo, revision)) => {
                read_blob(&repo, &revision, ".jewel/jewel.yml", 256 * 1024).ok()?
            }
            None => request.config?,
        };
        parse_deployment_config(&config).ok()
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    if store
        .deployment_access(session, &id)
        .await
        .map_err(deployment_error)?
        .deployment
        != deployment
    {
        return Err(deployment_error(StoreError::Conflict));
    }
    let generated = result.ok_or_else(|| {
        deployment_error(StoreError::InvalidValue("deployment configuration".into()))
    })?;
    let plan_id = request
        .plan_id
        .unwrap_or_else(|| format!("deployment-{id}"));
    if !valid_manual_plan_id(&plan_id, &id) {
        return Err(deployment_error(StoreError::InvalidValue("plan_id".into())));
    };
    let plan = DeploymentPlan {
        plan_id,
        revision: deployment.revision.clone(),
        steps: generated.steps.into_iter().map(deployment_step).collect(),
        rollback_steps: generated
            .rollback_steps
            .into_iter()
            .map(deployment_step)
            .collect(),
        timeout_seconds: Some(generated.timeout_seconds),
        health_check: generated.health,
        rollback_health_check: generated.rollback_health,
    };
    if plan.uses_digest() {
        return Err(deployment_error(StoreError::InvalidValue(
            "managed release required".into(),
        )));
    }
    Ok(private_json(DeploymentPreview {
        deployment,
        plan,
        require_approval: generated.require_approval,
    }))
}

fn default_deployment_lease() -> u64 {
    300
}

async fn require_deployment_capabilities(
    session: &mut NodeSession,
    plan: &DeploymentPlan,
    git_build: bool,
    proxy_verify: bool,
) -> Result<serde_json::Value> {
    let capabilities = session
        .request_object(
            RpcRequest {
                id: 999,
                method: "node.info".into(),
                params: json!({}),
            },
            Duration::from_secs(30),
        )
        .await
        .context("node.info failed")?;
    check_deployment_capabilities(plan, &capabilities)?;
    anyhow::ensure!(
        capabilities["port_audit"] == 1,
        "upgrade jewel-node: port audit unavailable"
    );
    anyhow::ensure!(
        !proxy_verify || capabilities["proxy_verify"] == 1,
        "upgrade jewel-node: proxy verification unavailable"
    );
    anyhow::ensure!(
        !git_build || capabilities["git_build"] == 1,
        "upgrade jewel-node: git-build unavailable"
    );
    Ok(capabilities)
}

fn check_deployment_capabilities(
    plan: &DeploymentPlan,
    capabilities: &serde_json::Value,
) -> Result<()> {
    anyhow::ensure!(
        !plan.uses_digest()
            || (capabilities["compose_digest"] == 1
                && capabilities["deployment_policy"] == 1
                && capabilities["port_audit"] == 1),
        "upgrade jewel-node: Compose digest switching is required"
    );
    anyhow::ensure!(
        !plan.uses_compose() || capabilities["compose_preflight"] == 1,
        "upgrade jewel-node: Compose loopback preflight is required"
    );
    anyhow::ensure!(
        !plan.requires_policy() || capabilities["deployment_policy"] == 1,
        "upgrade jewel-node: deployment deadlines and health stability are required"
    );
    Ok(())
}

#[test]
fn legacy_target_cannot_silently_skip_rollback_stability_or_deadlines() {
    let mut plan: DeploymentPlan = serde_json::from_value(json!({
        "plan_id":"manual", "revision":"r", "steps":[],
        "rollback_health_check":{"kind":"tcp", "host":"localhost", "port":8080}
    }))
    .unwrap();
    let legacy = json!({"compose_preflight":1});
    check_deployment_capabilities(&plan, &legacy).unwrap();
    plan.timeout_seconds = Some(1800);
    assert!(check_deployment_capabilities(&plan, &legacy).is_err());
    plan.timeout_seconds = None;
    plan.rollback_health_check
        .as_mut()
        .unwrap()
        .consecutive_successes = 2;
    assert!(check_deployment_capabilities(&plan, &legacy).is_err());
    let current = json!({"deployment_policy":1});
    check_deployment_capabilities(&plan, &current).unwrap();
    plan.steps.push(DeployStep {
        id: "switch".into(),
        command: vec!["docker".into(), "compose".into(), "up".into()],
        environment: Default::default(),
    });
    assert!(check_deployment_capabilities(&plan, &current).is_err());
    check_deployment_capabilities(&plan, &json!({"deployment_policy":1,"compose_preflight":1}))
        .unwrap();
    plan.steps[0].command.resize(9, String::new());
    plan.steps[0].command[8] = "jewel-digest".into();
    let full =
        json!({"compose_digest":1,"compose_preflight":1,"deployment_policy":1,"port_audit":1});
    check_deployment_capabilities(&plan, &full).unwrap();
    for key in full.as_object().unwrap().keys() {
        let mut old = full.clone();
        old.as_object_mut().unwrap().remove(key);
        assert!(check_deployment_capabilities(&plan, &old).is_err());
        old[key] = json!(true);
        assert!(check_deployment_capabilities(&plan, &old).is_err());
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct DeploymentReceipt {
    deployment: jewel_store::DeploymentRecord<String>,
    node: jewel_node::DeploymentJournal,
}

fn journal_progress(node: &jewel_node::DeploymentJournal) -> Result<Option<&'static str>> {
    use jewel_node::PendingAction::{Rollback, VerifyRollback};
    anyhow::ensure!(
        node.next_step == node.completed_steps.len()
            && node.next_step <= 128
            && node.completed_rollback_steps.len() <= 128,
        "invalid step count"
    );
    let state = node.state.as_str();
    let error = node
        .last_error
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let phase = node.failure_phase.as_deref();
    let rollback = !node.completed_rollback_steps.is_empty();
    anyhow::ensure!(
        node.proxy_verified.is_none()
            || (state == "succeeded" && node.proxy_verified == Some(true)),
        "invalid proxy receipt"
    );
    if node.needs_inspection() {
        anyhow::ensure!(
            matches!(
                state,
                "interrupted" | "failed" | "lease_expired" | "cancelled"
            ) && node.lease_expires_at.is_none(),
            "invalid interruption"
        );
        return Ok(None);
    }
    anyhow::ensure!(
        if state == "running" {
            node.lease_expires_at.is_some_and(|t| t > 0)
        } else {
            node.lease_expires_at.is_none()
        },
        "inconsistent lease"
    );
    let rollback_action = matches!(node.pending_action, Some(Rollback(_) | VerifyRollback));
    let failed = error && matches!(phase, Some("deploy" | "verify"));
    match state {
        "running" | "cancelling"
            if !rollback_action && !rollback && phase.is_none() && node.last_error.is_none() =>
        {
            return Ok(Some("deploying"))
        }
        "rolling_back" if failed && (node.pending_action.is_none() || rollback_action) => {
            return Ok(Some("deploying"))
        }
        "verify_failed" if error => return Ok(Some("deploying")),
        _ => (),
    }
    anyhow::ensure!(node.pending_action.is_none(), "unfinished terminal journal");
    match state {
        "succeeded" if node.last_error.is_none() && phase.is_none() && !rollback => {
            Ok(Some("succeeded"))
        }
        "rolled_back" if rollback && failed => Ok(Some("rolled_back")),
        "rollback_failed" if failed => Ok(Some("failed")),
        "failed"
            if !rollback
                && (failed || (error && phase == Some("preflight") && node.next_step == 0)) =>
        {
            Ok(Some("failed"))
        }
        _ => anyhow::bail!("inconsistent deployment receipt"),
    }
}

#[test]
fn contradictory_journals_cannot_release_a_target() {
    let mut journal: jewel_node::DeploymentJournal = serde_json::from_value(json!({
        "deployment_id":"d", "revision":"r", "plan_id":"p", "state":"running",
        "lease_expires_at":90, "last_error":null, "next_step":0, "completed_steps":[]
    }))
    .unwrap();
    assert_eq!(journal_progress(&journal).unwrap(), Some("deploying"));
    journal.last_error = Some("deployment executor interrupted; verify target manually".into());
    assert!(journal_progress(&journal).is_err());
    journal.state = "failed".into();
    journal.lease_expires_at = None;
    assert_eq!(journal_progress(&journal).unwrap(), None);
    journal.last_error = Some("cancelled".into());
    assert!(journal_progress(&journal).is_err());
    journal.failure_phase = Some("deploy".into());
    assert_eq!(journal_progress(&journal).unwrap(), Some("failed"));
    journal.state = "rolled_back".into();
    assert!(journal_progress(&journal).is_err());
    journal.completed_rollback_steps.push("restore".into());
    assert_eq!(journal_progress(&journal).unwrap(), Some("rolled_back"));
    journal.pending_action = Some(jewel_node::PendingAction::VerifyRollback);
    assert!(journal_progress(&journal).is_err());
    journal.pending_action = None;
    journal.next_step = 1;
    assert!(journal_progress(&journal).is_err());
}

fn journal_state(
    pin: &DeploymentAccess,
    node: &jewel_node::DeploymentJournal,
) -> Result<Option<&'static str>> {
    anyhow::ensure!(
        node.deployment_id == pin.deployment.id
            && node.revision == pin.deployment.revision
            && pin.matches_plan(&node.plan_id),
        "journal identity mismatch"
    );
    let state = journal_progress(node)?;
    if pin.managed || state.is_none() {
        return Ok(None);
    }
    anyhow::ensure!(
        node.proxy_verified.is_none(),
        "unexpected manual proxy verification"
    );
    if pin.block_ports().is_some() && node.failure_phase.as_deref() != Some("preflight") {
        let has_rollback = !pin.matches_completed(&[], true);
        anyhow::ensure!(
            match node.state.as_str() {
                "failed" => !has_rollback,
                "rolling_back" | "rolled_back" | "rollback_failed" => has_rollback,
                _ => true,
            },
            "unexpected rollback outcome"
        );
    }
    if node.failure_phase.as_deref() == Some("verify") || node.state == "succeeded" {
        anyhow::ensure!(
            pin.matches_completed(&node.completed_steps, false),
            "incomplete forward steps"
        );
    }
    if node.state == "rolled_back" {
        anyhow::ensure!(
            pin.matches_completed(&node.completed_rollback_steps, true),
            "invalid rollback receipt"
        );
    }
    if node.state == "succeeded" {
        if let Some(block) = pin.block_ports() {
            anyhow::ensure!(
                node.port_audit
                    .as_ref()
                    .is_some_and(|a| a.block == block && (!block || a.clear())),
                "port audit missing or failed"
            );
        }
    }
    Ok(state)
}

async fn deployment_journal(
    pin: &DeploymentAccess,
    mut session: NodeSession,
    request: RpcRequest<serde_json::Value>,
    deadline: Duration,
) -> Result<(jewel_node::DeploymentJournal, Option<&'static str>), Response> {
    let reply = session.request_paced(request, deadline, None).await;
    let _ = timeout(Duration::from_secs(3), session.close()).await;
    let bad = || api_error::response(StatusCode::BAD_GATEWAY, "deployment_unconfirmed");
    let node = reply
        .ok()
        .filter(|r| r.error.is_none())
        .and_then(|r| r.result)
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(bad)?;
    let state = journal_state(pin, &node).map_err(|_| bad())?;
    Ok((node, state))
}

async fn deployment_rpc(
    store: &Store,
    token: &str,
    pin: &DeploymentAccess,
    session: NodeSession,
    request: RpcRequest<serde_json::Value>,
    deadline: Duration,
) -> Result<Response, Response> {
    let (node, state) = deployment_journal(pin, session, request, deadline).await?;
    let deployment = store
        .deployment_receipt(token, pin, state)
        .await
        .map_err(deployment_error)?;
    Ok(private_json(DeploymentReceipt { deployment, node }))
}

/// Claim once and submit a manual plan. On an ambiguous reply, inspect status, never replay.
#[utoipa::path(post,path="/api/v1/deployments/{id}/execute",tag="Deployments",request_body=ExecuteDeploymentRequest,
    responses((status=200,body=DeploymentReceipt),(status=400),(status=404),(status=409),(status=413),(status=415),(status=422),(status=500),(status=502)))]
async fn execute_deployment(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<ExecuteDeploymentRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Response> {
    let token = server_access::admin(&auth, &headers)?;
    let Json(request) = deployment_json(body)?;
    let pin = store
        .deployment_access(token, &id)
        .await
        .map_err(deployment_error)?;
    if pin.managed {
        return Err(deployment_error(StoreError::Conflict));
    }
    let block = config::get().deploy.block_exposed_ports;
    let request = DeployPlanRequest {
        deployment_id: id.clone(),
        port_policy: Some(jewel_node::PortPolicy {
            block,
            declared: vec![],
        }),
        plan: request.plan,
        lease_seconds: request.lease_seconds,
    };
    if request.plan.revision != pin.deployment.revision
        || request.plan.uses_digest()
        || !valid_manual_plan_id(&request.plan.plan_id, &id)
        || jewel_node::validate_deployment_plan(&request).is_err()
    {
        return Err(deployment_error(StoreError::InvalidValue(
            "deployment plan".into(),
        )));
    }
    if pin.deployment.state != "queued" {
        return Err(deployment_error(StoreError::Conflict));
    }
    let (deployment, _, mut session, _access) = deployment_node_session(&store, &id).await?;
    let claim = async {
        if deployment != pin.deployment
            || store
                .deployment_access(token, &id)
                .await
                .map_err(deployment_error)?
                != pin
        {
            return Err(deployment_error(StoreError::Conflict));
        }
        require_deployment_capabilities(&mut session, &request.plan, false, false)
            .await
            .and_then(|caps| {
                anyhow::ensure!(caps["manual_fence"] == 1, "manual inspection unsupported");
                Ok(())
            })
            .map_err(|_| {
                deployment_error(StoreError::InvalidTransition(
                    "deployment capabilities unavailable".into(),
                ))
            })?;
        let ids = |steps: &[DeployStep]| steps.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        store
            .claim_manual_deployment(
                token,
                &pin,
                &request.plan.plan_id,
                block,
                &ids(&request.plan.steps),
                &ids(&request.plan.rollback_steps),
            )
            .await
            .map_err(deployment_error)
    }
    .await;
    let claimed = match claim {
        Ok(pin) => pin,
        Err(error) => {
            let _ = timeout(Duration::from_secs(3), session.close()).await;
            return Err(error);
        }
    };
    let rpc = RpcRequest {
        id: 1,
        method: "deploy.plan".into(),
        params: json!(request),
    };
    let deadline = Duration::from_secs(request.plan.timeout_seconds.unwrap_or(1800) + 30);
    deployment_rpc(&store, token, &claimed, session, rpc, deadline).await
}

/// Read the node journal. Only manual deployments reconcile controller state here.
#[utoipa::path(post,path="/api/v1/deployments/{id}/status",tag="Deployments",
    responses((status=200,body=DeploymentReceipt),(status=400),(status=404),(status=409),(status=500),(status=502)))]
async fn deployment_node_status(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    deployment_node_control(
        &store,
        server_access::admin(&auth, &headers)?,
        id,
        DeploymentControl::Status,
        None,
    )
    .await
}

/// Request cancellation of an active manual deployment. Check the returned journal.
#[utoipa::path(post,path="/api/v1/deployments/{id}/cancel",tag="Deployments",
    responses((status=200,body=DeploymentReceipt),(status=400),(status=404),(status=409),(status=500),(status=502)))]
async fn cancel_deployment(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    deployment_node_control(
        &store,
        server_access::admin(&auth, &headers)?,
        id,
        DeploymentControl::Cancel,
        None,
    )
    .await
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct RenewDeploymentRequest {
    #[serde(default = "default_deployment_lease")]
    #[schema(minimum = 1, maximum = 86400, default = 300)]
    lease_seconds: u64,
}

/// Request renewal from a live executor. Renewal never extends the plan deadline.
#[utoipa::path(post,path="/api/v1/deployments/{id}/renew",tag="Deployments",request_body=RenewDeploymentRequest,
    responses((status=200,body=DeploymentReceipt),(status=400),(status=404),(status=409),(status=413),(status=415),(status=422),(status=500),(status=502)))]
async fn renew_deployment(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<RenewDeploymentRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Response> {
    let token = server_access::admin(&auth, &headers)?;
    let Json(request) = deployment_json(body)?;
    if !(1..=86400).contains(&request.lease_seconds) {
        return Err(deployment_error(StoreError::InvalidValue(
            "lease_seconds".into(),
        )));
    }
    deployment_node_control(
        &store,
        token,
        id,
        DeploymentControl::Renew,
        Some(request.lease_seconds),
    )
    .await
}

async fn authorized_control_session(
    store: &Store,
    token: &str,
    pin: &DeploymentAccess,
    action: DeploymentControl,
) -> Result<(NodeSession, tokio::sync::OwnedRwLockReadGuard<()>), Response> {
    let (_, _, session, guard) = deployment_node_session(store, &pin.deployment.id).await?;
    if let Err(e) = store.authorize_deployment_control(token, pin, action).await {
        let _ = timeout(Duration::from_secs(3), session.close()).await;
        return Err(deployment_error(e));
    }
    Ok((session, guard))
}

async fn deployment_node_control(
    store: &Store,
    token: &str,
    id: String,
    action: DeploymentControl,
    lease: Option<u64>,
) -> Result<Response, Response> {
    let pin = store
        .deployment_access(token, &id)
        .await
        .map_err(deployment_error)?;
    if action != DeploymentControl::Status
        && (pin.managed || !matches!(pin.deployment.state.as_str(), "deploying" | "verifying"))
    {
        return Err(deployment_error(StoreError::Conflict));
    }
    let method = match action {
        DeploymentControl::Status => "deploy.status",
        DeploymentControl::Cancel => "deploy.cancel",
        DeploymentControl::Renew => "deploy.renew",
        DeploymentControl::Inspect => return Err(deployment_error(StoreError::Conflict)),
    };
    let (session, _access) = authorized_control_session(store, token, &pin, action).await?;
    let params = match lease {
        Some(lease_seconds) => json!(DeployRenewRequest {
            deployment_id: id,
            lease_seconds
        }),
        None => json!(DeployIdRequest { deployment_id: id }),
    };
    deployment_rpc(
        store,
        token,
        &pin,
        session,
        RpcRequest {
            id: 1,
            method: method.into(),
            params,
        },
        Duration::from_secs(30),
    )
    .await
}

/// Update a manual record. Claimed plans require a node receipt or an explicit failure inspection.
#[utoipa::path(post,path="/api/v1/deployments/{id}/state",tag="Deployments",request_body=DeploymentStateRequest,
    responses((status=200,body=jewel_store::DeploymentRecord<String>),(status=400),(status=404),(status=409),(status=413),(status=415),(status=422),(status=500),(status=502)))]
async fn update_deployment_state(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    body: Result<Json<DeploymentStateRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, Response> {
    let token = server_access::admin(&auth, &headers)?;
    let Json(request) = deployment_json(body)?;
    let inspection = if request.inspected {
        let pin = store
            .deployment_access(token, &id)
            .await
            .map_err(deployment_error)?;
        let plan_id = request
            .plan_id
            .unwrap_or_else(|| format!("deployment-{id}"));
        if request.state != "failed"
            || pin.managed
            || pin.block_ports().is_none()
            || pin.deployment.state != "deploying"
            || !pin.matches_plan(&plan_id)
        {
            return Err(deployment_error(StoreError::Conflict));
        }
        let (session, _guard) =
            authorized_control_session(&store, token, &pin, DeploymentControl::Inspect).await?;
        // A detached or delayed plan must not take the target after we release it.
        let rpc = RpcRequest {
            id: 1,
            method: "deploy.fence_manual".into(),
            params: json!({"deployment_id":id,"revision":pin.deployment.revision,"plan_id":plan_id}),
        };
        let (journal, _) = deployment_journal(&pin, session, rpc, Duration::from_secs(30)).await?;
        if !journal.needs_inspection() {
            return Err(deployment_error(StoreError::Conflict));
        }
        Some(pin)
    } else {
        if request.plan_id.is_some() {
            return Err(deployment_error(StoreError::Conflict));
        }
        None
    };
    store
        .edit_manual_deployment(token, &id, &request.state, inspection.as_ref())
        .await
        .map(private_json)
        .map_err(deployment_error)
}

/// Read Run events in sequence order.
#[utoipa::path(get, path = "/api/v1/runs/{id}/events", tag = "Tasks", params(ReplayQuery),
    responses((status = 200, body = openapi::Items<jewel_store::RunEventRecord>), (status = 400), (status = 404)))]
async fn run_events_json(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Query(query): Query<ReplayQuery>,
) -> Result<impl IntoResponse, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(&auth, &headers)?)
        .map_err(store_error)?;
    let items = store
        .run_event_page(&id, query.after.unwrap_or(-1).max(-1), -1, &reader)
        .await
        .map_err(store_error)?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(openapi::Items { items }),
    ))
}

/// SSE: each data field is one RunEventRecord, with its sequence as id.
#[utoipa::path(get, path = "/api/v1/runs/{id}/events/stream", tag = "Tasks",
    params(ReplayQuery, ("Last-Event-ID" = Option<String>, Header, description = "Nonnegative sequence; nonempty values override after")),
    responses((status = 200, body = String, content_type = "text/event-stream"), (status = 400), (status = 404)))]
async fn run_events_stream(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    Query(query): Query<ReplayQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    replay_stream(store, ReplayLog::Run(id), query, &auth, &headers).await
}

enum ReplayLog {
    Run(String),
    Job(String),
}

impl ReplayLog {
    async fn page(
        &self,
        store: &Store,
        reader: &ReplayReader,
        after: i64,
        limit: i64,
    ) -> Result<Vec<(i64, Event)>, StoreError> {
        fn encode(sequence: i64, value: impl Serialize) -> Result<(i64, Event), StoreError> {
            Ok((
                sequence,
                Event::default()
                    .id(sequence.to_string())
                    .json_data(value)
                    .map_err(|_| StoreError::InvalidValue("event encoding".into()))?,
            ))
        }
        match self {
            Self::Run(id) => store
                .run_event_page(id, after, limit, reader)
                .await?
                .into_iter()
                .map(|row| encode(row.sequence, row))
                .collect(),
            Self::Job(id) => store
                .job_log_page(id, after, limit, reader)
                .await?
                .into_iter()
                .map(|row| encode(row.sequence, row))
                .collect(),
        }
    }
}

async fn replay_stream(
    store: Store,
    log: ReplayLog,
    query: ReplayQuery,
    auth: &server_access::Session,
    headers: &HeaderMap,
) -> Result<Response, Response> {
    let reader = ReplayReader::capture(server_access::optional_session(auth, headers)?)
        .map_err(store_error)?;
    // EventSource keeps the original URL on reconnect, so its cursor supersedes ?after=.
    let mut sequence = match headers.get("last-event-id") {
        Some(raw) if !raw.is_empty() => match raw.to_str().ok().and_then(|s| s.parse::<i64>().ok())
        {
            Some(id) if id >= 0 => id,
            _ => {
                return Err(store_error(StoreError::InvalidValue(
                    "Last-Event-ID".into(),
                )))
            }
        },
        _ => query.after.unwrap_or(-1).max(-1),
    };
    const PAGE: i64 = 16;
    // Authorize and read the first page before committing HTTP 200. Every
    // later page, including idle polls, takes a fresh authorization snapshot.
    let mut page = log
        .page(&store, &reader, sequence, PAGE)
        .await
        .map_err(store_error)?;
    let (sender, receiver) = mpsc::channel(16);
    tokio::spawn(async move {
        loop {
            let caught_up = page.len() < PAGE as usize;
            for (id, item) in page {
                if sender
                    .send(Ok::<_, std::convert::Infallible>(item))
                    .await
                    .is_err()
                {
                    return;
                }
                sequence = id;
            }
            if caught_up {
                tokio::select! {
                    _ = sender.closed() => return,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => (),
                }
            }
            page = match log.page(&store, &reader, sequence, PAGE).await {
                Ok(page) => page,
                Err(StoreError::Forbidden | StoreError::NotFound) => return,
                Err(error) => {
                    tracing::warn!(%error, "SSE replay interrupted");
                    return;
                }
            };
        }
    });
    // A buffering reverse proxy can hold the last partial buffer until the
    // next 15-second heartbeat even when the entire replay is already ready.
    let mut response = Sse::new(ReceiverStream::new(receiver))
        .keep_alive(KeepAlive::default())
        .into_response();
    let headers = response.headers_mut();
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store, no-transform"),
    );
    Ok(response)
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct TransitionRequest {
    state: RunState,
    #[serde(default)]
    message: String,
    /// Ignored legacy field. The authenticated identity supplies the audit actor.
    #[serde(rename = "actor")]
    _actor: Option<String>,
    /// Version shown to the caller. Legacy clients may omit it.
    #[serde(default, deserialize_with = "provided_run_version")]
    #[schema(value_type = i64, required = false, minimum = 0)]
    expected_version: Option<i64>,
}

fn provided_run_version<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let version = i64::deserialize(d)?;
    if version < 0 {
        return Err(serde::de::Error::custom("negative run version"));
    }
    Ok(Some(version))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct AcquireTakeoverRequest {
    holder: Option<String>,
    #[serde(default, deserialize_with = "jewel_store::TakeoverPreview::provided")]
    #[schema(value_type = jewel_store::TakeoverPreview, required = false)]
    expected: Option<jewel_store::TakeoverPreview>,
    #[serde(default = "default_takeover_lease")]
    #[schema(default = 1800, minimum = 1, maximum = 86400)]
    lease_seconds: u64,
}

#[derive(Serialize, utoipa::ToSchema)]
struct TakeoverDetail {
    #[schema(required = true)]
    takeover: Option<jewel_store::RunTakeoverRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<agents::workspace::WorkspaceInfo>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct TakeoverReceipt {
    takeover: jewel_store::RunTakeoverRecord,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct ReleaseTakeoverRequest {
    takeover_id: String,
    /// 1–2000 bytes after trimming. Visible in the Run timeline.
    reason: String,
}

fn takeover_error(error: StoreError) -> Response {
    if matches!(error, StoreError::Conflict) {
        return api_error::response(StatusCode::CONFLICT, "takeover_changed");
    }
    store_error(error)
}

/// Release this exact active lease without resuming. Human superadmin only.
#[utoipa::path(post, path = "/api/v1/runs/{id}/takeover/release", tag = "Tasks", request_body = ReleaseTakeoverRequest,
    responses((status = 200, body = TakeoverReceipt), (status = 400), (status = 409), (status = 413)))]
async fn release_run_takeover(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<ReleaseTakeoverRequest>,
) -> Result<Json<TakeoverReceipt>, Response> {
    let session = server_access::member_session(&auth, &headers)?;
    let takeover = store
        .force_release_takeover(&id, &request.takeover_id, &request.reason, session)
        .await
        .map_err(takeover_error)?;
    Ok(Json(TakeoverReceipt { takeover }))
}

fn default_takeover_lease() -> u64 {
    1800
}

/// Latest lease and, for its active holder only, the attached workspace.
#[utoipa::path(get, path = "/api/v1/runs/{id}/takeover", tag = "Tasks", responses((status = 200, body = TakeoverDetail), (status = 404)))]
async fn get_run_takeover(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Response> {
    let (takeover, attempt) = store
        .takeover_detail(&id, server_access::optional_session(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    let workspace =
        attempt.and_then(|attempt| agents::workspace::info(&takeover.as_ref()?.id, attempt));
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(TakeoverDetail {
            takeover,
            workspace,
        }),
    ))
}

/// Pause and acquire a human lease. Echo takeover_preview to bind a live checkout.
#[utoipa::path(post, path = "/api/v1/runs/{id}/takeover", tag = "Tasks", request_body = AcquireTakeoverRequest,
    responses((status = 201, body = TakeoverReceipt), (status = 400), (status = 409), (status = 413)))]
async fn acquire_run_takeover(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<AcquireTakeoverRequest>,
) -> Result<impl IntoResponse, Response> {
    let takeover = store
        .request_takeover(
            &id,
            server_access::member_session(&auth, &headers)?,
            request.holder.as_deref(),
            request.lease_seconds,
            request.expected.as_ref(),
        )
        .await
        .map_err(takeover_error)?;
    Ok((StatusCode::CREATED, Json(TakeoverReceipt { takeover })))
}

/// Return this exact lease as the original holder. A supplied commit_id is not a Git pin.
#[utoipa::path(post, path = "/api/v1/runs/{id}/takeover/return", tag = "Tasks", request_body = jewel_store::TakeoverReturn,
    responses((status = 200, body = TakeoverReceipt), (status = 400), (status = 409), (status = 413)))]
async fn return_run_takeover(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<jewel_store::TakeoverReturn>,
) -> Result<Json<TakeoverReceipt>, Response> {
    let takeover = store
        .request_return(
            &id,
            server_access::member_session(&auth, &headers)?,
            &request,
        )
        .await
        .map_err(takeover_error)?;
    Ok(Json(TakeoverReceipt { takeover }))
}

/// Change the run state. Resuming a paused review returns Reviewing.
#[utoipa::path(post, path = "/api/v1/runs/{id}/transition", tag = "Tasks", request_body = TransitionRequest,
    responses((status = 200, body = jewel_store::RunRecord), (status = 400), (status = 403), (status = 409), (status = 413)))]
async fn transition_run(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<TransitionRequest>,
) -> Result<Json<jewel_store::RunRecord>, Response> {
    store
        .request_transition(
            &id,
            request.state,
            &request.message,
            request.expected_version,
            server_access::optional_session(&auth, &headers)?,
        )
        .await
        .map(Json)
        .map_err(store_error)
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct WorkflowRequest {
    #[serde(default)]
    action: jewel_store::WorkflowAction,
    #[serde(default)]
    human_approved: bool,
    #[serde(default)]
    healthy: bool,
    #[serde(default, deserialize_with = "provided_run_version")]
    #[schema(value_type = i64, required = false, minimum = 0)]
    expected_version: Option<i64>,
}

/// Advance an unmanaged workflow by one step. Rollback completion includes the follow-up task.
#[utoipa::path(post, path = "/api/v1/runs/{id}/workflow", tag = "Tasks", request_body = WorkflowRequest,
    responses((status = 200, body = jewel_store::RunWorkflowReceipt), (status = 400), (status = 403), (status = 409), (status = 413)))]
async fn run_workflow(
    State(store): State<Store>,
    Path(id): Path<String>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<WorkflowRequest>,
) -> Result<Json<jewel_store::RunWorkflowReceipt>, Response> {
    store
        .request_workflow(
            &id,
            request.action,
            request.human_approved,
            request.healthy,
            request.expected_version,
            server_access::optional_session(&auth, &headers)?,
        )
        .await
        .map(Json)
        .map_err(store_error)
}

fn store_error(error: StoreError) -> Response {
    let status = match &error {
        StoreError::GatewayBudgetExceeded => StatusCode::TOO_MANY_REQUESTS,
        StoreError::GitStorageFull | StoreError::WorkflowArtifactQuotaExceeded => {
            StatusCode::INSUFFICIENT_STORAGE
        }
        StoreError::JobVersionRequired => StatusCode::PRECONDITION_REQUIRED,
        StoreError::PasswordBusy => {
            return login::limited(Duration::from_secs(1), "password_service_busy")
        }
        StoreError::Forbidden => StatusCode::FORBIDDEN,
        StoreError::NotFound => StatusCode::NOT_FOUND,
        StoreError::Conflict | StoreError::InvalidValue(_) => StatusCode::BAD_REQUEST,
        StoreError::InvalidTransition(_)
        | StoreError::RunChanged
        | StoreError::ServerNameTaken
        | StoreError::RebaseUnavailable
        | StoreError::PathApprovalRequired
        | StoreError::PullRequestChanged => StatusCode::CONFLICT,
        StoreError::MergeConflict(paths) => {
            return api_error::with(
                StatusCode::CONFLICT,
                "merge conflict",
                openapi::MergeConflict { paths: Some(paths) },
            );
        }
        StoreError::Database(_)
        | StoreError::CorruptRunState
        | StoreError::InvalidMasterKey
        | StoreError::Encryption => {
            return api_error::response(StatusCode::INTERNAL_SERVER_ERROR, "internal_server_error");
        }
    };
    api_error::response(status, &error.to_string())
}

// Only the public, account-independent shell can be revalidated. OAuth
// callbacks and other fallback URLs may carry sensitive query parameters.
async fn index(uri: axum::http::Uri, headers: HeaderMap) -> Response {
    if uri.path().starts_with("/api/v1/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(file) = WebAssets::get("index.html") else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let html = [(header::CONTENT_TYPE, "text/html; charset=utf-8")];
    if uri.path() != "/" || uri.query().is_some() {
        return (html, [(header::CACHE_CONTROL, "no-store")], file.data).into_response();
    }
    // A weak tag also identifies tower-http's gzip representation.
    let hash = format!("\"{}\"", hex::encode(file.metadata.sha256_hash()));
    let unchanged = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == hash);
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (html, file.data).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::ETAG, format!("W/{hash}").parse().unwrap());
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if unchanged {
        headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    response
}

async fn manifest() -> Response {
    match WebAssets::get("manifest.webmanifest") {
        Some(file) => (
            [(header::CONTENT_TYPE, "application/manifest+json")],
            file.data,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn service_worker() -> Response {
    match WebAssets::get("sw.js") {
        Some(file) => (
            [
                (header::CONTENT_TYPE, "text/javascript"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            file.data,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn logo() -> Response {
    match WebAssets::get("logo.svg") {
        Some(file) => (
            [
                (header::CONTENT_TYPE, "image/svg+xml"),
                (header::CACHE_CONTROL, "public, max-age=86400"),
            ],
            file.data,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn asset(Path(path): Path<String>) -> Response {
    match WebAssets::get(&format!("assets/{path}")) {
        Some(file) => {
            let mut response = Response::new(file.data.into());
            let content_type = if path.ends_with(".js") {
                "text/javascript"
            } else if path.ends_with(".css") {
                "text/css"
            } else if path.ends_with(".png") {
                "image/png"
            } else {
                "application/octet-stream"
            };
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            response
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn next_asset(Path(path): Path<String>) -> Response {
    match WebAssets::get(&format!("_next/{path}")) {
        Some(file) => {
            let mut response = Response::new(file.data.into());
            if path.starts_with("static/chunks/") {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                );
            }
            let content_type = if path.ends_with(".js") {
                "text/javascript"
            } else if path.ends_with(".css") {
                "text/css"
            } else if path.ends_with(".json") || path.ends_with(".map") {
                "application/json"
            } else {
                "application/octet-stream"
            };
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            response
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn data_path() -> PathBuf {
    config::get().data.dir.join("jewel.db")
}

fn ensure_data_dir() -> Result<()> {
    let database_path = data_path();
    if let Some(parent) = database_path.parent() {
        std::fs::create_dir_all(parent).context("create Jewel data directory")?;
    }
    Ok(())
}

fn http_bind() -> (&'static str, u16) {
    let http = &config::get().http;
    (&http.host, http.port)
}
