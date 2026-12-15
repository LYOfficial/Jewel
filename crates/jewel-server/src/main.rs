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
use jewel_actions::{
    build_job_plan, parse_deployment_config, parse_workflow, DeployCommandConfig, HealthCheckConfig,
};
use jewel_core::{
    mirror_clone_argv, redact_import_text, validate_import_repository_name, validate_import_source,
    ExternalProvider, RunState,
};
use jewel_git::{
    append_checkpoint, bare_repo_path, branch_head, branches, checkpoint_head, checkpoint_history,
    commit_files_cas, commit_history, create_branch_cas, diff_branches, init_bare_with_branch,
    list_tree, merge_bare_ref, read_blob, FileChange, GitError,
};
use jewel_node::{
    ArtifactGetChunkRequest, ArtifactPutChunkRequest, ArtifactRemoveRequest, DeployIdRequest,
    DeployPlanRequest, DeployRenewRequest, DeployStep, DeploymentPlan, DockerRpcParams,
    HealthCheck, RpcRequest,
};
use jewel_ssh::{NodeSession, SshConnectOptions, SshServer};
use jewel_store::{
    CreateArtifactInput, CreateDeploymentInput, CreateExternalIdentityInput, CreateImportItemInput,
    CreateImportJobInput, CreateIssueCommentInput, CreateIssueInput, CreateJobInput,
    CreateModelProfileInput, CreateOrganizationInput, CreatePullRequestInput, CreateReviewInput,
    CreateServerInput, CreateTaskInput, CreateUserInput, MasterKey, Store, StoreError,
    UpdateIssueInput,
};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    net::TcpListener,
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
use tower_http::{cors::CorsLayer, trace::TraceLayer};

mod adaptation;
mod agents;
mod checkpoints;
mod merge_pool;
mod model_probe;
mod model_wire;
mod proxy;
mod relay;
mod releases;
mod reviewer;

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
    Migrate,
    Doctor,
    GenMasterKey,
    Backup {
        #[arg(long)]
        output: PathBuf,
    },
    Restore {
        #[arg(long)]
        input: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    match Cli::parse().command {
        Command::GenMasterKey => println!("{}", MasterKey::generate().to_base64()),
        Command::Doctor => doctor().await?,
        Command::Migrate => {
            ensure_data_dir()?;
            Store::connect(data_path())
                .await
                .context("connect database")?;
            println!("database migrations are ready");
        }
        Command::Backup { output } => backup(&output).await?,
        Command::Restore { input } => restore(&input).await?,
        Command::Serve => serve().await?,
    }
    Ok(())
}

async fn serve() -> Result<()> {
    let relay_rate = relay::configured_rate()?;
    ensure_data_dir()?;
    let store = Store::connect(data_path())
        .await
        .context("connect database")?;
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
    let proxy = proxy::start(&store).await?;
    let app = Router::new()
        .route("/api/v1/proxy", get(proxy::list).post(proxy::create))
        .route("/api/v1/proxy/{host}", post(proxy::change))
        .route("/api/v1/deployments/{id}/expose", get(proxy::proposals))
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/readyz", get(|| async { Json(json!({"status":"ready"})) }))
        .route("/metrics", get(metrics))
        .route("/manifest.webmanifest", get(manifest))
        .route("/sw.js", get(service_worker))
        .route("/logo.svg", get(logo))
        .route(
            "/api/v1/status",
            get(|| async {
                Json(json!({
                    "name": "Jewel",
                    "version": env!("CARGO_PKG_VERSION"),
                    "status": "early-development"
                }))
            }),
        )
        .route("/api/v1/auth/status", get(auth_status))
        .route("/api/v1/auth/me", get(auth_me))
        .route("/api/v1/auth/login", post(auth_login))
        .route("/api/v1/auth/change-password", post(auth_change_password))
        .route("/api/v1/audit", post(audit))
        .route("/api/v1/users", get(list_users).post(create_user))
        .route(
            "/api/v1/external-identities",
            get(list_external_identities).post(create_external_identity),
        )
        .route(
            "/api/v1/import-jobs",
            get(list_import_jobs).post(create_import_job),
        )
        .route(
            "/api/v1/import-jobs/{id}",
            get(get_import_job).post(update_import_job),
        )
        .route(
            "/api/v1/import-jobs/{id}/items",
            get(list_import_items).post(create_import_item),
        )
        .route(
            "/api/v1/import-jobs/{id}/items/{item_id}/run",
            post(run_import_item),
        )
        .route(
            "/api/v1/organizations",
            get(list_organizations).post(create_organization),
        )
        .route(
            "/api/v1/repositories",
            get(list_repositories).post(create_repository),
        )
        .route(
            "/api/v1/repositories/{owner}/{repo}/tree",
            get(repository_tree),
        )
        .route(
            "/api/v1/repositories/{owner}/{repo}/blob",
            get(repository_blob),
        )
        .route(
            "/api/v1/repositories/{owner}/{repo}/commits",
            get(repository_commits),
        )
        .route(
            "/api/v1/repositories/{owner}/{repo}/branches",
            get(repository_branches).post(repository_branch),
        )
        .route(
            "/api/v1/repositories/{owner}/{repo}/commit",
            post(repository_commit),
        )
        .route("/api/v1/tasks", get(list_tasks).post(create_task))
        .route(
            "/api/v1/repositories/{owner}/{repo}/issues",
            get(list_issues).post(create_issue),
        )
        .route("/api/v1/issues/{id}", get(get_issue).patch(update_issue))
        .route(
            "/api/v1/issues/{id}/comments",
            get(list_issue_comments).post(create_issue_comment),
        )
        .route(
            "/api/v1/pull-requests",
            get(list_pull_requests).post(create_pull_request),
        )
        .route("/api/v1/pull-requests/{id}", get(get_pull_request))
        .route("/api/v1/pull-requests/{id}/diff", get(pull_request_diff))
        .route(
            "/api/v1/pull-requests/{id}/reviews",
            get(list_reviews).post(create_review),
        )
        .route("/api/v1/pull-requests/{id}/merge", post(merge_pull_request))
        .route(
            "/api/v1/pull-requests/{id}/merge-pool",
            get(merge_pool::status),
        )
        .route(
            "/api/v1/runs/{id}/auto-merge",
            get(merge_pool::configuration).post(merge_pool::confirm),
        )
        .route("/api/v1/tasks/{id}", get(get_task))
        .route("/api/v1/tasks/{id}/runs", post(create_run))
        .route("/api/v1/runs", get(list_runs))
        .route("/api/v1/runs/{id}", get(get_run))
        .route("/api/v1/runs/{id}/dispatch", post(agents::dispatch))
        .route("/api/v1/runs/{id}/models", get(run_models))
        .route("/api/v1/runs/{id}/children", get(run_children))
        .route(
            "/api/v1/runs/{id}/release",
            get(releases::get).post(releases::bind),
        )
        .route("/api/v1/runs/{id}/events", get(run_events_json))
        .route("/api/v1/runs/{id}/events/stream", get(run_events_stream))
        .route("/api/v1/runs/{id}/checkpoints", post(checkpoints::append))
        .route(
            "/api/v1/runs/{id}/checkpoints/{commit}",
            get(checkpoints::replay),
        )
        .route(
            "/api/v1/runs/{id}/checkpoints/history",
            get(list_run_checkpoints),
        )
        .route("/api/v1/runs/{id}/transition", post(transition_run))
        .route(
            "/api/v1/runs/{id}/takeover",
            get(get_run_takeover).post(acquire_run_takeover),
        )
        .route(
            "/api/v1/runs/{id}/takeover/return",
            post(return_run_takeover),
        )
        .route("/api/v1/runs/{id}/workflow", post(run_workflow))
        .route(
            "/api/v1/runs/{id}/jobs",
            get(list_run_jobs).post(create_run_jobs),
        )
        .route("/api/v1/jobs/{id}", get(get_job))
        .route("/api/v1/jobs/{id}/logs", get(get_job_logs))
        .route("/api/v1/jobs/{id}/logs/stream", get(job_logs_stream))
        .route("/api/v1/jobs/{id}/state", post(update_job_state))
        .route("/api/v1/jobs/{id}/cancel", post(cancel_job))
        .route("/api/v1/jobs/{id}/retry", post(retry_job))
        .route(
            "/api/v1/jobs/{id}/artifacts",
            get(list_job_artifacts).post(upload_job_artifact),
        )
        .route(
            "/api/v1/jobs/{id}/artifacts/{digest}",
            get(download_job_artifact),
        )
        .route("/api/v1/jobs/{id}/execute", post(execute_job))
        .route("/api/v1/servers", get(list_servers).post(create_server))
        .route("/api/v1/servers/{id}/probe", post(probe_server))
        .route("/api/v1/servers/{id}/docker", post(server_docker))
        .route("/api/v1/models", get(list_models).post(create_model))
        .route(
            "/api/v1/repositories/{owner}/{repo}/models",
            get(repository_models).put(set_repository_models),
        )
        .route(
            "/api/v1/models/{id}/adapt",
            get(adaptation::plan).post(adaptation::start),
        )
        .route(
            "/api/v1/models/{id}/adapt/{report}/cancel",
            post(adaptation::cancel),
        )
        .route(
            "/api/v1/models/{id}/harness",
            axum::routing::put(adaptation::choose),
        )
        .route("/api/v1/models/{id}/probe", post(model_probe::probe))
        .route("/api/v1/models/{id}/tokens", post(issue_model_token))
        .route(
            "/api/v1/models/{id}/tokens/{token_id}/revoke",
            post(revoke_model_token),
        )
        .route("/api/v1/models/{id}/chat", post(model_chat))
        .route("/api/v1/models/{id}/usage", get(model_usage))
        .route(
            "/api/v1/models/{id}/adaptation-reports",
            get(list_adaptation_reports),
        )
        .route(
            "/api/v1/deployments",
            get(list_deployments).post(create_deployment),
        )
        .route(
            "/api/v1/deployments/{id}/state",
            post(update_deployment_state),
        )
        .route("/api/v1/deployments/{id}/execute", post(execute_deployment))
        .route(
            "/api/v1/deployments/{id}/plan",
            post(generate_deployment_plan),
        )
        .route(
            "/api/v1/deployments/{id}/status",
            post(deployment_node_status),
        )
        .route("/api/v1/deployments/{id}/cancel", post(cancel_deployment))
        .route("/api/v1/deployments/{id}/renew", post(renew_deployment))
        .route("/git/{*path}", any(git_dispatch))
        .route("/_next/{*path}", get(next_asset))
        .route("/assets/{*path}", get(asset))
        .fallback(get(index))
        .layer(axum::Extension(proxy))
        .layer(CorsLayer::new())
        .layer(TraceLayer::new_for_http())
        .layer(tower_http::limit::RequestBodyLimitLayer::new(
            2 * 1024 * 1024,
        ))
        .layer(axum::middleware::from_fn(security_headers))
        .layer(axum::middleware::from_fn_with_state(
            store.clone(),
            require_api_token,
        ))
        .with_state(store.clone());
    let scheduler_store = store.clone();
    tokio::spawn(async move { job_scheduler(scheduler_store).await });
    tokio::spawn(releases::scheduler(store.clone(), relay_rate));
    tokio::spawn(agents::scheduler(store.clone()));
    tokio::spawn(adaptation::cleanup(store.clone()));
    tokio::spawn(reviewer::scheduler(store.clone()));
    tokio::spawn(merge_pool::scheduler(store.clone()));
    let host = std::env::var("JEWEL_HTTP_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port: u16 = std::env::var("JEWEL_HTTP_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let listener = TokioListener::bind((host.as_str(), port))
        .await
        .context("bind HTTP listener")?;
    tracing::info!(port, "Jewel HTTP server started");
    axum::serve(listener, app).await.context("serve HTTP")?;
    Ok(())
}

async fn require_api_token(
    State(store): State<Store>,
    request: Request<Body>,
    next: axum::middleware::Next,
) -> Response {
    let protected =
        request.uri().path().starts_with("/api/") || request.uri().path().starts_with("/git/");
    if protected {
        if matches!(
            request.uri().path(),
            "/api/v1/auth/status" | "/api/v1/auth/login"
        ) {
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
                        let repository = repository.trim_end_matches(".git");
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
                && request.uri().path() != "/api/v1/auth/change-password"
            {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "password change required" })),
                )
                    .into_response();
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
                    [(header::WWW_AUTHENTICATE, "Bearer")],
                    Json(json!({ "error": "authentication required" })),
                )
                    .into_response();
            }
            // A deployment account may control a local Engine. Enrolling that host
            // as a worker or submitting a raw plan must require the same authority.
            let path = request.uri().path();
            if request.method() == axum::http::Method::POST
                && ["/api/v1/servers", "/api/v1/deployments"]
                    .iter()
                    .any(|base| {
                        path == *base
                            || path
                                .strip_prefix(base)
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
                && !session_auth.as_ref().is_some_and(|auth| auth.is_superadmin)
            {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error":"需要超级管理员登录"})),
                )
                    .into_response();
            }
        }
    }
    next.run(request).await
}

