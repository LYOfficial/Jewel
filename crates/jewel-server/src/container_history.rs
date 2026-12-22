// SPDX-License-Identifier: GPL-3.0-or-later
//! Retain operator-requested Engine measurements, without a second SSH request.
use super::*;
use jewel_store::{ContainerSample, ContainerStats};

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn decode(value: &serde_json::Value) -> Option<ContainerStats> {
    // Null CPU and memory readings are meaningful. Missing fields are not.
    let fields = value.as_object()?;
    if fields.len() != 7
        || !["cpu", "memory", "limit", "rx", "tx", "read", "write"]
            .iter()
            .all(|key| fields.contains_key(*key))
    {
        return None;
    }
    let stats: ContainerStats = serde_json::from_value(value.clone()).ok()?;
    if stats.cpu.is_some_and(|v| !v.is_finite() || v < 0.0) {
        return None;
    }
    Some(stats)
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct ContainerHistory {
    server_id: String,
    #[schema(pattern = "^[0-9a-f]{64}$")]
    container_id: String,
    #[schema(max_items = 24)]
    items: Vec<ContainerSample>,
}

/// Recent successful stats reads on this deployment host, newest first. No Engine RPC.
#[utoipa::path(get, path = "/api/v1/servers/{id}/containers/{container}/stats-history",
    operation_id = "container_stats_history", tag = "Servers",
    responses((status = 200, body = ContainerHistory), (status = 400, description = "Invalid container ID or unexpected query"),
        (status = 404, description = "Unknown server"), (status = 409, description = "Deployment host not ready")))]
pub(super) async fn list(
    State(store): State<Store>,
    Path((id, container)): Path<(String, String)>,
    auth: server_access::Session,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Result<Response, Response> {
    let token = server_access::member_session(&auth, &headers)?;
    store
        .check_server_access(token, &id, ServerAccess::Operate)
        .await
        .map_err(store_error)?;
    if uri.query().is_some() || uri.path().contains('%') || !valid_id(&container) {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    let server = store.server(&id).await.map_err(store_error)?;
    if server.role != "deploy"
        || server.status != "ready"
        || server.host_key_confirmed != 1
        || server.host_key_fingerprint.trim().is_empty()
    {
        return Err(StatusCode::CONFLICT.into_response());
    }
    let items = store
        .container_history(token, &server, &container)
        .await
        .map_err(store_error)?;
    Ok(private_json(ContainerHistory {
        server_id: id,
        container_id: container,
        items,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_node_measurements() {
        let stats = json!({"cpu": null, "memory": null, "limit": null, "rx": u64::MAX, "tx": 1, "read": 0, "write": 1});
        assert_eq!(decode(&stats).unwrap().rx, u64::MAX);
        for key in stats.as_object().unwrap().keys() {
            let mut bad = stats.clone();
            bad.as_object_mut().unwrap().remove(key);
            assert!(decode(&bad).is_none());
            for value in [json!(-1), json!(true), json!("private")] {
                bad[key] = value;
                assert!(decode(&bad).is_none());
            }
        }
        let mut changed = stats;
        changed["cpu"] = json!(301.5);
        assert_eq!(decode(&changed).unwrap().cpu, Some(301.5));
        changed["extra"] = json!(0);
        assert!(decode(&changed).is_none());
    }
}
