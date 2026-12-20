// SPDX-License-Identifier: GPL-3.0-or-later
//! Dedicated, single-use delivery of a repository credential. Never route this
//! through the general Docker RPC or the server operator permission check.
use super::*;
use jewel_core::registry::{pull_repository, valid_digest, valid_operation};
use jewel_store::{
    registry_pulls::{PullReceipt, PullRequest},
    ServerRecord,
};
use registries::Object;
use serde_json::Value;

#[derive(Serialize, utoipa::ToSchema)]
struct RegistryDestination {
    server_id: String,
    name: String,
    repository: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct RegistryPullHistory {
    targets: Vec<RegistryDestination>,
    items: Vec<PullReceipt>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RegistryPullCheck {}

fn response(data: impl Serialize) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(data)).into_response()
}

fn conflict() -> Response {
    api_error::response(StatusCode::CONFLICT, "registry_pull_changed")
}

fn failure(error: StoreError) -> Response {
    match error {
        StoreError::Conflict => conflict(),
        other => store_error(other),
    }
}

fn unavailable() -> Response {
    api_error::response(StatusCode::BAD_GATEWAY, "registry_node_unavailable")
}

fn ready(server: &ServerRecord, target: &config::RegistryTarget) -> bool {
    server.id == target.server_id
        && server.host_key_confirmed == 1
        && server.host_key_fingerprint == target.fingerprint
        && server.role == "deploy"
        && server.status == "ready"
}

/// List explicitly authorized destinations, pending pulls and recent results.
#[utoipa::path(get, path="/api/v1/admin/registry-pulls", operation_id="list_registry_pulls", tag="Administration",
    responses((status=200, body=RegistryPullHistory)))]
pub(super) async fn list(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let catalog = store.registries(session).await.map_err(failure)?;
    let items = store
        .registry_pull_history(session)
        .await
        .map_err(failure)?;
    let mut targets = Vec::new();
    for target in &config::get().deploy.registry_targets {
        // Pending operations remain checkable without a registry credential.
        if !catalog
            .items
            .iter()
            .any(|item| item.repository == target.repository)
            && !items.iter().any(|item| {
                item.state == "pending"
                    && item.repository == target.repository
                    && item.server_id == target.server_id
            })
        {
            continue;
        }
        let server = match store.server(&target.server_id).await {
            Ok(s) if ready(&s, target) => s,
            Ok(_) | Err(StoreError::NotFound) => continue,
            Err(e) => return Err(failure(e)),
        };
        match store.server_rotation(&server.id, session, true).await {
            Ok(keys) if keys.other.is_none() => targets.push(RegistryDestination {
                server_id: server.id,
                name: server.name,
                repository: target.repository.clone(),
            }),
            Ok(_) | Err(StoreError::NotFound) => continue,
            Err(e) => return Err(failure(e)),
        }
    }
    Ok(response(RegistryPullHistory { targets, items }))
}

/// Read the durable receipt without connecting to the target.
#[utoipa::path(get, path="/api/v1/admin/registry-pulls/{operation_id}", operation_id="get_registry_pull", tag="Administration",
    responses((status=200, body=PullReceipt),(status=404)))]
pub(super) async fn read(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .registry_pull(session, &id)
        .await
        .map(response)
        .map_err(failure)
}

struct Connection {
    server: ServerRecord,
    key: Vec<u8>,
    node: NodeSession,
    _guard: probes::Guard,
    _access: tokio::sync::OwnedRwLockReadGuard<()>,
}

async fn connect(
    store: &Store,
    session: &str,
    id: &str,
    repository: &str,
) -> Result<Connection, Response> {
    let target = config::get()
        .deploy
        .registry_targets
        .iter()
        .find(|t| t.server_id == id && t.repository == repository)
        .ok_or_else(|| store_error(StoreError::Forbidden))?;
    let guard = probes::Guard::acquire(id).ok_or_else(conflict)?;
    let access = server_revocation::access(id).ok_or_else(conflict)?;
    let server = store.server(id).await.map_err(failure)?;
    if !ready(&server, target) {
        return Err(conflict());
    }
    let options = enrollment::managed_options(store, &server)
        .await
        .map_err(failure)?;
    let key = options.managed_revision().ok_or_else(conflict)?.to_vec();
    store.check_admin_session(session).await.map_err(failure)?;
    let mut node = NodeSession::connect_deployment(options)
        .await
        .map_err(|_| unavailable())?;
    let info = node
        .request_object(
            RpcRequest {
                id: 1,
                method: "node.info".into(),
                params: json!({}),
            },
            Duration::from_secs(30),
        )
        .await;
    if !info.is_ok_and(|v| v["registry_pull"] == 1) {
        let _ = timeout(Duration::from_secs(2), node.close()).await;
        return Err(unavailable());
    }
    Ok(Connection {
        server,
        key,
        node,
        _guard: guard,
        _access: access,
    })
}

