// SPDX-License-Identifier: GPL-3.0-or-later
//! Stable event types for internal and external Agent sessions.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEvent {
    pub kind: String,
    pub summary: String,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn event_is_serializable() {
        assert!(serde_json::to_string(&AgentEvent {
            kind: "plan".into(),
            summary: "ok".into()
        })
        .is_ok());
    }
}