async fn security_headers(request: Request<Body>, next: axum::middleware::Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'",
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

#[derive(Debug, Deserialize)]
struct AuthLoginRequest {
    username: String,
    password: String,
}

#[derive(Debug, Deserialize)]
struct AuthChangePasswordRequest {
    username: String,
    password: String,
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

async fn auth_status(State(store): State<Store>) -> impl IntoResponse {
    match store.users().await {
        Ok(users) => Json(json!({
            "setup_required": users.is_empty(),
            "login_available": true
        }))
        .into_response(),
        Err(error) => store_error(error),
    }
}

async fn auth_me(State(store): State<Store>, headers: HeaderMap) -> Response {
    match store
        .session_auth_user(bearer_token(&headers).unwrap_or_default())
        .await
    {
        Ok(identity) => Json(json!({"identity":identity})).into_response(),
        Err(error) => store_error(error),
    }
}

async fn auth_login(
    State(store): State<Store>,
    Json(request): Json<AuthLoginRequest>,
) -> impl IntoResponse {
    let user = match store
        .authenticate_user(&request.username, &request.password)
        .await
    {
        Ok(user) => user,
        Err(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "invalid credentials"})),
            )
                .into_response()
        }
    };
    let token = match store.create_session(&user.user.id).await {
        Ok(token) => token,
        Err(error) => return store_error(error),
    };
    (
        StatusCode::OK,
        Json(json!({
            "token": token,
            "user": user.user,
            "is_superadmin": user.is_superadmin,
            "must_change_password": user.must_change_password
        })),
    )
        .into_response()
}

async fn auth_change_password(
    State(store): State<Store>,
    headers: HeaderMap,
    Json(request): Json<AuthChangePasswordRequest>,
) -> impl IntoResponse {
    let token = match bearer_token(&headers) {
        Some(token) => token,
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "session token required"})),
            )
                .into_response()
        }
    };
    let user = match store.session_user(token).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "session expired"})),
            )
                .into_response()
        }
        Err(error) => return store_error(error),
    };
    match store
        .update_credentials(&user.id, &request.username, &request.password)
        .await
    {
        Ok(user) => (
            StatusCode::OK,
            Json(json!({"user": user, "must_change_password": false})),
        )
            .into_response(),
        Err(StoreError::Conflict) => (
            StatusCode::CONFLICT,
            Json(json!({"error": "username already exists"})),
        )
            .into_response(),
        Err(error) => store_error(error),
    }
}

async fn metrics(State(store): State<Store>) -> Response {
    let Ok((runs, jobs, deployments)) = store.activity_counts().await else {
        return (StatusCode::SERVICE_UNAVAILABLE, "jewel_up 0\n").into_response();
    };
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4"),
        )],
        format!(
            "# TYPE jewel_up gauge\njewel_up 1\n\
             # TYPE jewel_runs_total counter\njewel_runs_total {runs}\n\
             # TYPE jewel_jobs_total counter\njewel_jobs_total {jobs}\n\
             # TYPE jewel_deployments_total counter\njewel_deployments_total {deployments}\n"
        ),
    )
        .into_response()
}

async fn audit(
    axum::extract::State(store): axum::extract::State<Store>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    match store.append_audit(&body.to_string()).await {
        Ok(()) => (StatusCode::ACCEPTED, Json(json!({"accepted":true}))),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"accepted":false})),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct CreateUserRequest {
    username: String,
    display_name: String,
    #[serde(default = "default_user_kind")]
    kind: String,
}

fn default_user_kind() -> String {
    "human".into()
}

async fn list_users(State(store): State<Store>) -> impl IntoResponse {
    match store.users().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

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
            Ok(item) => (StatusCode::OK, Json(item)).into_response(),
            Err(error) => store_error(error),
        },
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct CreateExternalIdentityRequest {
    user_id: String,
    provider: String,
    provider_user_id: String,
    login: String,
    #[serde(default)]
    verified_emails: Vec<String>,
}