fn identity(receipt: &PullReceipt) -> Value {
    json!({"operation_id":receipt.operation_id,"server_id":receipt.server_id,
        "repository":receipt.repository,"digest":receipt.digest,"version":receipt.version})
}

fn outcome<'a>(receipt: &PullReceipt, result: &'a Value) -> Option<(&'a str, Option<&'a str>)> {
    let state = result["state"].as_str()?;
    let image_id = match state {
        "verified" => Some(result["image_id"].as_str().filter(|id| valid_digest(id))?),
        "failed" => None,
        _ => return None,
    };
    let mut expected = identity(receipt);
    expected["state"] = json!(state);
    expected["image_id"] = json!(image_id);
    (expected == *result).then_some((state, image_id))
}

// A lost, partial or mismatched response cannot establish failure or success.
// Keep the durable pending row for an explicit status-only exchange.
async fn exchange(
    store: &Store,
    session: &str,
    mut connection: Connection,
    receipt: PullReceipt,
    credentials: Option<(String, String)>,
) -> Result<Response, Response> {
    let mut params = identity(&receipt);
    let (method, seconds) = match credentials {
        Some((username, secret)) => {
            params["username"] = Value::String(username);
            params["secret"] = Value::String(secret);
            ("registry.pull", 130)
        }
        None => ("registry.status", 15),
    };
    let result = connection
        .node
        .request_object(
            RpcRequest {
                id: 2,
                method: method.into(),
                params,
            },
            Duration::from_secs(seconds),
        )
        .await
        .ok();
    let _ = timeout(Duration::from_secs(2), connection.node.close()).await;
    if let Some((state, image_id)) = result.as_ref().and_then(|v| outcome(&receipt, v)) {
        store
            .finish_registry_pull(&receipt, state, image_id)
            .await
            .map_err(failure)?;
    }
    store
        .registry_pull(session, &receipt.operation_id)
        .await
        .map(response)
        .map_err(failure)
}

/// Admit one digest-pinned pull on a dedicated deployment host. Never retries.
#[utoipa::path(post, path="/api/v1/admin/registry-pulls", operation_id="start_registry_pull", tag="Administration",
    request_body=PullRequest, responses((status=200, body=PullReceipt),(status=400),(status=404),(status=409),
    (status=413),(status=422),(status=502,description="Node unavailable or incompatible")))]
pub(super) async fn start(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Json(request): Json<PullRequest>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    if !request.confirm
        || !valid_operation(&request.operation_id)
        || !valid_digest(&request.digest)
        || !pull_repository(&request.repository)
    {
        return Err(api_error::response(
            StatusCode::BAD_REQUEST,
            "invalid_registry_pull",
        ));
    }
    let catalog = store.registries(session).await.map_err(failure)?;
    if catalog.revision != request.revision
        || !catalog
            .items
            .iter()
            .any(|i| i.repository == request.repository && i.version == request.version)
    {
        return Err(conflict());
    }
    let master = configured_master_key().map_err(failure)?;
    let connection = connect(&store, session, &request.server_id, &request.repository).await?;
    let admission = store
        .admit_registry_pull(
            session,
            &request,
            &connection.server,
            &connection.key,
            &master,
        )
        .await;
    let grant = match admission {
        Ok(grant) => grant,
        Err(error) => {
            let _ = timeout(Duration::from_secs(2), connection.node.close()).await;
            return Err(failure(error));
        }
    };
    exchange(
        &store,
        session,
        connection,
        grant.receipt,
        Some((grant.username, grant.secret)),
    )
    .await
}

/// Resolve a pending operation using only the node journal. Fence a late delivery if absent.
#[utoipa::path(post, path="/api/v1/admin/registry-pulls/{operation_id}/check", operation_id="check_registry_pull", tag="Administration",
    request_body=RegistryPullCheck, responses((status=200, body=PullReceipt),(status=404),(status=409),
    (status=413),(status=422),(status=502)))]
pub(super) async fn check(
    State(store): State<Store>,
    auth: server_access::Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(_): Json<Object<RegistryPullCheck>>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let receipt = store.registry_pull(session, &id).await.map_err(failure)?;
    if receipt.state != "pending" {
        return Ok(response(receipt));
    }
    let connection = connect(&store, session, &receipt.server_id, &receipt.repository).await?;
    if let Err(error) = store
        .check_registry_target(session, &receipt, &connection.server, &connection.key)
        .await
    {
        let _ = timeout(Duration::from_secs(2), connection.node.close()).await;
        return Err(failure(error));
    }
    exchange(&store, session, connection, receipt, None).await
}
