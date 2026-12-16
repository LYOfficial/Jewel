// SPDX-License-Identifier: GPL-3.0-or-later
use jewel_node::{decode_line, encode_line, NodeConnection, RpcRequest};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();
    let mut connection = NodeConnection::default();
    let result: anyhow::Result<()> = async {
        while let Some(line) = lines.next_line().await? {
            let response = match decode_line::<RpcRequest<serde_json::Value>>(&line) {
                Ok(request) => connection.dispatch(request).await,
                Err(error) => jewel_node::RpcResponse {
                    id: 0,
                    result: None,
                    error: Some(jewel_node::RpcError {
                        code: -32700,
                        message: error.to_string(),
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