async fn list_external_identities(State(store): State<Store>) -> impl IntoResponse {
    match store.external_identities().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_external_identity(
    State(store): State<Store>,
    Json(request): Json<CreateExternalIdentityRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    let verified_emails = match serde_json::to_string(&request.verified_emails) {
        Ok(value) => value,
        Err(error) => return store_error(StoreError::InvalidValue(error.to_string())),
    };
    match store
        .create_external_identity(
            &id,
            &CreateExternalIdentityInput {
                user_id: &request.user_id,
                provider: &request.provider,
                provider_user_id: &request.provider_user_id,
                login: &request.login,
                verified_emails: &verified_emails,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct CreateImportJobRequest {
    user_id: String,
    provider: String,
}

async fn list_import_jobs(State(store): State<Store>) -> impl IntoResponse {
    match store.import_jobs().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_import_job(
    State(store): State<Store>,
    Json(request): Json<CreateImportJobRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_import_job(
            &id,
            &CreateImportJobInput {
                user_id: &request.user_id,
                provider: &request.provider,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn get_import_job(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.import_job(&id).await {
        Ok(item) => (StatusCode::OK, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct UpdateImportJobRequest {
    state: String,
    #[serde(default)]
    cursor: Option<String>,
}

async fn update_import_job(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<UpdateImportJobRequest>,
) -> impl IntoResponse {
    match store
        .update_import_job_state(&id, &request.state, request.cursor.as_deref())
        .await
    {
        Ok(item) => (StatusCode::OK, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn list_import_items(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store.import_items(&id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct CreateImportItemRequest {
    source_url: String,
    target_owner: String,
    target_name: String,
}

async fn create_import_item(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<CreateImportItemRequest>,
) -> impl IntoResponse {
    let job = match store.import_job(&id).await {
        Ok(job) => job,
        Err(error) => return store_error(error),
    };
    let provider = match job.provider.as_str() {
        "github" => ExternalProvider::Github,
        "gitee" => ExternalProvider::Gitee,
        _ => return store_error(StoreError::InvalidValue("import provider".into())),
    };
    if let Err(error) = validate_import_source(provider, &request.source_url) {
        return store_error(StoreError::InvalidValue(error.to_string()));
    }
    if let Err(error) = validate_import_repository_name(&request.target_name) {
        return store_error(StoreError::InvalidValue(error.to_string()));
    }
    let item_id = uuid::Uuid::now_v7().to_string();
    match store
        .create_import_item(
            &item_id,
            &CreateImportItemInput {
                job_id: &id,
                source_url: &request.source_url,
                target_owner: &request.target_owner,
                target_name: &request.target_name,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn run_import_item(
    State(store): State<Store>,
    Path((job_id, item_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let job = match store.import_job(&job_id).await {
        Ok(job) => job,
        Err(error) => return store_error(error),
    };
    let item = match store.import_item(&item_id).await {
        Ok(item) if item.job_id == job.id => item,
        Ok(_) => return store_error(StoreError::NotFound),
        Err(error) => return store_error(error),
    };
    let provider = match job.provider.as_str() {
        "github" => ExternalProvider::Github,
        "gitee" => ExternalProvider::Gitee,
        _ => return store_error(StoreError::InvalidValue("import provider".into())),
    };
    if let Err(error) = validate_import_source(provider, &item.source_url) {
        return store_error(StoreError::InvalidValue(error.to_string()));
    }
    let data_dir = data_path()
        .parent()
        .unwrap_or_else(|| FsPath::new("data"))
        .join("imports")
        .join(&job.id)
        .join(&item.target_owner);
    if let Err(error) = std::fs::create_dir_all(&data_dir) {
        return store_error(StoreError::InvalidValue(error.to_string()));
    }
    if let Err(error) = store
        .update_import_item_state(&item.id, "running", None)
        .await
    {
        return store_error(error);
    }
    if let Err(error) = store
        .update_import_job_state(&job.id, "running", Some(&item.id))
        .await
    {
        return store_error(error);
    }
    let argv = match mirror_clone_argv(provider, &item.source_url, &item.target_name) {
        Ok(argv) => argv,
        Err(error) => {
            let _ = store
                .update_import_item_state(&item.id, "failed", Some(&error.to_string()))
                .await;
            return store_error(StoreError::InvalidValue(error.to_string()));
        }
    };
    let output = timeout(
        Duration::from_secs(600),
        TokioCommand::new(&argv[0])
            .args(&argv[1..])
            .current_dir(&data_dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    match output {
        Ok(Ok(output)) if output.status.success() => {
            let item = match store
                .update_import_item_state(&item.id, "succeeded", None)
                .await
            {
                Ok(item) => item,
                Err(error) => return store_error(error),
            };
            let _ = store
                .update_import_job_state(&job.id, "succeeded", Some(&item.id))
                .await;
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let target_path = data_dir.join(&item.target_name);
            (
                StatusCode::OK,
                Json(json!({
                    "item": item,
                    "path": target_path,
                    "stdout": redact_import_text(&stdout, &[]),
                    "stderr": redact_import_text(&stderr, &[]),
                })),
            )
                .into_response()
        }
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let message = redact_import_text(&stderr, &[]);
            let _ = store
                .update_import_item_state(&item.id, "failed", Some(&message))
                .await;
            let _ = store
                .update_import_job_state(&job.id, "failed", Some(&item.id))
                .await;
            store_error(StoreError::InvalidValue("git mirror clone failed".into()))
        }
        Ok(Err(error)) => {
            let message = error.to_string();
            let _ = store
                .update_import_item_state(&item.id, "failed", Some(&message))
                .await;
            let _ = store
                .update_import_job_state(&job.id, "failed", Some(&item.id))
                .await;
            store_error(StoreError::InvalidValue(
                "git mirror clone could not start".into(),
            ))
        }
        Err(_) => {
            let _ = store
                .update_import_item_state(&item.id, "failed", Some("clone timeout"))
                .await;
            let _ = store
                .update_import_job_state(&job.id, "failed", Some(&item.id))
                .await;
            store_error(StoreError::InvalidValue(
                "git mirror clone timed out".into(),
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
struct CreateOrganizationRequest {
    name: String,
    slug: String,
}

async fn list_organizations(State(store): State<Store>) -> impl IntoResponse {
    match store.organizations().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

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
    let path = match git_http_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return git_error(status),
    };
    advertise_git(path, service, headers).await
}

async fn advertise_git(path: PathBuf, service: &str, headers: HeaderMap) -> Response {
    let command = if service == "git-upload-pack" {
        "upload-pack"
    } else {
        "receive-pack"
    };
    let mut process = TokioCommand::new("git");
    process
        .args([
            "-c",
            "transfer.hideRefs=refs/jewel/",
            command,
            "--stateless-rpc",
            "--advertise-refs",
            "--",
        ])
        .arg(path)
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

async fn git_dispatch(Path(path): Path<String>, request: Request<Body>) -> Response {
    let mut parts = path.split('/');
    let owner = match parts.next() {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => return git_error(StatusCode::NOT_FOUND),
    };
    let repo = match parts.next() {
        Some(value) if !value.is_empty() => value.trim_end_matches(".git").to_owned(),
        _ => return git_error(StatusCode::NOT_FOUND),
    };
    let action = match (parts.next(), parts.next(), parts.next()) {
        (Some("info"), Some("refs"), None) => "info/refs",
        (Some("git-upload-pack"), None, None) => "git-upload-pack",
        (Some("git-receive-pack"), None, None) => "git-receive-pack",
        _ => return git_error(StatusCode::NOT_FOUND),
    };
    let (request_parts, body) = request.into_parts();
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
    if action == "git-upload-pack" && request_parts.method == axum::http::Method::POST {
        return git_rpc(owner, repo, "upload-pack", request_parts.headers, body).await;
    }
    if action == "git-receive-pack" && request_parts.method == axum::http::Method::POST {
        return git_rpc(owner, repo, "receive-pack", request_parts.headers, body).await;
    }
    git_error(StatusCode::METHOD_NOT_ALLOWED)
}

async fn git_rpc(
    owner: String,
    repo: String,
    command: &str,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let path = match git_http_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => return git_error(status),
    };
    git_rpc_at(path, command, headers, body).await
}

async fn git_rpc_at(path: PathBuf, command: &str, headers: HeaderMap, body: Body) -> Response {
    let payload = match to_bytes(body, 64 * 1024 * 1024).await {
        Ok(payload) => payload,
        Err(_) => return git_error(StatusCode::PAYLOAD_TOO_LARGE),
    };
    let mut process = TokioCommand::new("git");
    process
        .args([
            "-c",
            "transfer.hideRefs=refs/jewel/",
            command,
            "--stateless-rpc",
            "--",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(protocol) = headers
        .get("git-protocol")
        .and_then(|value| value.to_str().ok())
    {
        process.env("GIT_PROTOCOL", protocol);
    }
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(_) => return git_error(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let mut stdin = child.stdin.take().expect("piped git input");
    let exchange = async move {
        let send = async move { stdin.write_all(&payload).await };
        let (_, output) = tokio::try_join!(send, child.wait_with_output())?;
        Ok::<_, std::io::Error>(output)
    };
    match timeout(Duration::from_secs(120), exchange).await {
        Ok(Ok(output)) if output.status.success() => {
            let content_type =
                HeaderValue::from_str(&format!("application/x-git-{command}-result"))
                    .expect("static git result content type");
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, content_type)],
                output.stdout,
            )
                .into_response()
        }
        _ => git_error(StatusCode::BAD_REQUEST),
    }
}

fn git_http_path(owner: &str, repo: &str) -> Result<PathBuf, StatusCode> {
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let database_path = data_path();
    let data_dir = database_path
        .parent()
        .unwrap_or_else(|| FsPath::new("data"));
    let path = bare_repo_path(data_dir, owner, repo).map_err(|_| StatusCode::BAD_REQUEST)?;
    if path.is_dir() {
        Ok(path)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

fn git_error(status: StatusCode) -> Response {
    (
        status,
        Json(json!({ "error": "git transport request failed" })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct CreateRepositoryRequest {
    owner: String,
    name: String,
    #[serde(default = "default_branch")]
    default_branch: String,
    #[serde(default = "default_visibility")]
    visibility: String,
}

#[derive(Debug, Deserialize)]
struct CreateIssueRequest {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default = "default_issue_author")]
    author: String,
}

#[derive(Debug, Deserialize)]
struct UpdateIssueRequest {
    title: String,
    #[serde(default)]
    body: String,
    state: String,
}

#[derive(Debug, Deserialize)]
struct CreateIssueCommentRequest {
    body: String,
    #[serde(default = "default_issue_author")]
    author: String,
}

fn default_issue_author() -> String {
    "web-user".into()
}

fn default_branch() -> String {
    "main".into()
}
fn default_visibility() -> String {
    "private".into()
}

#[derive(Debug, Serialize)]
struct RepositoryResponse {
    repository: jewel_store::RepositoryRecord,
}

#[derive(Debug, Deserialize)]
struct GitBrowseQuery {
    #[serde(default = "default_branch")]
    ref_name: String,
    #[serde(default)]
    path: String,
    #[serde(default = "default_history_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
struct RepositoryCommitRequest {
    branch: String,
    expected_head: String,
    message: String,
    #[serde(default = "default_issue_author")]
    author: String,
    #[serde(default)]
    author_email: String,
    changes: Vec<RepositoryFileChange>,
}

#[derive(Debug, Deserialize)]
struct RepositoryFileChange {
    path: String,
    content: Option<String>,
    #[serde(default)]
    previous_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RepositoryBranchRequest {
    name: String,
    #[serde(default = "default_branch")]
    from_branch: String,
}

fn default_history_limit() -> usize {
    20
}

fn browse_repository_path(owner: &str, repo: &str) -> Result<PathBuf, StatusCode> {
    let database_path = data_path();
    let data_dir = database_path
        .parent()
        .unwrap_or_else(|| FsPath::new("data"));
    let path = bare_repo_path(data_dir, owner, repo).map_err(|_| StatusCode::BAD_REQUEST)?;
    if path.is_dir() {
        Ok(path)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

async fn repository_tree(
    Path((owner, repo)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<GitBrowseQuery>,
) -> impl IntoResponse {
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => {
            return (status, Json(json!({"error":"repository not found"}))).into_response()
        }
    };
    match list_tree(&path, &query.ref_name, &query.path) {
        Ok(items) => (
            StatusCode::OK,
            Json(json!({"items": items, "ref": query.ref_name, "path": query.path})),
        )
            .into_response(),
        Err(GitError::NotFound) if query.path.is_empty() && branches(&path).is_ok_and(|items| items.is_empty()) => (
            StatusCode::OK,
            Json(json!({"items": [], "ref": query.ref_name, "path": query.path, "empty_repository": true})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn repository_blob(
    Path((owner, repo)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<GitBrowseQuery>,
) -> impl IntoResponse {
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => {
            return (status, Json(json!({"error":"repository not found"}))).into_response()
        }
    };
    match read_blob(&path, &query.ref_name, &query.path, 1024 * 1024) {
        Ok(content) => (
            StatusCode::OK,
            Json(json!({"content": content, "ref": query.ref_name, "path": query.path})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn repository_commits(
    Path((owner, repo)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<GitBrowseQuery>,
) -> impl IntoResponse {
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => {
            return (status, Json(json!({"error":"repository not found"}))).into_response()
        }
    };
    match commit_history(&path, &query.ref_name, &query.path, query.limit) {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn repository_branches(Path((owner, repo)): Path<(String, String)>) -> impl IntoResponse {
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => {
            return (status, Json(json!({"error":"repository not found"}))).into_response()
        }
    };
    match branches(&path) {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn repository_branch(
    Path((owner, repo)): Path<(String, String)>,
    Json(request): Json<RepositoryBranchRequest>,
) -> impl IntoResponse {
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => {
            return (status, Json(json!({"error":"repository not found"}))).into_response()
        }
    };
    match create_branch_cas(
        &path,
        &request.name,
        &format!("refs/heads/{}", request.from_branch),
    ) {
        Ok(branch) => (StatusCode::CREATED, Json(branch)).into_response(),
        Err(error) => git_edit_error(error),
    }
}

async fn repository_commit(
    Path((owner, repo)): Path<(String, String)>,
    Json(request): Json<RepositoryCommitRequest>,
) -> impl IntoResponse {
    let path = match browse_repository_path(&owner, &repo) {
        Ok(path) => path,
        Err(status) => {
            return (status, Json(json!({"error":"repository not found"}))).into_response()
        }
    };
    if request.author_email.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"author_email is required"})),
        )
            .into_response();
    }
    let current_head = match branch_head(&path, &request.branch) {
        Ok(head) => head,
        Err(error) => return git_edit_error(error),
    };
    let changes: Vec<FileChange> = request
        .changes
        .into_iter()
        .map(|change| FileChange {
            path: change.path,
            content: change.content,
            previous_path: change.previous_path,
        })
        .collect();
    match commit_files_cas(
        &path,
        &request.branch,
        &request.expected_head,
        &request.message,
        &request.author,
        &request.author_email,
        &changes,
    ) {
        Ok(result) => (StatusCode::CREATED, Json(result)).into_response(),
        Err(GitError::CasRejected) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "branch changed while editing",
                "current_head": current_head,
                "items": changes.iter().map(|change| json!({
                    "path": change.path,
                    "content": read_blob(&path, &current_head, &change.path, 4 * 1024 * 1024).ok(),
                })).collect::<Vec<_>>(),
            })),
        )
            .into_response(),
        Err(error) => git_edit_error(error),
    }
}

fn git_edit_error(error: GitError) -> Response {
    let status = match error {
        GitError::ProtectedBranch | GitError::AgentBranch => StatusCode::FORBIDDEN,
        GitError::CasRejected => StatusCode::CONFLICT,
        GitError::NotFound => StatusCode::NOT_FOUND,
        GitError::InvalidPath | GitError::InvalidRef => StatusCode::BAD_REQUEST,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, Json(json!({"error": error.to_string()}))).into_response()
}

async fn list_repositories(State(store): State<Store>) -> impl IntoResponse {
    match store.repositories().await {
        Ok(repositories) => (StatusCode::OK, Json(json!({"items": repositories}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_repository(
    State(store): State<Store>,
    Json(request): Json<CreateRepositoryRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    let database_path = data_path();
    let data_dir = database_path
        .parent()
        .unwrap_or_else(|| FsPath::new("data"));
    let repository_existed = bare_repo_path(data_dir, &request.owner, &request.name)
        .map(|path| path.is_dir())
        .unwrap_or(false);
    let repository_path = match init_bare_with_branch(
        data_dir,
        &request.owner,
        &request.name,
        &request.default_branch,
    ) {
        Ok(path) => path,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": error.to_string()})),
            )
                .into_response();
        }
    };
    match store
        .create_repository(
            &id,
            &request.owner,
            &request.name,
            &request.default_branch,
            &request.visibility,
        )
        .await
    {
        Ok(repository) => {
            (StatusCode::CREATED, Json(RepositoryResponse { repository })).into_response()
        }
        Err(error) => {
            if !repository_existed {
                let _ = std::fs::remove_dir_all(repository_path);
            }
            store_error(error)
        }
    }
}

async fn list_issues(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
) -> impl IntoResponse {
    match store.issues_for_repository(&owner, &repo).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_issue(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    Json(request): Json<CreateIssueRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_issue(
            &id,
            &CreateIssueInput {
                owner: &owner,
                repository: &repo,
                title: &request.title,
                body: &request.body,
                author: &request.author,
            },
        )
        .await
    {
        Ok(issue) => (StatusCode::CREATED, Json(issue)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn get_issue(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.issue(&id).await {
        Ok(issue) => (StatusCode::OK, Json(issue)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn update_issue(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<UpdateIssueRequest>,
) -> impl IntoResponse {
    match store
        .update_issue(
            &id,
            &UpdateIssueInput {
                title: &request.title,
                body: &request.body,
                state: &request.state,
            },
        )
        .await
    {
        Ok(issue) => (StatusCode::OK, Json(issue)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn list_issue_comments(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store.issue_comments(&id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_issue_comment(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<CreateIssueCommentRequest>,
) -> impl IntoResponse {
    let comment_id = uuid::Uuid::now_v7().to_string();
    match store
        .create_issue_comment(
            &comment_id,
            &CreateIssueCommentInput {
                issue_id: &id,
                author: &request.author,
                body: &request.body,
            },
        )
        .await
    {
        Ok(comment) => (StatusCode::CREATED, Json(comment)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct CreateServerRequest {
    name: String,
    host: String,
    #[serde(default = "default_ssh_port")]
    port: u16,
    user: String,
    #[serde(default = "default_server_role")]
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
    capacity: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DockerActionRequest {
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

async fn list_servers(State(store): State<Store>) -> impl IntoResponse {
    match store.servers().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_server(
    State(store): State<Store>,
    Json(request): Json<CreateServerRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_server(
            &id,
            &CreateServerInput {
                name: &request.name,
                host: &request.host,
                port: request.port,
                user: &request.user,
                role: &request.role,
                region: &request.region,
                host_key_confirmed: request.host_key_confirmed,
                host_key_fingerprint: &request.host_key_fingerprint,
                labels: &serde_json::to_string(&request.labels).unwrap_or_else(|_| "[]".into()),
                capacity: request.capacity,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn probe_server(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    let server = match store.server(&id).await {
        Ok(server) => server,
        Err(error) => return store_error(error),
    };
    if server.host_key_confirmed == 0 || server.host_key_fingerprint.trim().is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "host key fingerprint must be confirmed before probing"})),
        )
            .into_response();
    }
    let key_path = match std::env::var_os("JEWEL_SSH_PRIVATE_KEY") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "JEWEL_SSH_PRIVATE_KEY is not configured"})),
            )
                .into_response()
        }
    };
    let port = match u16::try_from(server.port) {
        Ok(port) => port,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "server SSH port is invalid"})),
            )
                .into_response()
        }
    };
    let ssh_server = SshServer {
        id: server.id.clone(),
        host: server.host.clone(),
        port,
        user: server.user.clone(),
        host_key_fingerprint: server.host_key_fingerprint.clone(),
    };
    let options = SshConnectOptions::with_default_timeout(ssh_server, key_path);
    let mut session = match NodeSession::connect(options).await {
        Ok(session) => session,
        Err(error) => {
            let _ = store.update_server_status(&id, "offline").await;
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": error.to_string(), "status": "offline"})),
            )
                .into_response();
        }
    };
    let node_response = session
        .request(RpcRequest {
            id: 1,
            method: "node.info".into(),
            params: serde_json::Value::Object(Default::default()),
        })
        .await;
    let link = if node_response
        .as_ref()
        .is_ok_and(|reply| reply.error.is_none())
    {
        relay::measure(&mut session, None).await.ok()
    } else {
        None
    };
    let _ = session.close().await;
    match node_response {
        Ok(response)
            if response.error.is_none()
                && response
                    .result
                    .as_ref()
                    .is_some_and(|info| info["os"].is_string() && info["arch"].is_string()) =>
        {
            if let Err(error) = store
                .append_audit(
                    &json!({"event":"server.probed","server_id":id,"capabilities":response.result,"link":link})
                        .to_string(),
                )
                .await
            {
                return store_error(error);
            }
            let updated = store.update_server_status(&id, "ready").await;
            match updated {
                Ok(server) => (
                    StatusCode::OK,
                    Json(json!({"server": server, "node": response.result,"link":link})),
                )
                    .into_response(),
                Err(error) => store_error(error),
            }
        }
        Ok(response) => {
            let _ = store.update_server_status(&id, "degraded").await;
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": response.error, "status": "degraded"})),
            )
                .into_response()
        }
        Err(error) => {
            let _ = store.update_server_status(&id, "degraded").await;
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": error.to_string(), "status": "degraded"})),
            )
                .into_response()
        }
    }
}

async fn server_docker(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<DockerActionRequest>,
) -> impl IntoResponse {
    let actor = match superadmin_id(&store, &headers).await {
        Ok(a) => a,
        Err(e) => return e,
    };
    let method = match normalize_docker_method(&request.method) {
        Some(method) => method,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "unsupported docker method"})),
            )
                .into_response()
        }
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
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "请先确认部署机指纹并探测至就绪状态"})),
        )
            .into_response();
    }
    let key_path = match std::env::var_os("JEWEL_SSH_PRIVATE_KEY") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "JEWEL_SSH_PRIVATE_KEY is not configured"})),
            )
                .into_response()
        }
    };
    let port = match u16::try_from(server.port) {
        Ok(port) => port,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "server SSH port is invalid"})),
            )
                .into_response()
        }
    };
    let options = SshConnectOptions::with_default_timeout(
        SshServer {
            id: server.id.clone(),
            host: server.host.clone(),
            port,
            user: server.user.clone(),
            host_key_fingerprint: server.host_key_fingerprint.clone(),
        },
        key_path,
    );
    let mut session = match NodeSession::connect(options).await {
        Ok(session) => session,
        Err(error) => {
            let _ = store.update_server_status(&id, "offline").await;
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": error.to_string(), "status": "offline"})),
            )
                .into_response();
        }
    };
    // Older nodes used caller-provided ownership. Never issue a Docker RPC to one.
    let capable = session
        .request(RpcRequest {
            id: 1,
            method: "node.info".into(),
            params: json!({}),
        })
        .await
        .is_ok_and(|r| {
            r.error.is_none()
                && r.result
                    .is_some_and(|v| v["docker_rpc"] == 2 && v["docker"] == true)
        });
    if !capable {
        let _ = session.close().await;
        return (
            StatusCode::CONFLICT,
            Json(json!({"error":"请升级部署机 jewel-node 并检查本地 Docker Engine 套接字权限"})),
        )
            .into_response();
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
    if let Err(e) = store.append_audit(&audit.to_string()).await {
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
            params: json!(params),
        })
        .await;
    let _ = session.close().await;
    let ok = reply
        .as_ref()
        .is_ok_and(|r| r.error.is_none() && r.result.is_some());
    if let Err(e) = store
        .append_audit(&json!({"event":"docker.result","id":action,"success":ok}).to_string())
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
            return (code, Json(json!({"error":msg}))).into_response();
        }
        Err(_) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":"部署机连接中断，请刷新确认实际状态"})),
            )
                .into_response()
        }
    };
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
    }
    Json(json!({"docker":result})).into_response()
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

#[derive(Debug, Deserialize)]
struct CreateModelRequest {
    name: String,
    base_url: String,
    model: String,
    #[serde(default = "default_model_protocol")]
    protocol: String,
    #[serde(default = "default_model_scope")]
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryModels {
    coder: String,
    reviewer: Option<String>,
}

async fn superadmin_id(store: &Store, headers: &HeaderMap) -> Result<String, Response> {
    match store
        .session_auth_user(bearer_token(headers).unwrap_or_default())
        .await
    {
        Ok(Some(auth)) if auth.is_superadmin && !auth.must_change_password => Ok(auth.user.id),
        Ok(_) => Err(StatusCode::FORBIDDEN.into_response()),
        Err(error) => Err(store_error(error)),
    }
}

async fn set_repository_models(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<RepositoryModels>,
) -> Response {
    let actor = match superadmin_id(&store, &headers).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match store
        .set_repository_models(
            &owner,
            &repo,
            &input.coder,
            input.reviewer.as_deref(),
            &actor,
        )
        .await
    {
        Ok(items) => Json(json!({"items":items})).into_response(),
        Err(error) => store_error(error),
    }
}

async fn repository_models(
    State(store): State<Store>,
    Path((owner, repo)): Path<(String, String)>,
) -> Response {
    match store.repository_models(&owner, &repo).await {
        Ok(items) => Json(json!({"items":items})).into_response(),
        Err(error) => store_error(error),
    }
}

async fn run_models(State(store): State<Store>, Path(id): Path<String>) -> Response {
    match store.run_models(&id).await {
        Ok(items) => Json(json!({"items":items})).into_response(),
        Err(error) => store_error(error),
    }
}

async fn list_models(State(store): State<Store>) -> impl IntoResponse {
    match store.model_profiles().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_model(
    State(store): State<Store>,
    Json(request): Json<CreateModelRequest>,
) -> impl IntoResponse {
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
        .create_model_profile(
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
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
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

#[derive(Debug, Deserialize)]
struct ModelChatRequest {
    run_id: String,
    #[serde(default)]
    gateway_token: String,
    #[serde(default)]
    messages: Vec<serde_json::Value>,
    #[serde(default)]
    tools: Vec<serde_json::Value>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct IssueModelTokenRequest {
    run_id: String,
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

async fn issue_model_token(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<IssueModelTokenRequest>,
) -> impl IntoResponse {
    let profile = match store.model_profile(&id).await {
        Ok(profile) => profile,
        Err(error) => return store_error(error),
    };
    if let Err(error) = store.run(&request.run_id).await {
        return store_error(error);
    }
    let issued = match jewel_gateway::GatewayToken::issue(
        &request.run_id,
        &profile.model,
        jiff::Timestamp::now().as_second(),
        request.ttl_seconds,
        u32::try_from(request.input_budget).unwrap_or(0),
        u32::try_from(request.output_budget).unwrap_or(0),
    ) {
        Ok(token) => token,
        Err(error) => return store_error(StoreError::InvalidValue(error.to_string())),
    };
    let token_id = uuid::Uuid::now_v7().to_string();
    match store
        .issue_gateway_token(
            &token_id,
            &issued.value,
            &jewel_store::IssueGatewayTokenInput {
                model_id: &id,
                run_id: &request.run_id,
                ttl_seconds: request.ttl_seconds,
                input_budget: request.input_budget,
                output_budget: request.output_budget,
                requests_per_minute: request.requests_per_minute,
            },
        )
        .await
    {
        Ok(record) => (
            StatusCode::CREATED,
            Json(json!({"token": issued.value, "token_id": record.id, "expires_at": record.expires_at, "model": profile.model})),
        ).into_response(),
        Err(error) => store_error(error),
    }
}

async fn revoke_model_token(
    State(store): State<Store>,
    Path((model_id, token_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match store.revoke_gateway_token(&model_id, &token_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => store_error(error),
    }
}

async fn model_usage(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match tokio::try_join!(store.model_usage(&id), store.harness_usage(&id)) {
        Ok((items, harness)) => Json(json!({"items": items,"harness":harness})).into_response(),
        Err(error) => store_error(error),
    }
}

async fn model_chat(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<ModelChatRequest>,
) -> Response {
    let token = headers
        .get("x-jewel-gateway-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(&request.gateway_token);
    if token.is_empty() || (!request.gateway_token.is_empty() && token != request.gateway_token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let profile = match store.model_profile(&id).await {
        Ok(profile) => profile,
        Err(error) => return store_error(error),
    };
    if request.run_id.trim().is_empty()
        || request.messages.is_empty()
        || request.messages.len() > 128
        || request.tools.len() > 128
    {
        return store_error(StoreError::InvalidValue("model chat request".into()));
    }
    let max_tokens = request.max_tokens.unwrap_or(256);
    if max_tokens == 0 || max_tokens > 8192 {
        return store_error(StoreError::InvalidValue("model chat token limit".into()));
    }
    let anthropic = profile.protocol == "anthropic";
    let body = match model_wire::provider_body(&profile.model, &request, max_tokens, anthropic) {
        Ok(body) => body,
        Err(reason) => return store_error(StoreError::InvalidValue(reason.into())),
    };
    let api_key = match model_key(&store, &id).await {
        Ok(value) => value,
        Err(error) => return store_error(error),
    };
    let input_tokens = body.to_string().len().div_ceil(4) as i64;
    let usage_id = match store
        .authorize_gateway_token(
            token,
            &request.run_id,
            &id,
            input_tokens,
            i64::from(max_tokens),
        )
        .await
    {
        Ok(usage_id) => usage_id,
        Err(error) => {
            let status = if matches!(error, StoreError::Conflict) {
                StatusCode::TOO_MANY_REQUESTS
            } else if matches!(error, StoreError::NotFound) {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::FORBIDDEN
            };
            return (status, Json(json!({"error": error.to_string()}))).into_response();
        }
    };
    let outbound = match model_wire::outbound(&profile, &api_key, &body) {
        Ok(request) => request,
        Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
    };
    match timeout(Duration::from_secs(120), outbound.send()).await {
        Ok(Ok(response)) if !response.status().is_success() => {
            let status = response.status();
            if let Err(error) = store.settle_gateway_usage(&usage_id, 0, 0).await {
                return store_error(error);
            }
            (
                status,
                Json(json!({"error":"model provider rejected request"})),
            )
                .into_response()
        }
        Ok(Ok(response)) if request.stream => {
            let status = response.status();
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .cloned()
                .unwrap_or_else(|| HeaderValue::from_static("text/event-stream"));
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .header(header::CACHE_CONTROL, "no-cache")
                .body(model_wire::relay_stream(response, store, usage_id))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Ok(Ok(response)) => {
            let status = response.status();
            match response.json::<serde_json::Value>().await {
                Ok(value) => {
                    if let Some((input, output)) = model_wire::usage(&value) {
                        if let Err(error) =
                            store.settle_gateway_usage(&usage_id, input, output).await
                        {
                            return store_error(error);
                        }
                    }
                    (status, Json(value)).into_response()
                }
                Err(_) => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error": "invalid model provider response"})),
                )
                    .into_response(),
            }
        }
        Ok(Err(_)) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "model provider unavailable"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({"error": "model gateway timeout"})),
        )
            .into_response(),
    }
}

async fn list_adaptation_reports(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match tokio::try_join!(
        store.harness_adaptation_reports(&id),
        store.harness_health(&id)
    ) {
        Ok((items, health)) => Json(json!({"items": items,"health":health})).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct CreateTaskRequest {
    owner: String,
    repository: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default = "default_merge_policy")]
    merge_policy: String,
    #[serde(default = "default_rework")]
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

async fn list_tasks(State(store): State<Store>) -> impl IntoResponse {
    match store.tasks().await {
        Ok(tasks) => (StatusCode::OK, Json(json!({"items": tasks}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn get_task(State(store): State<Store>, Path(id): Path<String>) -> Response {
    match store.task(&id).await {
        Ok(task) => Json(task).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_task(
    State(store): State<Store>,
    Json(request): Json<CreateTaskRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_task(
            &id,
            &CreateTaskInput {
                owner: &request.owner,
                repository: &request.repository,
                title: &request.title,
                description: &request.description,
                mode: &request.mode,
                merge_policy: &request.merge_policy,
                max_rework: request.max_rework,
            },
        )
        .await
    {
        Ok(task) => (StatusCode::CREATED, Json(task)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct CreatePullRequestRequest {
    owner: String,
    repository: String,
    title: String,
    #[serde(default)]
    body: String,
    source_branch: String,
    #[serde(default = "default_branch")]
    target_branch: String,
}

async fn list_pull_requests(State(store): State<Store>) -> impl IntoResponse {
    match store.pull_requests().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_pull_request(
    State(store): State<Store>,
    Json(request): Json<CreatePullRequestRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_pull_request(
            &id,
            &CreatePullRequestInput {
                owner: &request.owner,
                repository: &request.repository,
                title: &request.title,
                body: &request.body,
                source_branch: &request.source_branch,
                target_branch: &request.target_branch,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn get_pull_request(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.pull_request(&id).await {
        Ok(item) => (StatusCode::OK, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn list_reviews(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.reviews(&id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn pull_request_diff(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let pull_request = match store.pull_request(&id).await {
        Ok(item) => item,
        Err(error) => return store_error(error),
    };
    let database_path = data_path();
    let data_dir = database_path
        .parent()
        .unwrap_or_else(|| FsPath::new("data"));
    let repository_path = match bare_repo_path(
        data_dir,
        &pull_request.repository_owner,
        &pull_request.repository_name,
    ) {
        Ok(path) => path,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": error.to_string()})),
            )
                .into_response()
        }
    };
    match diff_branches(
        &repository_path,
        &pull_request.source_branch,
        &pull_request.target_branch,
        2 * 1024 * 1024,
    ) {
        Ok(diff) => (StatusCode::OK, Json(diff)).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct CreateReviewRequest {
    source_oid: String,
    target_oid: String,
    decision: String,
    #[serde(default)]
    body: String,
}

async fn create_review(
    State(store): State<Store>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<CreateReviewRequest>,
) -> impl IntoResponse {
    let user = match store
        .session_auth_user(bearer_token(&headers).unwrap_or_default())
        .await
    {
        Ok(Some(auth)) if !auth.must_change_password => auth.user,
        Ok(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":"sign in and change the initial password before reviewing"})),
            )
                .into_response()
        }
        Err(error) => return store_error(error),
    };
    let (_, _, source, target) = match pull_request_heads(&store, &id).await {
        Ok(heads) => heads,
        Err(response) => return response,
    };
    if request.source_oid != source || request.target_oid != target {
        return git_edit_error(GitError::CasRejected);
    }
    let review_id = uuid::Uuid::now_v7().to_string();
    match store
        .create_review(
            &review_id,
            &CreateReviewInput {
                pull_request_id: &id,
                reviewer_id: &user.id,
                source_oid: &source,
                target_oid: &target,
                decision: &request.decision,
                body: &request.body,
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn pull_request_heads(
    store: &Store,
    id: &str,
) -> Result<(jewel_store::PullRequestRecord, PathBuf, String, String), Response> {
    let pr = store.pull_request(id).await.map_err(store_error)?;
    let path = browse_repository_path(&pr.repository_owner, &pr.repository_name)
        .map_err(IntoResponse::into_response)?;
    let source = branch_head(&path, &pr.source_branch).map_err(git_edit_error)?;
    let target = branch_head(&path, &pr.target_branch).map_err(git_edit_error)?;
    Ok((pr, path, source, target))
}

async fn merge_pull_request(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let (pr, path, source, target) = match pull_request_heads(&store, &id).await {
        Ok(heads) => heads,
        Err(response) => return response,
    };
    match store
        .merge_pull_request(&id, &source, &target, || {
            merge_bare_ref(
                &path,
                &pr.source_branch,
                &pr.target_branch,
                &source,
                &target,
                &pr.title,
            )
            .map_err(|error| match error {
                GitError::MergeConflict(paths) => StoreError::MergeConflict(paths),
                other => StoreError::InvalidTransition(other.to_string()),
            })
        })
        .await
    {
        Ok(item) => (StatusCode::OK, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RunOptions {
    tester_harness: Option<String>,
}

async fn create_run(
    State(store): State<Store>,
    Path(task_id): Path<String>,
    options: Option<Json<RunOptions>>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    let Json(options) = options.unwrap_or_default();
    match store
        .create_run_with_tester(&id, &task_id, options.tester_harness.as_deref())
        .await
    {
        Ok(run) => (StatusCode::CREATED, Json(run)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn run_children(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.run_children(&id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn list_runs(State(store): State<Store>) -> impl IntoResponse {
    match store.runs().await {
        Ok(runs) => (StatusCode::OK, Json(json!({"items": runs}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn get_run(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.run(&id).await {
        Ok(run) => (StatusCode::OK, Json(run)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct CreateRunJobsRequest {
    workflow: String,
    #[serde(default)]
    workflow_name: Option<String>,
    #[serde(default = "default_job_trust_level")]
    trust_level: String,
    #[serde(default)]
    runner_server_id: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct JobExecutionRequest {
    #[serde(default)]
    allow_secrets: bool,
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    step_env: Vec<HashMap<String, String>>,
}

#[derive(Debug, Deserialize)]
struct RetryJobRequest {
    #[serde(default)]
    force: bool,
}

fn default_job_trust_level() -> String {
    "presubmit".into()
}

async fn list_run_jobs(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.jobs_for_run(&id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_run_jobs(
    State(store): State<Store>,
    Path(run_id): Path<String>,
    Json(request): Json<CreateRunJobsRequest>,
) -> impl IntoResponse {
    let workflow = match parse_workflow(&request.workflow) {
        Ok(workflow) => workflow,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": error.to_string()})),
            )
                .into_response()
        }
    };
    let plan = match build_job_plan(&workflow) {
        Ok(plan) => plan,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": error.to_string()})),
            )
                .into_response()
        }
    };
    if !matches!(
        request.trust_level.as_str(),
        "presubmit" | "postsubmit" | "periodic"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "trust_level must be presubmit, postsubmit, or periodic"})),
        )
            .into_response();
    }
    let workflow_name = request
        .workflow_name
        .or(workflow.name)
        .unwrap_or_else(|| "workflow".into());
    let mut created = Vec::new();
    for job in plan {
        let mut labels = job.required_labels;
        labels.extend(request.labels.iter().cloned());
        labels.sort();
        labels.dedup();
        let labels = json!(labels).to_string();
        for instance in job.instances {
            let needs = match serde_json::to_string(&job.needs) {
                Ok(needs) => needs,
                Err(error) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": error.to_string()})),
                    )
                        .into_response()
                }
            };
            let matrix = match serde_json::to_string(&instance.matrix) {
                Ok(matrix) => matrix,
                Err(error) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": error.to_string()})),
                    )
                        .into_response()
                }
            };
            let commands = match serde_json::to_string(&job.commands) {
                Ok(commands) => commands,
                Err(error) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": error.to_string()})),
                    )
                        .into_response()
                }
            };
            let env = match serde_json::to_string(&job.env) {
                Ok(env) => env,
                Err(error) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": error.to_string()})),
                    )
                        .into_response()
                }
            };
            let step_env = match serde_json::to_string(&job.command_env) {
                Ok(step_env) => step_env,
                Err(error) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": error.to_string()})),
                    )
                        .into_response()
                }
            };
            let id = uuid::Uuid::now_v7().to_string();
            let job = match store
                .create_job(
                    &id,
                    &CreateJobInput {
                        run_id: &run_id,
                        workflow_name: &workflow_name,
                        job_key: &instance.key,
                        needs: &needs,
                        matrix: &matrix,
                        commands: &commands,
                        env: &env,
                        step_env: &step_env,
                        required_labels: &labels,
                        trust_level: &request.trust_level,
                        runner_server_id: request.runner_server_id.as_deref(),
                        max_attempts: 3,
                    },
                )
                .await
            {
                Ok(job) => job,
                Err(error) => return store_error(error),
            };
            created.push(job);
        }
    }
    (
        StatusCode::CREATED,
        Json(json!({"workflow": workflow_name, "items": created})),
    )
        .into_response()
}

async fn get_job(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.job(&id).await {
        Ok(job) => (StatusCode::OK, Json(job)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct JobStateRequest {
    state: String,
}

#[derive(Debug, Deserialize)]
struct ReplayQuery {
    #[serde(default)]
    after: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct UploadJobArtifactRequest {
    digest: String,
    name: String,
    total_size: u64,
    #[serde(default = "default_artifact_media_type")]
    media_type: String,
    #[serde(default = "default_artifact_retention_days")]
    retention_days: i64,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    complete: bool,
    data: String,
    #[serde(default)]
    encoding: Option<String>,
}

fn default_artifact_media_type() -> String {
    "application/octet-stream".into()
}

const fn default_artifact_retention_days() -> i64 {
    30
}

#[derive(Debug, Deserialize)]
struct DownloadJobArtifactQuery {
    #[serde(default)]
    offset: u64,
    #[serde(default = "default_artifact_chunk_size")]
    length: u64,
}

fn default_artifact_chunk_size() -> u64 {
    4 * 1024 * 1024
}

async fn get_job_logs(
    State(store): State<Store>,
    Path(id): Path<String>,
    Query(query): Query<ReplayQuery>,
) -> impl IntoResponse {
    match store.job_logs(&id, query.after.unwrap_or(-1).max(-1)).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn list_job_artifacts(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store.artifacts_for_job(&id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn upload_job_artifact(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<UploadJobArtifactRequest>,
) -> impl IntoResponse {
    let job = match store.job(&id).await {
        Ok(job) => job,
        Err(error) => return store_error(error),
    };
    match base64::engine::general_purpose::STANDARD.decode(request.data.as_bytes()) {
        Ok(_) => {}
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": error.to_string()})),
            )
                .into_response()
        }
    }
    let total_size = match i64::try_from(request.total_size) {
        Ok(size) => size,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "artifact is too large"})),
            )
                .into_response()
        }
    };
    let artifact = match store
        .create_artifact(&CreateArtifactInput {
            digest: &request.digest,
            size: total_size,
            media_type: &request.media_type,
            retention_days: request.retention_days,
        })
        .await
    {
        Ok(artifact) => artifact,
        Err(error) => return store_error(error),
    };
    let server_id = match job.runner_server_id.as_deref() {
        Some(server_id) => server_id,
        None => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": "job has no runner server"})),
            )
                .into_response()
        }
    };
    let result = relay_artifact_chunk(
        &store,
        server_id,
        ArtifactPutChunkRequest {
            digest: request.digest.clone(),
            offset: request.offset,
            total_size: artifact.size as u64,
            data: request.data,
            encoding: request.encoding,
            complete: request.complete,
        },
    )
    .await;
    match result {
        Ok(value) => {
            if request.complete {
                if let Err(error) = store
                    .bind_job_artifact(&id, &request.digest, &request.name)
                    .await
                {
                    return store_error(error);
                }
            }
            (
                StatusCode::OK,
                Json(json!({"artifact": artifact, "transfer": value})),
            )
                .into_response()
        }
        Err(error) => (StatusCode::BAD_GATEWAY, Json(json!({"error": error}))).into_response(),
    }
}

async fn download_job_artifact(
    State(store): State<Store>,
    Path((id, digest)): Path<(String, String)>,
    Query(query): Query<DownloadJobArtifactQuery>,
) -> impl IntoResponse {
    let artifacts = match store.artifacts_for_job(&id).await {
        Ok(items) => items,
        Err(error) => return store_error(error),
    };
    let Some(artifact) = artifacts
        .into_iter()
        .find(|item| item.digest == digest.to_ascii_lowercase())
    else {
        return store_error(StoreError::NotFound);
    };
    let job = match store.job(&id).await {
        Ok(job) => job,
        Err(error) => return store_error(error),
    };
    let Some(server_id) = job.runner_server_id.as_deref() else {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "job has no runner server"})),
        )
            .into_response();
    };
    match relay_artifact_get_chunk(
        &store,
        server_id,
        ArtifactGetChunkRequest {
            digest: artifact.digest,
            offset: query.offset,
            length: query.length,
        },
    )
    .await
    {
        Ok(value) => (StatusCode::OK, Json(value)).into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, Json(json!({"error": error}))).into_response(),
    }
}

async fn node_session_for_server(store: &Store, server_id: &str) -> Result<NodeSession, String> {
    let server = store
        .server(server_id)
        .await
        .map_err(|error| error.to_string())?;
    if server.role != "worker" || server.host_key_confirmed == 0 || server.status != "ready" {
        return Err("a ready, confirmed worker is required".into());
    }
    let key_path = std::env::var_os("JEWEL_SSH_PRIVATE_KEY")
        .map(PathBuf::from)
        .ok_or_else(|| "JEWEL_SSH_PRIVATE_KEY is not configured".to_owned())?;
    let port = u16::try_from(server.port).map_err(|_| "invalid SSH port".to_owned())?;
    NodeSession::connect(SshConnectOptions::with_default_timeout(
        SshServer {
            id: server.id,
            host: server.host,
            port,
            user: server.user,
            host_key_fingerprint: server.host_key_fingerprint,
        },
        key_path,
    ))
    .await
    .map_err(|error| error.to_string())
}

async fn relay_artifact_chunk(
    store: &Store,
    server_id: &str,
    request: ArtifactPutChunkRequest,
) -> Result<serde_json::Value, String> {
    let mut session = node_session_for_server(store, server_id).await?;
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "artifact.put_chunk".into(),
            params: serde_json::to_value(request).map_err(|error| error.to_string())?,
        })
        .await
        .map_err(|error| error.to_string())?;
    let _ = session.close().await;
    response.result.ok_or_else(|| {
        response
            .error
            .map_or_else(|| "artifact relay failed".into(), |error| error.message)
    })
}

async fn relay_artifact_get_chunk(
    store: &Store,
    server_id: &str,
    request: ArtifactGetChunkRequest,
) -> Result<serde_json::Value, String> {
    let mut session = node_session_for_server(store, server_id).await?;
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "artifact.get_chunk".into(),
            params: serde_json::to_value(request).map_err(|error| error.to_string())?,
        })
        .await
        .map_err(|error| error.to_string())?;
    let _ = session.close().await;
    response.result.ok_or_else(|| {
        response
            .error
            .map_or_else(|| "artifact relay failed".into(), |error| error.message)
    })
}

async fn relay_artifact_remove(store: &Store, server_id: &str, digest: &str) -> Result<(), String> {
    let mut session = node_session_for_server(store, server_id).await?;
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "artifact.remove".into(),
            params: serde_json::to_value(ArtifactRemoveRequest {
                digest: digest.to_owned(),
            })
            .map_err(|error| error.to_string())?,
        })
        .await
        .map_err(|error| error.to_string())?;
    let _ = session.close().await;
    if let Some(error) = response.error {
        return Err(error.message);
    }
    Ok(())
}

async fn job_logs_stream(
    State(store): State<Store>,
    Path(id): Path<String>,
    Query(query): Query<ReplayQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = store.job(&id).await {
        return store_error(error);
    }
    replay_stream(store, ReplayLog::Job(id), query, headers)
}

async fn update_job_state(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<JobStateRequest>,
) -> impl IntoResponse {
    if request.state != "cancelled" {
        return store_error(StoreError::InvalidTransition(
            "only the dispatcher can publish execution results".into(),
        ));
    }
    match store.cancel_job(&id).await {
        Ok(job) => (StatusCode::OK, Json(job)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn retry_job(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<RetryJobRequest>,
) -> impl IntoResponse {
    if let Err(response) = merge_pool::allow_manual_job(&store, &id).await {
        return response;
    }
    if request.force {
        let _ = store.append_audit(&format!("job.retry.force:{id}")).await;
    }
    match store.retry_job(&id).await {
        Ok(job) => (StatusCode::OK, Json(job)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn cancel_job(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.cancel_job(&id).await {
        Ok(job) => (StatusCode::OK, Json(job)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn execute_job(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(mut request): Json<JobExecutionRequest>,
) -> impl IntoResponse {
    if let Err(response) = merge_pool::allow_manual_job(&store, &id).await {
        return response;
    }
    let job = match store.job(&id).await {
        Ok(job) => job,
        Err(error) => return store_error(error),
    };
    if job.trust_level != "postsubmit" && request.allow_secrets {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "presubmit and periodic jobs cannot request secrets"})),
        )
            .into_response();
    }
    if request.argv.is_empty() || request.argv[0] == "__jewel_checkout__" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "argv must contain a program"})),
        )
            .into_response();
    }
    request.step_env.clear();
    if !request.allow_secrets {
        request.env.clear();
    }
    let job = match store.claim_job(&id).await {
        Ok(job) => job,
        Err(error) => return store_error(error),
    };
    let commands = vec![std::mem::take(&mut request.argv)];
    // A disconnected HTTP client must not abandon the worker or its heartbeat.
    match tokio::spawn(execute_job_claimed(store, job, commands, request, true)).await {
        Ok(Ok((job, result))) => Json(json!({"job":job, "result":result})).into_response(),
        Ok(Err(error)) => (StatusCode::BAD_GATEWAY, Json(json!({"error":error}))).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Claim and dispatch only runnable jobs, recovering expired attempts after restart.
async fn job_scheduler(store: Store) {
    let holder = format!("{}-{}", std::process::id(), uuid::Uuid::now_v7());
    let mut artifact_cleanup_ticks = 0_u8;
    loop {
        if !store
            .acquire_scheduler_lease("jobs", &holder, 10)
            .await
            .unwrap_or(false)
        {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        let _ = store.recover_orphaned_jobs(120).await;
        artifact_cleanup_ticks = artifact_cleanup_ticks.saturating_add(1);
        if artifact_cleanup_ticks >= 30 {
            artifact_cleanup_ticks = 0;
            cleanup_expired_artifacts(&store).await;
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
                    allow_secrets: job.trust_level == "postsubmit",
                    argv: Vec::new(),
                    cwd: None,
                    env,
                    step_env,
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

async fn cleanup_expired_artifacts(store: &Store) {
    let expired = match store.expired_artifacts().await {
        Ok(items) => items,
        Err(error) => {
            tracing::warn!(error = %error, "could not list expired artifacts");
            return;
        }
    };
    if expired.is_empty() {
        return;
    }
    let servers = match store.servers().await {
        Ok(items) => items
            .into_iter()
            .filter(|server| server.role == "worker" && server.host_key_confirmed != 0)
            .collect::<Vec<_>>(),
        Err(error) => {
            tracing::warn!(error = %error, "could not list artifact workers");
            return;
        }
    };
    if servers.is_empty() {
        tracing::warn!("cannot collect expired artifacts without a confirmed worker");
        return;
    }
    for artifact in expired {
        let mut removed_everywhere = true;
        for server in &servers {
            if let Err(error) = relay_artifact_remove(store, &server.id, &artifact.digest).await {
                removed_everywhere = false;
                tracing::warn!(
                    digest = %artifact.digest,
                    server = %server.id,
                    error = %error,
                    "could not remove expired artifact from worker"
                );
            }
        }
        if removed_everywhere {
            match store.remove_expired_artifact(&artifact.digest).await {
                Ok(true) => tracing::info!(digest = %artifact.digest, "expired artifact collected"),
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    digest = %artifact.digest,
                    error = %error,
                    "could not remove expired artifact metadata"
                ),
            }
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
    let secrets = ["key-prefix", "key-prefix-long", "密钥🔒"];
    let line = "✅key-prefix-long密钥🔒key-prefix!key-pre";
    for (cut, _) in line.char_indices() {
        let mut tail = String::new();
        let mut output = redact_segment(&mut tail, &line[..cut], &secrets, false);
        output.push_str(&redact_segment(&mut tail, &line[cut..], &secrets, false));
        output.push_str(&redact_segment(&mut tail, "", &secrets, true));
        assert_eq!(output, "✅[REDACTED][REDACTED][REDACTED]!key-pre");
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
        let mut session = node_session_for_server(&store, server).await?;
        let result = run_job_steps(&store, &job, commands, request, &mut session, capture).await;
        let _ = session.close().await;
        result
    }
    .await;
    let error = match &result {
        Ok(output) if output.status == 0 => None,
        Ok(output) => Some(format!("job command exited with status {}", output.status)),
        Err(message) => Some(message.clone()),
    };
    let updated = store
        .finish_job_attempt(&job.id, attempt, error.is_none(), error.as_deref())
        .await
        .map_err(|e| e.to_string())?;
    Ok((updated, result?))
}

async fn run_job_steps(
    store: &Store,
    job: &jewel_store::JobRecord,
    commands: Vec<Vec<String>>,
    request: JobExecutionRequest,
    session: &mut NodeSession,
    capture: bool,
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
    let public_base = std::env::var("JEWEL_PUBLIC_BASE_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:3000".into())
        .trim_end_matches('/')
        .to_owned();
    let clone_url = format!(
        "{public_base}/git/{}/{}.git",
        task.repository_owner, task.repository_name
    );
    let checkout_root = session
        .request(RpcRequest {
            id: 0,
            method: "workspace.open".into(),
            params: json!({"job_id":id,"attempt":attempt}),
        })
        .await
        .map_err(|e| e.to_string())?
        .result
        .and_then(|v| v["path"].as_str().map(str::to_owned))
        .ok_or("worker workspace unavailable")?;
    let mut working_cwd = Some(request.cwd.clone().unwrap_or_else(|| checkout_root.clone()));
    let mut planned = Vec::new();
    for (index, argv) in commands.into_iter().enumerate() {
        if argv.first().map(String::as_str) == Some("__jewel_checkout__") {
            let reference = argv.get(1).cloned().unwrap_or_default();
            let relative_path = argv.get(2).cloned().unwrap_or_default();
            let checkout_path = if relative_path.is_empty() {
                "repo".to_owned()
            } else {
                let path = FsPath::new(&relative_path);
                if path.is_absolute()
                    || path
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir))
                {
                    let message =
                        "actions/checkout path must be relative and stay inside the job workspace";
                    return Err(message.to_owned());
                }
                relative_path
            };
            let repo_dir = format!("{checkout_root}/{checkout_path}");
            let parent = FsPath::new(&repo_dir)
                .parent()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| checkout_root.clone());
            planned.push((
                index,
                vec!["mkdir".into(), "-p".into(), parent],
                None,
                false,
                HashMap::new(),
            ));
            let mut clone = vec!["git".into(), "clone".into()];
            // A merge check also needs the new target tip, even when it is not
            // an ancestor of the Agent branch. Ordinary checkouts stay narrow.
            if argv.get(3).map(String::as_str) != Some("merge") {
                clone.push("--single-branch".into());
            }
            if !reference.is_empty() {
                clone.extend(["--branch".into(), reference]);
            }
            clone.extend(["--".into(), clone_url.clone(), repo_dir.clone()]);
            planned.push((
                index,
                clone,
                Some(checkout_root.clone()),
                true,
                HashMap::new(),
            ));
            working_cwd = Some(repo_dir);
        } else {
            planned.push((
                index,
                argv,
                working_cwd.clone(),
                false,
                request
                    .step_env
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| request.env.clone()),
            ));
        }
    }
    for (index, argv, command_cwd, checkout, planned_env) in planned {
        if argv.is_empty() {
            let message = format!("job command {index} is empty");
            return Err(message);
        }
        if !store
            .job_attempt_active(id, attempt)
            .await
            .map_err(|e| e.to_string())?
        {
            return Err("job attempt no longer active".into());
        }
        let mut command_env = planned_env;
        let checkout_token = if checkout {
            let token = store
                .issue_job_git_token(id, attempt, 600)
                .await
                .map_err(|error| error.to_string())?;
            command_env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
            command_env.insert("GIT_CONFIG_COUNT".into(), "1".into());
            command_env.insert(
                "GIT_CONFIG_KEY_0".into(),
                format!("http.{clone_url}.extraHeader"),
            );
            command_env.insert(
                "GIT_CONFIG_VALUE_0".into(),
                format!("Authorization: Bearer {token}"),
            );
            Some(token)
        } else {
            None
        };
        let mut secrets: Vec<&str> = request
            .env
            .values()
            .chain(request.step_env.iter().flat_map(|env| env.values()))
            .filter(|value| !value.is_empty() && (capture || value.len() >= 4))
            .map(String::as_str)
            .collect();
        secrets.extend(checkout_token.as_deref());
        secrets.sort_unstable();
        secrets.dedup();
        let mut pending = [String::new(), String::new()];
        let result = session
            .request(RpcRequest {
                id: index as u64 + 1,
                method: "exec.start".into(),
                params: json!({
                    "argv": argv,
                    "cwd": command_cwd,
                    "env": command_env,
                    "timeout_ms": 600_000_u64,
                }),
            })
            .await;
        let session_id = match result {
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
        let session_id = session_id?;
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

#[derive(Debug, Deserialize)]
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

async fn list_deployments(State(store): State<Store>) -> impl IntoResponse {
    match store.deployments().await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn create_deployment(
    State(store): State<Store>,
    Json(request): Json<CreateDeploymentRequest>,
) -> impl IntoResponse {
    let id = uuid::Uuid::now_v7().to_string();
    match store
        .create_deployment(
            &id,
            &CreateDeploymentInput {
                run_id: &request.run_id,
                server_id: &request.server_id,
                revision: &request.revision,
                health: &request.health,
                rollback_revision: request.rollback_revision.as_deref(),
            },
        )
        .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct DeploymentStateRequest {
    state: String,
}

async fn deployment_node_session(
    store: &Store,
    deployment_id: &str,
) -> Result<
    (
        jewel_store::DeploymentRecord,
        jewel_store::ServerRecord,
        NodeSession,
    ),
    Response,
> {
    let deployment = store.deployment(deployment_id).await.map_err(store_error)?;
    let server = store
        .server(&deployment.server_id)
        .await
        .map_err(store_error)?;
    if server.role != "deploy" {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error": "deployment target server must have the deploy role"})),
        )
            .into_response());
    }
    if server.host_key_confirmed == 0 || server.host_key_fingerprint.trim().is_empty() {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error": "host key fingerprint must be confirmed before deployment"})),
        )
            .into_response());
    }
    let key_path = std::env::var_os("JEWEL_SSH_PRIVATE_KEY")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "JEWEL_SSH_PRIVATE_KEY is not configured"})),
            )
                .into_response()
        })?;
    let port = u16::try_from(server.port).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "server SSH port is invalid"})),
        )
            .into_response()
    })?;
    let options = SshConnectOptions::with_default_timeout(
        SshServer {
            id: server.id.clone(),
            host: server.host.clone(),
            port,
            user: server.user.clone(),
            host_key_fingerprint: server.host_key_fingerprint.clone(),
        },
        key_path,
    );
    let session = NodeSession::connect(options).await.map_err(|error| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": error.to_string(), "status": "offline"})),
        )
            .into_response()
    })?;
    Ok((deployment, server, session))
}

#[derive(Debug, Deserialize)]
struct ExecuteDeploymentRequest {
    plan: jewel_node::DeploymentPlan,
    #[serde(default = "default_deployment_lease")]
    lease_seconds: u64,
}

#[derive(Debug, Deserialize)]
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

fn deployment_health(config: Option<HealthCheckConfig>) -> Option<HealthCheck> {
    config.map(|check| match check {
        HealthCheckConfig::Tcp {
            host,
            port,
            timeout_ms,
        } => HealthCheck::Tcp {
            host,
            port,
            timeout_ms,
        },
        HealthCheckConfig::Http {
            host,
            port,
            path,
            timeout_ms,
            expected_status,
        } => HealthCheck::Http {
            host,
            port,
            path,
            timeout_ms,
            expected_status,
        },
        HealthCheckConfig::Command {
            command,
            timeout_ms,
        } => HealthCheck::Command {
            command,
            timeout_ms,
        },
    })
}

async fn generate_deployment_plan(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<GenerateDeploymentPlanRequest>,
) -> impl IntoResponse {
    let deployment = match store.deployment(&id).await {
        Ok(deployment) => deployment,
        Err(error) => return store_error(error),
    };
    let config =
        match request.config {
            Some(config) => config,
            None => {
                let task = match store.task_for_run(&deployment.run_id).await {
                    Ok(task) => task,
                    Err(error) => return store_error(error),
                };
                let repository_path =
                    match browse_repository_path(&task.repository_owner, &task.repository_name) {
                        Ok(path) => path,
                        Err(status) => {
                            return (
                                status,
                                Json(json!({"error": "deployment repository not found"})),
                            )
                                .into_response()
                        }
                    };
                match read_blob(
                    &repository_path,
                    &deployment.revision,
                    ".jewel/jewel.yml",
                    256 * 1024,
                ) {
                    Ok(config) => config,
                    Err(error) => return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": format!("could not read .jewel/jewel.yml at revision: {error}")
                        })),
                    )
                        .into_response(),
                }
            }
        };
    let generated = match parse_deployment_config(&config) {
        Ok(plan) => plan,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": error.to_string()})),
            )
                .into_response()
        }
    };
    let plan = DeploymentPlan {
        plan_id: request
            .plan_id
            .unwrap_or_else(|| format!("deployment-{}", deployment.id)),
        revision: deployment.revision.clone(),
        steps: generated.steps.into_iter().map(deployment_step).collect(),
        rollback_steps: generated
            .rollback_steps
            .into_iter()
            .map(deployment_step)
            .collect(),
        health_check: deployment_health(generated.health),
        rollback_health_check: deployment_health(generated.rollback_health),
    };
    (
        StatusCode::OK,
        Json(json!({"deployment": deployment, "plan": plan})),
    )
        .into_response()
}

fn default_deployment_lease() -> u64 {
    300
}

fn node_deployment_state(state: &str) -> Option<&'static str> {
    match state {
        "running" | "cancelling" | "rolling_back" | "verify_failed" => Some("deploying"),
        "succeeded" => Some("succeeded"),
        "rolled_back" => Some("rolled_back"),
        "rollback_failed" | "failed" | "lease_expired" | "cancelled" => Some("failed"),
        _ => None,
    }
}

async fn require_compose_preflight(session: &mut NodeSession, plan: &DeploymentPlan) -> Result<()> {
    if plan.uses_compose() {
        let info = session
            .request(RpcRequest {
                id: 999,
                method: "node.info".into(),
                params: json!({}),
            })
            .await?;
        anyhow::ensure!(
            info.error.is_none() && info.result.is_some_and(|v| v["compose_preflight"] == 1),
            "upgrade jewel-node: Compose loopback preflight is required"
        );
    }
    Ok(())
}

async fn execute_deployment(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<ExecuteDeploymentRequest>,
) -> impl IntoResponse {
    if store.is_managed_deployment(&id).await.unwrap_or(true) {
        return StatusCode::CONFLICT.into_response();
    }
    let (deployment, _server, mut session) = match deployment_node_session(&store, &id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if request.plan.revision != deployment.revision {
        let _ = session.close().await;
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "deployment plan revision does not match persisted deployment"})),
        )
            .into_response();
    }
    if let Err(error) = require_compose_preflight(&mut session, &request.plan).await {
        let _ = session.close().await;
        return (
            StatusCode::CONFLICT,
            Json(json!({"error":error.to_string()})),
        )
            .into_response();
    }
    if let Err(error) = store.claim_deployment(&id).await {
        let _ = session.close().await;
        let status = if matches!(error, StoreError::Conflict) {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        return (status, Json(json!({"error": error.to_string()}))).into_response();
    }
    let response = session
        .request(RpcRequest {
            id: 1,
            method: "deploy.plan".into(),
            params: serde_json::to_value(DeployPlanRequest {
                deployment_id: deployment.id.clone(),
                plan: request.plan,
                lease_seconds: request.lease_seconds,
            })
            .unwrap_or_else(|_| json!({})),
        })
        .await;
    let _ = session.close().await;
    match response {
        Ok(response) if response.error.is_none() => {
            let state = response
                .result
                .as_ref()
                .and_then(|value| value.get("state"))
                .and_then(serde_json::Value::as_str);
            if let Some(persisted_state) = state.and_then(node_deployment_state) {
                let _ = store.update_deployment_state(&id, persisted_state).await;
            }
            let deployment = store.deployment(&id).await.unwrap_or(deployment);
            (
                StatusCode::OK,
                Json(json!({"deployment": deployment, "node": response.result})),
            )
                .into_response()
        }
        Ok(response) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": response.error, "status": "degraded"})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": error.to_string(), "status": "degraded"})),
        )
            .into_response(),
    }
}

async fn deployment_node_status(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    deployment_node_control(
        &store,
        &id,
        "deploy.status",
        DeployIdRequest {
            deployment_id: id.clone(),
        },
    )
    .await
}

async fn cancel_deployment(
    State(store): State<Store>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    deployment_node_control(
        &store,
        &id,
        "deploy.cancel",
        DeployIdRequest {
            deployment_id: id.clone(),
        },
    )
    .await
}

#[derive(Debug, Deserialize)]
struct RenewDeploymentRequest {
    #[serde(default = "default_deployment_lease")]
    lease_seconds: u64,
}

async fn renew_deployment(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<RenewDeploymentRequest>,
) -> impl IntoResponse {
    deployment_node_control(
        &store,
        &id,
        "deploy.renew",
        DeployRenewRequest {
            deployment_id: id.clone(),
            lease_seconds: request.lease_seconds,
        },
    )
    .await
}

async fn deployment_node_control<T: Serialize>(
    store: &Store,
    id: &str,
    method: &str,
    params: T,
) -> Response {
    let managed = match store.is_managed_deployment(id).await {
        Ok(value) => value,
        Err(error) => return store_error(error),
    };
    if managed && method != "deploy.status" {
        return StatusCode::CONFLICT.into_response();
    }
    let (deployment, _server, mut session) = match deployment_node_session(store, id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let response = session
        .request(RpcRequest {
            id: 1,
            method: method.into(),
            params: serde_json::to_value(params).unwrap_or_else(|_| json!({})),
        })
        .await;
    let _ = session.close().await;
    match response {
        Ok(response) if response.error.is_none() => {
            if managed {
                return Json(json!({"deployment":deployment,"node":response.result}))
                    .into_response();
            }
            if let Some(state) = response
                .result
                .as_ref()
                .and_then(|value| value.get("state"))
                .and_then(serde_json::Value::as_str)
            {
                if let Some(persisted_state) = node_deployment_state(state) {
                    let _ = store.update_deployment_state(id, persisted_state).await;
                }
            }
            let deployment = store.deployment(id).await.unwrap_or(deployment);
            (
                StatusCode::OK,
                Json(json!({"deployment": deployment, "node": response.result})),
            )
                .into_response()
        }
        Ok(response) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": response.error, "status": "degraded"})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": error.to_string(), "status": "degraded"})),
        )
            .into_response(),
    }
}

async fn update_deployment_state(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<DeploymentStateRequest>,
) -> impl IntoResponse {
    if store.is_managed_deployment(&id).await.unwrap_or(true) {
        return StatusCode::CONFLICT.into_response();
    }
    match store.update_deployment_state(&id, &request.state).await {
        Ok(item) => (StatusCode::OK, Json(item)).into_response(),
        Err(error) => store_error(error),
    }
}

async fn run_events_json(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.run_events(&id).await {
        Ok(events) => (StatusCode::OK, Json(json!({ "items": events }))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn run_events_stream(
    State(store): State<Store>,
    Path(id): Path<String>,
    Query(query): Query<ReplayQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = store.run(&id).await {
        return store_error(error);
    }
    replay_stream(store, ReplayLog::Run(id), query, headers)
}

enum ReplayLog {
    Run(String),
    Job(String),
}

impl ReplayLog {
    async fn page(&self, store: &Store, after: i64, limit: i64) -> Result<Vec<(i64, Event)>> {
        fn encode(sequence: i64, value: impl Serialize) -> Result<(i64, Event)> {
            Ok((
                sequence,
                Event::default().id(sequence.to_string()).json_data(value)?,
            ))
        }
        match self {
            Self::Run(id) => store
                .run_event_page(id, after, limit)
                .await?
                .into_iter()
                .map(|row| encode(row.sequence, row))
                .collect(),
            Self::Job(id) => store
                .job_log_page(id, after, limit)
                .await?
                .into_iter()
                .map(|row| encode(row.sequence, row))
                .collect(),
        }
    }
}

fn replay_stream(store: Store, log: ReplayLog, query: ReplayQuery, headers: HeaderMap) -> Response {
    // EventSource keeps the original URL on reconnect, so its cursor supersedes ?after=.
    let mut sequence = match headers.get("last-event-id") {
        Some(raw) if !raw.is_empty() => match raw.to_str().ok().and_then(|s| s.parse::<i64>().ok())
        {
            Some(id) if id >= 0 => id,
            _ => return store_error(StoreError::InvalidValue("Last-Event-ID".into())),
        },
        _ => query.after.unwrap_or(-1).max(-1),
    };
    const PAGE: i64 = 16;
    let (sender, receiver) = mpsc::channel(16);
    tokio::spawn(async move {
        loop {
            let page = match log.page(&store, sequence, PAGE).await {
                Ok(page) => page,
                Err(error) => {
                    tracing::warn!(%error, "SSE replay interrupted");
                    return;
                }
            };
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
        }
    });
    Sse::new(ReceiverStream::new(receiver))
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[derive(Debug, Deserialize)]
struct TransitionRequest {
    state: RunState,
    #[serde(default)]
    message: String,
}

async fn list_run_checkpoints(
    State(store): State<Store>,
    Path(id): Path<String>,
    Query(query): Query<LimitQuery>,
) -> impl IntoResponse {
    let task = match store.task_for_run(&id).await {
        Ok(task) => task,
        Err(error) => return store_error(error),
    };
    let repository = match bare_repo_path(
        data_path().parent().unwrap_or_else(|| FsPath::new("data")),
        &task.repository_owner,
        &task.repository_name,
    ) {
        Ok(path) => path,
        Err(error) => return git_edit_error(error),
    };
    let head = match checkpoint_head(&repository, &id) {
        Ok(head) => head,
        Err(GitError::NotFound) => {
            return (StatusCode::OK, Json(json!({"head": null, "items": []}))).into_response()
        }
        Err(error) => return git_edit_error(error),
    };
    match checkpoint_history(&repository, &id, query.limit.unwrap_or(50) as usize) {
        Ok(items) => (StatusCode::OK, Json(json!({"head": head, "items": items}))).into_response(),
        Err(error) => git_edit_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct AcquireTakeoverRequest {
    #[serde(default = "default_issue_author")]
    holder: String,
    #[serde(default = "default_takeover_lease")]
    lease_seconds: u64,
}

#[derive(Debug, Deserialize)]
struct ReturnTakeoverRequest {
    #[serde(default = "default_issue_author")]
    holder: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    commit_id: Option<String>,
    #[serde(default)]
    diff_summary: String,
}

#[derive(Debug, Deserialize)]
struct LimitQuery {
    limit: Option<u64>,
}

fn default_takeover_lease() -> u64 {
    1800
}

async fn get_run_takeover(State(store): State<Store>, Path(id): Path<String>) -> impl IntoResponse {
    match store.run_takeover(&id).await {
        Ok(takeover) => (StatusCode::OK, Json(json!({"takeover": takeover}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn acquire_run_takeover(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<AcquireTakeoverRequest>,
) -> impl IntoResponse {
    match store
        .acquire_run_takeover(
            &uuid::Uuid::now_v7().to_string(),
            &id,
            &request.holder,
            request.lease_seconds,
        )
        .await
    {
        Ok(takeover) => (StatusCode::CREATED, Json(json!({"takeover": takeover}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn return_run_takeover(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<ReturnTakeoverRequest>,
) -> impl IntoResponse {
    match store
        .return_run_takeover(
            &id,
            &request.holder,
            &request.note,
            request.commit_id.as_deref(),
            &request.diff_summary,
        )
        .await
    {
        Ok(takeover) => (StatusCode::OK, Json(json!({"takeover": takeover}))).into_response(),
        Err(error) => store_error(error),
    }
}

async fn transition_run(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<TransitionRequest>,
) -> impl IntoResponse {
    match store
        .transition_run(&id, request.state, &request.message)
        .await
    {
        Ok(run) => (StatusCode::OK, Json(run)).into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(Debug, Deserialize)]
struct WorkflowRequest {
    #[serde(default = "default_workflow_action")]
    action: String,
    #[serde(default)]
    human_approved: bool,
    #[serde(default)]
    healthy: bool,
}

fn default_workflow_action() -> String {
    "advance".into()
}

async fn run_workflow(
    State(store): State<Store>,
    Path(id): Path<String>,
    Json(request): Json<WorkflowRequest>,
) -> impl IntoResponse {
    let run = match store.run(&id).await {
        Ok(run) => run,
        Err(error) => return store_error(error),
    };
    let task = match store.task_for_run(&id).await {
        Ok(task) => task,
        Err(error) => return store_error(error),
    };
    let (next, message) = match request.action.as_str() {
        "advance" => match run.state.as_str() {
            "Created" => (RunState::Queued, "workflow queued"),
            "Queued" => (RunState::Planning, "workflow planning"),
            "Planning" => (RunState::Working, "agent started"),
            "Working" => (RunState::PrCreated, "pull request created"),
            "PrCreated" => (RunState::Reviewing, "review started"),
            "Rework" => (RunState::Working, "agent resumed rework"),
            "Reviewing" => {
                return store_error(StoreError::InvalidValue(
                    "review approval requires the approve action".into(),
                ))
            }
            "Approved"
                if matches!(
                    task.merge_policy.as_str(),
                    "human_required" | "agent_plus_human"
                ) && !request.human_approved =>
            {
                return store_error(StoreError::InvalidValue(
                    "human approval is required before merge".into(),
                ));
            }
            "Approved" | "Merging" => {
                if run.state == "Approved" {
                    (RunState::Merging, "merge started")
                } else {
                    (RunState::Merged, "merged atomically")
                }
            }
            "Merged" => (RunState::Deploying, "deployment started"),
            "Deploying" => (RunState::Verifying, "health check started"),
            "Verifying" if request.healthy => (RunState::Succeeded, "health check passed"),
            "Verifying" => (RunState::VerifyFailed, "health check failed"),
            "VerifyFailed" => (RunState::RollingBack, "rollback started"),
            "RollingBack" => (RunState::RolledBack, "rollback completed"),
            _ => {
                return store_error(StoreError::InvalidTransition(format!(
                    "no workflow advance from {}",
                    run.state
                )))
            }
        },
        "approve" if run.state == "Reviewing" => (RunState::Approved, "review approved"),
        "request-changes" if run.state == "Reviewing" => {
            (RunState::Rework, "review requested changes")
        }
        "resolve-conflict" if run.state == "MergeConflict" => {
            (RunState::Rework, "conflict resolution requested")
        }
        "fail-health" if run.state == "Verifying" => {
            (RunState::VerifyFailed, "health check failed")
        }
        "rollback" if run.state == "VerifyFailed" => (RunState::RollingBack, "rollback started"),
        _ => {
            return store_error(StoreError::InvalidValue(
                "workflow action or current state".into(),
            ))
        }
    };
    match store.transition_run(&id, next, message).await {
        Ok(updated) if updated.state == "RolledBack" => {
            let follow_up_id = uuid::Uuid::now_v7().to_string();
            let follow_up = store
                .create_task(
                    &follow_up_id,
                    &CreateTaskInput {
                        owner: &task.repository_owner,
                        repository: &task.repository_name,
                        title: "Investigate failed deployment",
                        description:
                            "Automatically generated from a failed health check and rollback.",
                        mode: "single",
                        merge_policy: &task.merge_policy,
                        max_rework: task.max_rework as u8,
                    },
                )
                .await;
            match follow_up {
                Ok(follow_up) => (
                    StatusCode::OK,
                    Json(json!({"run": updated, "follow_up_task": follow_up})),
                )
                    .into_response(),
                Err(error) => store_error(error),
            }
        }
        Ok(updated) => (StatusCode::OK, Json(updated)).into_response(),
        Err(error) => store_error(error),
    }
}

fn store_error(error: StoreError) -> Response {
    let status = match &error {
        StoreError::NotFound => StatusCode::NOT_FOUND,
        StoreError::Conflict | StoreError::InvalidValue(_) => StatusCode::BAD_REQUEST,
        StoreError::InvalidTransition(_) => StatusCode::CONFLICT,
        StoreError::MergeConflict(paths) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error":"merge conflict", "paths":paths})),
            )
                .into_response();
        }
        StoreError::Database(_) | StoreError::InvalidMasterKey | StoreError::Encryption => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    (status, Json(json!({"error": error.to_string()}))).into_response()
}

async fn index() -> Response {
    match WebAssets::get("index.html") {
        Some(file) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            file.data,
        )
            .into_response(),
        None => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            "<h1>Jewel</h1>",
        )
            .into_response(),
    }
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
        Some(file) => ([(header::CONTENT_TYPE, "text/javascript")], file.data).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn logo() -> Response {
    match WebAssets::get("logo.svg") {
        Some(file) => ([(header::CONTENT_TYPE, "image/svg+xml")], file.data).into_response(),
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
    std::env::var_os("JEWEL_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data"))
        .join("jewel.db")
}

fn ensure_data_dir() -> Result<()> {
    let database_path = data_path();
    if let Some(parent) = database_path.parent() {
        std::fs::create_dir_all(parent).context("create Jewel data directory")?;
    }
    Ok(())
}

async fn backup(output: &FsPath) -> Result<()> {
    ensure_data_dir()?;
    if output.exists() {
        anyhow::bail!("backup destination already exists: {}", output.display());
    }
    std::fs::create_dir_all(output).context("create backup directory")?;
    let store = Store::connect(data_path()).await.context("open database")?;
    store.checkpoint().await.context("checkpoint database")?;
    std::fs::copy(data_path(), output.join("jewel.db")).context("copy database")?;
    let repos = data_path().parent().unwrap().join("repos");
    if repos.exists() {
        copy_dir_recursive(&repos, &output.join("repos"))?;
    }
    std::fs::write(
        output.join("manifest.json"),
        serde_json::to_vec_pretty(
            &json!({"format": 1, "database": "jewel.db", "repositories": repos.exists()}),
        )?,
    )?;
    println!("backup created at {}", output.display());
    Ok(())
}

async fn restore(input: &FsPath) -> Result<()> {
    let manifest = input.join("manifest.json");
    if !manifest.is_file() || !input.join("jewel.db").is_file() {
        anyhow::bail!("backup is missing manifest.json or jewel.db");
    }
    ensure_data_dir()?;
    let destination = data_path();
    let temporary = destination.with_extension("restore.tmp");
    std::fs::copy(input.join("jewel.db"), &temporary).context("stage database restore")?;
    std::fs::rename(&temporary, &destination).context("activate restored database")?;
    let repos = data_path().parent().unwrap().join("repos");
    if input.join("repos").exists() {
        copy_dir_recursive(&input.join("repos"), &repos)?;
    }
    println!("backup restored from {}", input.display());
    Ok(())
}

fn copy_dir_recursive(source: &FsPath, destination: &FsPath) -> Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

async fn doctor() -> Result<()> {
    let database_path = data_path();
    let data_dir = database_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let probe = data_dir.join(format!(".doctor-{}", uuid::Uuid::now_v7()));
    let writable = std::fs::create_dir_all(data_dir)
        .and_then(|_| std::fs::File::create_new(&probe))
        .and_then(|file| {
            drop(file);
            std::fs::remove_file(&probe)
        })
        .is_ok();
    let git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    let port = std::env::var("JEWEL_HTTP_PORT")
        .unwrap_or_else(|_| "3000".into())
        .parse::<u16>()?;
    let http = if TcpListener::bind(("127.0.0.1", port)).is_ok() {
        true
    } else {
        let response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()?
            .get(format!("http://127.0.0.1:{port}/readyz"))
            .send()
            .await;
        match response {
            Ok(response) if response.status().is_success() => response
                .json::<serde_json::Value>()
                .await
                .is_ok_and(|v| v["status"] == "ready"),
            _ => false,
        }
    };
    let checks = [
        ("git", git),
        ("data directory writable", writable),
        ("http port available or ready", http),
        ("web assets", WebAssets::get("index.html").is_some()),
    ];
    for (name, ok) in checks {
        println!("{name}: {}", if ok { "ok" } else { "failed" });
    }
    anyhow::ensure!(checks.iter().all(|(_, ok)| *ok), "doctor checks failed");
    Ok(())
}
