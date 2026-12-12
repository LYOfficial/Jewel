// SPDX-License-Identifier: GPL-3.0-or-later
//! API response conventions shared by HTTP handlers.
use serde::Serialize;
#[derive(Debug, Serialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub details: Option<serde_json::Value>,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn error_shape_is_stable() {
        let json = serde_json::to_string(&ApiError {
            code: "x".into(),
            message: "y".into(),
            details: None,
        })
        .unwrap();
        assert!(json.contains("code"));
    }
}
