// SPDX-License-Identifier: GPL-3.0-or-later
//! Stdio node protocol types.
use serde::{Deserialize, Serialize};
#[derive(Debug, Serialize, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rpc_request_is_json() {
        assert!(serde_json::to_string(&RpcRequest {
            id: 1,
            method: "node.info".into()
        })
        .is_ok());
    }
}
