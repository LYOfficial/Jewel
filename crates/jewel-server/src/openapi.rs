// SPDX-License-Identifier: GPL-3.0-or-later
//! The CLI and HTTP endpoint use the same registrations as the live router.
use super::*;
use axum::extract::DefaultBodyLimit;
use utoipa::openapi::{
    path::{ParameterBuilder, ParameterIn},
    schema::{AdditionalProperties, Schema},
    security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityRequirement, SecurityScheme},
    AllOfBuilder, Content, OpenApi, Ref, RefOr, Required, Response as ResponseDoc,
};
use utoipa::{PartialSchema, ToSchema};
use utoipa_axum::{
    router::{OpenApiRouter, UtoipaMethodRouterExt},
    routes,
};

// Each routes! expansion creates a path, schemas and a method router. Keep
// the debug-build stack bounded even on Windows as the contract grows.
fn oauth_routes(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(routes!(oauth::links))
        .routes(routes!(oauth::unlink).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(oauth::settings))
        .routes(routes!(oauth::configure).layer(DefaultBodyLimit::max(32 * 1024)))
        .routes(routes!(oauth::providers))
        .routes(routes!(oauth::start).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(oauth::finish).layer(DefaultBodyLimit::max(16 * 1024)))
}

fn import_routes(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(routes!(imports::authorizations))
        .routes(routes!(imports::revoke))
        .routes(routes!(imports::discover).layer(DefaultBodyLimit::max(16 * 1024)))
        .routes(routes!(imports::preview).layer(DefaultBodyLimit::max(64 * 1024)))
        .routes(routes!(imports::list, imports::submit).layer(DefaultBodyLimit::max(64 * 1024)))
        .routes(routes!(imports::report))
        .routes(routes!(imports::events))
        .routes(routes!(imports::cancel))
}

fn registry_routes(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(
            routes!(registry_pulls::list, registry_pulls::start).layer(DefaultBodyLimit::max(4096)),
        )
        .routes(routes!(registry_pulls::read))
        .routes(routes!(registry_pulls::check).layer(DefaultBodyLimit::max(4096)))
}

