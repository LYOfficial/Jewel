// SPDX-License-Identifier: GPL-3.0-or-later
//! Only explicitly constructed errors may carry diagnostics out of the API.
//! In particular, never copy extractor text, which can quote submitted secrets.
use super::*;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub(super) struct ApiError {
    /// Stable machine identifier. Match this rather than parsing the message.
    #[schema(pattern = "^[a-z][a-z0-9_]{0,95}$")]
    code: String,
    #[schema(min_length = 1)]
    message: String,
    details: ErrorDetails,
    /// Compatibility diagnostic for existing clients and translation catalogs.
    #[schema(min_length = 1)]
    error: String,
}

#[derive(Serialize, ToSchema)]
pub(super) struct ErrorDetails {
    #[schema(minimum = 400, maximum = 599)]
    http_status: u16,
}

#[derive(Serialize)]
struct Envelope<T> {
    #[serde(flatten)]
    problem: ApiError,
    // Keep authorized snapshots at the original location, exactly once.
    #[serde(flatten)]
    extra: T,
}

#[derive(Clone)]
struct PublicError;

fn category(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        408 => "request_timeout",
        409 => "conflict",
        413 => "payload_too_large",
        415 => "unsupported_media_type",
        422 => "invalid_fields",
        428 => "precondition_required",
        429 => "too_many_requests",
        500 => "internal_server_error",
        502 => "bad_gateway",
        503 => "service_unavailable",
        504 => "gateway_timeout",
        507 => "insufficient_storage",
        _ => "request_failed",
    }
}

fn identifier(status: StatusCode, diagnostic: &str) -> &str {
    match diagnostic {
        "authentication required" => "authentication_required",
        "invalid credentials" => "invalid_credentials",
        "password change required" => "password_change_required",
        "此账号没有有效的注册邀请" => "oauth_invitation_required",
        "注册邀请已使用或本地名称不可用" => "oauth_registration_conflict",
        "session expired" => "session_expired",
        "session token required" => "session_token_required",
        "record already exists" => "record_exists",
        "record not found" => "record_not_found",
        "repository not found" => "repository_not_found",
        "branch changed while editing" => "branch_changed",
        "compare-and-swap update rejected" => "reference_changed",
        "file path is occupied" => "path_occupied",
        "merge conflict" => "merge_conflict",
        "remote node exited with status 127" => "node_not_installed",
        "remote node channel closed" => "node_channel_closed",
        "无法读取服务器身份，请检查地址、端口和 SSH 服务。" => {
            "ssh_identity_unavailable"
        }
        "SSH 登录失败，请检查用户名、登录方式和凭据。" => "ssh_login_failed",
        "无法连接 SSH 服务器。" => "ssh_connection_failed",
        "无法写入专用公钥，请检查用户目录权限。" => "ssh_key_install_failed",
        "专用密钥验证失败，请检查服务器是否允许公钥登录。" => {
            "ssh_key_verification_failed"
        }
        "非受管资源不可操作" => "unmanaged_resource",
        "请输入完整容器名确认" => "container_confirmation_required",
        "镜像清单已变化，请重新预览" => "image_inventory_changed",
        "部署机拒绝操作或 Docker Engine 请求失败，请刷新清单" => {
            "docker_request_failed"
        }
        "部署机连接中断，请刷新确认实际状态" => "docker_connection_lost",
        "submitted workflows cannot request secrets" => "workflow_secrets_forbidden",
        "trust_level must be presubmit, postsubmit, or periodic" => "invalid_trust_level",
        "model provider rejected request" => "provider_rejected",
        "model provider unavailable" => "provider_unavailable",
        "invalid model provider response" => "invalid_provider_response",
        "artifact relay failed" => "artifact_relay_failed",
        s if s.starts_with("invalid value: ") => "invalid_value",
        s if s.starts_with("invalid run transition: ") => "invalid_transition",
        s if s.len() <= 96
            && s.starts_with(|c: char| c.is_ascii_lowercase())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') =>
        {
            s
        }
        _ => category(status),
    }
}

pub(super) fn with(status: StatusCode, diagnostic: &str, extra: impl Serialize) -> Response {
    let code = identifier(status, diagnostic);
    let problem = ApiError {
        code: code.into(),
        message: if diagnostic == code {
            code.replace('_', " ")
        } else {
            diagnostic.into()
        },
        details: ErrorDetails {
            http_status: status.as_u16(),
        },
        error: diagnostic.into(),
    };
    (
        status,
        axum::Extension(PublicError),
        Json(Envelope { problem, extra }),
    )
        .into_response()
}

pub(super) fn response(status: StatusCode, diagnostic: &str) -> Response {
    with(status, diagnostic, ())
}

/// Replace unmarked failures without ever consuming or parsing their body.
/// Preserve authentication challenges, Allow, Retry-After and CORS headers.
pub(super) fn normalize(response: &mut Response) {
    let status = response.status();
    if !status.is_client_error() && !status.is_server_error() {
        return;
    }
    if response.extensions().get::<PublicError>().is_none() {
        let replacement = self::response(status, category(status));
        *response.body_mut() = replacement.into_body();
        let headers = response.headers_mut();
        headers.remove(header::CONTENT_LENGTH);
        headers.remove(header::CONTENT_ENCODING);
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
}

pub(super) fn git(error: &GitError) -> String {
    match error {
        GitError::Operation(reason)
            if !matches!(
                reason.as_str(),
                "commit history too large"
                    | "diff is too large to display"
                    | "file is too large to display"
            ) =>
        {
            "git_operation_failed".into()
        }
        GitError::MergeConflict(_) => "merge conflict".into(),
        _ => error.to_string(),
    }
}

pub(super) fn workflow(error: jewel_actions::WorkflowError) -> String {
    use jewel_actions::WorkflowError::*;
    // YAML errors, job names, action references and matrix expressions can
    // contain arbitrary values. Provide a category without quoting the input.
    match error {
        InvalidYaml(_) => "invalid_workflow_yaml",
        NoJobs => "workflow_missing_jobs",
        NoSteps(_) | EmptyStep { .. } => "workflow_missing_steps",
        UnsupportedAction(_) => "unsupported_action",
        UnsupportedTrigger(_) => "unsupported_trigger",
        DependencyCycle(_) => "workflow_dependency_cycle",
        UnknownDependency { .. } => "workflow_unknown_dependency",
        InvalidMatrix { .. } | InvalidMatrixAxis { .. } => "invalid_workflow_matrix",
        MatrixTooLarge { .. } | TooManyJobs | PlanTooLarge => "run_workflow_limit",
        Unsupported { reason, .. } if reason.starts_with("unknown matrix axis ") => {
            "workflow_missing_matrix_axis"
        }
        Unsupported { .. } => "unsupported_workflow",
        MultipleCheckout(_) => "multiple_checkout_steps",
    }
    .into()
}
