// SPDX-License-Identifier: GPL-3.0-or-later
use jewel_node::{decode_line, encode_line, NodeConnection, RpcRequest};
use serde::{
    de::{IgnoredAny, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[cfg(target_os = "linux")]
mod worker_identity;

// Value collapses repeated keys. Count the original entries without copying
// the credential strings, and compare against the parsed map before dispatch.
fn field_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    struct Count;
    impl<'de> Visitor<'de> for Count {
        type Value = usize;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("RPC parameters object")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<usize, M::Error> {
            let mut count = 0;
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                count += 1;
            }
            Ok(count)
        }
    }
    deserializer.deserialize_map(Count)
}

fn request(line: &str) -> Option<RpcRequest> {
    let rpc = decode_line::<RpcRequest>(line).ok()?;
    if matches!(rpc.method.as_str(), "registry.pull" | "registry.status") {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RegistryLine {
            #[serde(rename = "id")]
            _id: IgnoredAny,
            #[serde(rename = "method")]
            _method: IgnoredAny,
            #[serde(deserialize_with = "field_count")]
            params: usize,
        }
        if !line.trim_start().starts_with('{')
            || decode_line::<RegistryLine>(line).ok()?.params != rpc.params.as_object()?.len()
        {
            return None;
        }
    }
    Some(rpc)
}

fn main() -> anyhow::Result<()> {
    // Change credentials before creating any runtime threads or consuming RPC input.
    let worker = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [] => None,
        #[cfg(target_os = "linux")]
        [mode] if mode == "worker" => Some(worker_identity::enter()?),
        _ => anyhow::bail!("unsupported node operation"),
    };
    serve(worker)
}

#[tokio::main]
async fn serve(worker: Option<bool>) -> anyhow::Result<()> {
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();
    let mut connection = NodeConnection::default();
    let result: anyhow::Result<()> = async {
        while let Some(line) = lines.next_line().await? {
            let decoded = request(&line);
            drop(line);
            let response = match decoded {
                Some(request) if worker.is_some() && request.method == "worker.identity" => {
                    jewel_node::RpcResponse {
                        id: request.id,
                        result: Some(serde_json::json!({"unprivileged":worker})),
                        error: None,
                    }
                }
                Some(request)
                    if worker == Some(false)
                        && !matches!(request.method.as_str(), "node.info" | "node.health") =>
                {
                    anyhow::bail!("worker preparation required");
                }
                Some(request) => connection.dispatch(request).await,
                None => jewel_node::RpcResponse {
                    id: 0,
                    result: None,
                    error: Some(jewel_node::RpcError {
                        code: -32700,
                        message: "invalid JSON-RPC line".into(),
                    }),
                },
            };
            stdout.write_all(encode_line(&response)?.as_bytes()).await?;
            stdout.flush().await?;
        }
        Ok(())
    }
    .await;
    connection.shutdown().await;
    result
}

#[test]
fn registry_rejects_duplicate_wire_fields_before_dispatch() {
    let line = r#"{"id":1,"method":"registry.pull","params":{"operation_id":"op","server_id":"server","repository":"repo","digest":"digest","version":"v","username":"user","secret":"s"}}"#;
    assert!(request(line).is_some());
    for duplicate in [r#""repository":"other","#, r#""\u0073ecret":"other","#] {
        assert!(request(
            &line.replace("\"operation_id\"", &format!("{duplicate}\"operation_id\""))
        )
        .is_none());
    }
}