fn accounts_and_servers(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(routes!(auth_status))
        .routes(routes!(auth_me))
        .routes(routes!(login::sign_in).layer(axum::Extension(login::Attempts::default())))
        .routes(routes!(login::sign_out))
        .routes(routes!(auth_change_password))
        .routes(routes!(git_ssh::list, git_ssh::add).layer(DefaultBodyLimit::max(16 * 1024)))
        .routes(routes!(git_ssh::remove))
        .routes(
            routes!(enrollment::list_keys, enrollment::save_key)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .routes(routes!(enrollment::remove_key))
        .routes(
            routes!(registries::list, registries::change).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .routes(routes!(list_servers, create_server).layer(DefaultBodyLimit::max(128 * 1024)))
        .routes(routes!(server_access::worker_readiness))
        .routes(routes!(enrollment::identity).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(probes::history))
        .routes(routes!(probes::manual))
        .routes(routes!(server_rotation::handle).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(server_revocation::handle).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(enrollment::install_node).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(enrollment::prepare_worker).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(enrollment::update_node).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(server_docker).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(container_history::list))
        .routes(
            routes!(git_tokens::list, git_tokens::issue).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .routes(routes!(git_tokens::revoke))
        .routes(
            routes!(git_tokens::agents, git_tokens::issue_agent)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .routes(routes!(git_tokens::revoke_agent))
        .routes(routes!(list_users, create_user))
        .routes(routes!(server_access::invite))
        .routes(routes!(server_access::search_audit).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(server_access::admin_usage))
        .routes(routes!(data_disk::report))
        .routes(routes!(server_access::edit_server).layer(DefaultBodyLimit::max(16 * 1024)))
        .routes(
            routes!(
                server_access::permissions,
                server_access::replace_grant,
                server_access::update_grant
            )
            .layer(DefaultBodyLimit::max(4096)),
        )
}

fn dashboard_routes(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(routes!(instance_status).layer(tower_http::compression::CompressionLayer::new()))
        .routes(routes!(audit).layer(DefaultBodyLimit::max(16 * 1024)))
        .routes(routes!(model_usage))
        .routes(routes!(list_adaptation_reports))
        .routes(routes!(adaptation::plan, adaptation::start).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(adaptation::cancel))
        .routes(routes!(adaptation::choose).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(run_child_diff))
        .routes(routes!(run_edit_snapshot))
        .routes(routes!(bootstrap).layer(tower_http::compression::CompressionLayer::new()))
        .routes(routes!(notifications))
        .routes(routes!(read_notifications).layer(DefaultBodyLimit::max(16384)))
        .routes(routes!(run_children))
        .routes(routes!(proxy::list, proxy::create).layer(DefaultBodyLimit::max(256 * 1024)))
        .routes(routes!(proxy::change).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(proxy::proposals))
        .routes(routes!(proxy::deployment_sites))
        .routes(routes!(releases::get, releases::bind).layer(DefaultBodyLimit::max(16 * 1024)))
        .routes(routes!(releases::preview).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(releases::decide).layer(DefaultBodyLimit::max(16 * 1024)))
        .routes(routes!(releases::inspect).layer(DefaultBodyLimit::max(16 * 1024)))
}

fn deployment_routes(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(
            routes!(list_deployments, create_deployment).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .routes(routes!(get_deployment))
        .routes(routes!(deployment_follow_up::rollback_changes))
        .routes(
            routes!(
                deployment_follow_up::deployment_investigation,
                deployment_follow_up::start_investigation
            )
            .layer(DefaultBodyLimit::max(4096)),
        )
        .routes(routes!(generate_deployment_plan).layer(DefaultBodyLimit::max(512 * 1024)))
        .routes(routes!(execute_deployment).layer(DefaultBodyLimit::max(1024 * 1024)))
        .routes(routes!(update_deployment_state).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(deployment_node_status))
        .routes(routes!(cancel_deployment))
        .routes(routes!(renew_deployment).layer(DefaultBodyLimit::max(4096)))
}

fn workflows(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(
            routes!(workflow_values::list, workflow_values::write)
                .layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .routes(routes!(workflow_values::remove))
        .routes(routes!(workflow_values::preview))
        .routes(routes!(workflow_values::revoke))
        .routes(routes!(schedules::list, schedules::start).layer(DefaultBodyLimit::max(16384)))
        .routes(routes!(schedules::stop))
        .routes(routes!(pushes::list, pushes::start).layer(DefaultBodyLimit::max(16384)))
        .routes(routes!(pushes::stop))
        .routes(
            routes!(workflow_dispatch::list, workflow_dispatch::start)
                .layer(DefaultBodyLimit::max(16384)),
        )
        .routes(routes!(agents::dispatch))
        .routes(routes!(list_run_jobs, create_run_jobs))
        .routes(routes!(get_job))
        .routes(routes!(get_job_attempts))
        .routes(routes!(get_check_preview))
        .routes(routes!(execute_job).layer(DefaultBodyLimit::max(32 * 1024)))
        .routes(routes!(get_job_logs))
        .routes(routes!(list_job_artifacts, upload_job_artifact))
        .routes(routes!(download_job_artifact))
        .routes(routes!(job_logs_stream))
        .routes(routes!(run_events_json))
        .routes(routes!(run_events_stream))
        .routes(routes!(update_job_state).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(cancel_job).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(retry_job).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(preview_group_retry, retry_group).layer(DefaultBodyLimit::max(32 * 1024)))
}

fn gateway_and_tasks(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(routes!(list_models, create_model))
        .routes(routes!(model_recipients))
        .routes(routes!(model_probe::probe).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(server_access::revoke_personal_model).layer(DefaultBodyLimit::max(4096)))
        .routes(
            routes!(
                server_access::gateway_budget,
                server_access::set_gateway_budget
            )
            .layer(DefaultBodyLimit::max(4096)),
        )
        .routes(routes!(issue_model_token).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(revoke_model_token))
        .routes(routes!(model_chat))
        .routes(routes!(list_tasks, create_task))
        .routes(routes!(create_task_run))
        .routes(routes!(get_task))
        .routes(routes!(create_run))
        .routes(routes!(list_runs))
        .routes(routes!(get_run))
        .routes(routes!(transition_run).layer(DefaultBodyLimit::max(16384)))
        .routes(routes!(run_workflow).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(run_models))
}

fn handoffs(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(routes!(checkpoints::append))
        .routes(routes!(checkpoints::history))
        .routes(routes!(checkpoints::replay))
        .routes(routes!(agents::guide).layer(DefaultBodyLimit::max(8192)))
        .routes(routes!(get_run_takeover, acquire_run_takeover).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(return_run_takeover).layer(DefaultBodyLimit::max(256 * 1024)))
        .routes(routes!(release_run_takeover).layer(DefaultBodyLimit::max(16384)))
        .routes(routes!(agents::workspace::list).layer(DefaultBodyLimit::max(16384)))
        .routes(routes!(agents::workspace::file).layer(DefaultBodyLimit::max(1024 * 1024)))
        .routes(routes!(agents::workspace::commit).layer(DefaultBodyLimit::max(256 * 1024)))
}

fn pull_checks(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(
            routes!(workflow_checks::list, workflow_checks::dispatch)
                .layer(DefaultBodyLimit::max(16384)),
        )
        .routes(
            routes!(
                workflow_checks::watch::get_watch,
                workflow_checks::watch::start
            )
            .layer(DefaultBodyLimit::max(16384)),
        )
        .routes(routes!(workflow_checks::watch::stop))
        .routes(routes!(merge_pool::status))
        .routes(routes!(imports::history))
        .routes(
            routes!(merge_pool::configuration, merge_pool::confirm)
                .layer(DefaultBodyLimit::max(32 * 1024)),
        )
}

fn repositories(router: OpenApiRouter<Store>) -> OpenApiRouter<Store> {
    router
        .routes(routes!(list_organizations, create_organization))
        .routes(routes!(server_access::roster, server_access::set_role))
        .routes(
            routes!(
                server_access::organization_teams,
                server_access::save_organization_team
            )
            .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .routes(routes!(list_repositories, create_repository))
        .routes(routes!(repository_rename::rename).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(repository_trash::list))
        .routes(routes!(repository_trash::state))
        .routes(routes!(repository_trash::trash).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(repository_trash::restore).layer(DefaultBodyLimit::max(4096)))
        .routes(
            routes!(default_branch::preview, default_branch::change)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .routes(
            routes!(webhooks::list_webhooks, webhooks::add_webhook)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .routes(routes!(webhooks::webhook_action).layer(DefaultBodyLimit::max(4096)))
        .routes(routes!(webhooks::webhook_history))
        .routes(
            routes!(server_access::set_repository_visibility).layer(DefaultBodyLimit::max(4096)),
        )
        .routes(
            routes!(
                server_access::repository_members,
                server_access::set_repository_role
            )
            .layer(DefaultBodyLimit::max(4096)),
        )
        .routes(routes!(repository_tree))
        .routes(routes!(repository_blob))
        .routes(routes!(code_search::search).layer(DefaultBodyLimit::max(8192)))
        .routes(routes!(repository_commits))
        .routes(routes!(repository_branches, repository_branch))
        .routes(routes!(repository_tags, repository_tag_edit).layer(DefaultBodyLimit::max(32768)))
        .routes(routes!(repository_commit))
        .routes(routes!(repository_new_file).layer(DefaultBodyLimit::max(8192)))
        .routes(
            routes!(repository_models, set_repository_models)
                .layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .routes(routes!(coding_options))
        .routes(
            routes!(path_approvals::get_policy, path_approvals::set_policy)
                .layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .routes(routes!(list_issues, create_issue))
        .routes(routes!(get_issue, update_issue))
        .routes(routes!(change_issue_link))
        .routes(routes!(list_issue_comments, create_issue_comment))
        .routes(routes!(list_pull_requests, create_pull_request))
        .routes(
            routes!(get_pull_request, update_pull_request).layer(DefaultBodyLimit::max(640 * 1024)),
        )
        .routes(routes!(pull_request_diff))
        .routes(
            routes!(path_approvals::team_diff, path_approvals::sign_team)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .routes(routes!(list_reviews, create_review))
        .routes(routes!(merge_pull_request).layer(DefaultBodyLimit::max(4096)))
}

pub(super) fn routes() -> (Router<Store>, OpenApi) {
    let router = accounts_and_servers(OpenApiRouter::default());
    let router = oauth_routes(router);
    let router = registry_routes(router);
    let router = import_routes(router);
    let router = dashboard_routes(router);
    let router = deployment_routes(router);
    let router = workflows(router);
    let router = gateway_and_tasks(router);
    let router = handoffs(router);
    let router = pull_checks(router);
    let (router, mut api) = repositories(router).split_for_parts();
    api.info = utoipa::openapi::Info::new("Jewel Forge", env!("CARGO_PKG_VERSION"));
    api.info.description = Some("Forge API subset. Use a human session after the initial password change. Git tokens do not authorize API requests. See docs/API.md for additional routes and authorization rules.".into());
    let components = api.components.get_or_insert_default();
    components
        .schemas
        .insert("ApiError".into(), api_error::ApiError::schema());
    components
        .schemas
        .insert("ErrorDetails".into(), api_error::ErrorDetails::schema());
    // utoipa 6 does not propagate deny_unknown_fields to tagged enum variants.
    // Externally tagged LinkTarget also accepts exactly one key in serde.
    for name in [
        "TagRequest",
        "PullRequestChange",
        "RepositoryModels",
        "LinkTarget",
        "KeyInput",
        "EnrollmentLogin",
        "KeyRotationRequest",
        "ServerRevocationRequest",
        "RegistryChange",
        "UpdateNode",
    ] {
        if let Some(RefOr::T(Schema::OneOf(variants))) = components.schemas.get_mut(name) {
            for variant in &mut variants.items {
                if let RefOr::T(Schema::Object(object)) = variant {
                    object.additional_properties =
                        Some(Box::new(AdditionalProperties::FreeForm(false)));
                }
            }
        }
    }
    components.add_security_scheme(
        "session",
        SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
    );
    components.add_security_scheme(
        "gateway",
        SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("x-jewel-gateway-token"))),
    );
    api.security = Some(vec![SecurityRequirement::new(
        "session",
        Vec::<String>::new(),
    )]);
    for (path, item) in &mut api.paths.paths {
        // Declare each required capture once per path.
        for name in path
            .split('/')
            .filter_map(|s| s.strip_prefix('{')?.strip_suffix('}'))
        {
            item.parameters.get_or_insert_default().push(
                ParameterBuilder::new()
                    .name(name)
                    .parameter_in(ParameterIn::Path)
                    .required(Required::True)
                    .schema(Some(if name == "sequence" {
                        i64::schema()
                    } else {
                        String::schema()
                    }))
                    .build()
                    .into(),
            );
        }
        for operation in [
            &mut item.get,
            &mut item.post,
            &mut item.put,
            &mut item.patch,
        ]
        .into_iter()
        .flatten()
        {
            // Option<T> would also document a JSON null. These handlers accept
            // an absent body but require an object whenever one is provided.
            if matches!(
                operation.operation_id.as_deref(),
                Some("merge_pull_request" | "create_run" | "probe" | "dispatch_agent")
            ) {
                if let Some(RefOr::T(body)) = &mut operation.request_body {
                    body.required = Some(Required::False);
                }
            }
            if !super::public_api(path) {
                let responses = &mut operation.responses.responses;
                for (status, description) in [
                    ("401", "Authentication required"),
                    (
                        "403",
                        "Permission denied or initial password change required",
                    ),
                ] {
                    responses
                        .entry(status.to_string())
                        .or_insert_with(|| ResponseDoc::new(description).into());
                }
            } else if matches!(
                path.as_str(),
                "/api/v1/oauth/start" | "/api/v1/oauth/finish"
            ) {
                // Login omits the bearer; linking requires the original session.
                operation.security = Some(vec![
                    SecurityRequirement::default(),
                    SecurityRequirement::new("session", Vec::<String>::new()),
                ]);
            } else {
                operation.security = Some(vec![]);
            }
            let responses = &mut operation.responses.responses;
            responses.entry("default".into()).or_insert_with(|| {
                ResponseDoc::new("Other HTTP errors, including request rejection").into()
            });
            for (status, response) in responses {
                let RefOr::T(response) = response else {
                    continue;
                };
                if response.description.is_empty() {
                    response.description = status
                        .parse::<StatusCode>()
                        .ok()
                        .and_then(|s| s.canonical_reason())
                        .unwrap_or("Response")
                        .into();
                }
                if status == "default" || status.starts_with(['4', '5']) {
                    let base = Ref::from_schema_name("ApiError");
                    let content = response
                        .content
                        .entry("application/json".into())
                        .or_insert_with(|| Content::default().into());
                    if let RefOr::T(content) = content {
                        // A conflict snapshot or audit receipt extends the common error.
                        content.schema = Some(match content.schema.take() {
                            Some(extra) => RefOr::T(Schema::AllOf(
                                AllOfBuilder::new().item(base).item(extra).build(),
                            )),
                            None => base.into(),
                        });
                    }
                }
            }
        }
    }
    (router, api)
}

#[derive(Serialize, ToSchema)]
pub(super) struct Items<T> {
    pub items: Vec<T>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct TokenReceipt<T> {
    pub item: T,
    /// Returned once. Only valid for Git transport.
    pub token: String,
}

#[derive(Serialize, ToSchema)]
pub(super) struct LoginReceipt {
    pub token: String,
    #[serde(flatten)]
    pub identity: jewel_store::AuthUserRecord,
}

#[derive(Serialize, ToSchema)]
pub(super) struct AuthStatus {
    pub setup_required: bool,
    pub login_available: bool,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Identity {
    pub identity: Option<jewel_store::AuthUserRecord>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct PasswordReceipt {
    pub user: jewel_store::UserRecord,
    pub must_change_password: bool,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Invitation {
    pub user: jewel_store::UserRecord,
    pub initial_password: String,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub(super) enum DeploymentList {
    Page(jewel_store::DeploymentPage),
    Full(FullDeployments),
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FullDeployments {
    pub items: Vec<jewel_store::DeploymentRecord<Option<String>>>,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub(super) enum IssueList {
    Page(jewel_store::IssuePage),
    Full(FullIssues),
}

// An empty summary page must not also validate as a full list in oneOf.
#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FullIssues {
    pub items: Vec<jewel_store::IssueRecord>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Tree {
    pub items: Vec<jewel_git::TreeEntry>,
    pub r#ref: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty_repository: Option<bool>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Blob {
    pub content: String,
    pub r#ref: String,
    pub path: String,
}

#[derive(Serialize, ToSchema)]
pub(super) struct History {
    pub head: String,
    pub items: Vec<jewel_git::CommitSummary>,
    pub more: bool,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Branches {
    pub items: Vec<jewel_git::BranchSummary>,
    pub initial_branch: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct Tags {
    pub items: Vec<jewel_git::TagSummary>,
    pub more: bool,
}

#[derive(Serialize, ToSchema)]
pub(super) struct TagReceipt {
    pub name: String,
    pub object_id: String,
}

#[derive(Serialize, ToSchema)]
pub(super) struct ChildPatch {
    pub role: String,
    pub source_oid: String,
    pub target_oid: String,
    pub files: Vec<jewel_git::DiffFile>,
    pub patch: String,
}

#[derive(Serialize, ToSchema)]
pub(super) struct RunEditSnapshot {
    pub attempt: String,
    pub base: String,
    pub role: String,
    pub path: String,
    pub content: String,
    /// One-based inclusive line pairs in the resulting file.
    #[schema(schema_with = line_ranges)]
    pub ranges: Vec<[usize; 2]>,
    pub sha256: String,
}

fn line_ranges() -> utoipa::openapi::schema::Array {
    use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, Type};
    let line = ObjectBuilder::new()
        .schema_type(Type::Integer)
        .minimum(Some(1));
    let pair = ArrayBuilder::new()
        .items(line)
        .min_items(Some(2))
        .max_items(Some(2));
    ArrayBuilder::new()
        .items(pair)
        .max_items(Some(1024))
        .build()
}

#[derive(Serialize, ToSchema)]
pub(super) struct EditSnapshot {
    pub path: String,
    /// Null if the file is missing or unavailable within the shared snapshot budget.
    #[schema(required = true)]
    pub content: Option<String>,
    #[schema(required = true)]
    pub mode: Option<&'static str>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct EditConflictItem {
    #[serde(flatten)]
    pub destination: EditSnapshot,
    /// Set only when the destination was verified free at current_head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<EditSnapshot>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct EditConflict {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<EditConflictItem>>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct MergeConflict<'a> {
    /// Only present for a Git merge conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths: Option<&'a [String]>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct PullDetail {
    #[serde(flatten)]
    pub pull: jewel_store::PullRequestRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication: Option<jewel_store::PullPublication>,
}

#[derive(Serialize, ToSchema)]
pub(super) struct PullDiff {
    pub pr_id: String,
    pub edit_revision: i64,
    #[serde(flatten)]
    pub diff: jewel_git::DiffSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_approvals: Option<path_approvals::Preview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<MergeMethod>)]
    pub merge_method: Option<String>,
}
