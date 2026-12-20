// SPDX-License-Identifier: GPL-3.0-or-later
//! Model profiles and gateway policy boundary.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum ModelProtocol {
    OpenAiCompatible,
    AnthropicCompatible,
    OpenAiResponses,
}

impl ModelProtocol {
    pub fn from_profile(value: &str) -> Option<Self> {
        match value {
            "openai_compatible" => Some(Self::OpenAiCompatible),
            "anthropic" => Some(Self::AnthropicCompatible),
            "openai_responses" => Some(Self::OpenAiResponses),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelScope {
    Instance,
    Organization,
    Repository,
    Personal,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdaptationStatus {
    Unadapted,
    Adapted,
    NeedsRetest,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct HarnessRef {
    pub id: String,
    pub version: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelProfile {
    #[serde(default)]
    pub base_url: String,
    /// Reference to an encrypted server-side secret, never the secret itself.
    #[serde(default)]
    pub api_key_ref: Option<String>,
    pub model: String,
    pub protocol: ModelProtocol,
    pub context_window: u32,
    pub max_output_tokens: u32,
    pub short_token_budget: u32,
    #[serde(default = "default_scope")]
    pub scope: ModelScope,
    #[serde(default)]
    pub harness: Option<HarnessRef>,
    #[serde(default = "default_adaptation_status")]
    pub adaptation_status: AdaptationStatus,
}

const fn default_scope() -> ModelScope {
    ModelScope::Instance
}

const fn default_adaptation_status() -> AdaptationStatus {
    AdaptationStatus::Unadapted
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct TokenBudget {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

#[derive(Debug, Clone, Eq, PartialEq, Error)]
pub enum BudgetError {
    #[error("model profile has an invalid limit")]
    InvalidProfile,
    #[error("requested output exceeds short token budget")]
    ShortTokenBudgetExceeded,
    #[error("requested output exceeds model output limit")]
    OutputLimitExceeded,
    #[error("input and output exceed model context window")]
    ContextWindowExceeded,
    #[error("gateway token is expired")]
    TokenExpired,
    #[error("gateway token is bound to a different run")]
    TokenRunMismatch,
    #[error("gateway token does not allow this model")]
    TokenModelMismatch,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct GatewayToken {
    pub value: String,
    pub run_id: String,
    pub model: String,
    pub expires_at_unix: i64,
    pub input_budget: u32,
    pub output_budget: u32,
    pub used_input: u32,
    pub used_output: u32,
}

impl GatewayToken {
    pub fn issue(
        run_id: &str,
        model: &str,
        now_unix: i64,
        ttl_seconds: i64,
        input_budget: u32,
        output_budget: u32,
    ) -> Result<Self, BudgetError> {
        if run_id.trim().is_empty() || model.trim().is_empty() || ttl_seconds <= 0 {
            return Err(BudgetError::InvalidProfile);
        }
        let bytes: [u8; 32] = rand::random();
        Ok(Self {
            value: URL_SAFE_NO_PAD.encode(bytes),
            run_id: run_id.to_owned(),
            model: model.to_owned(),
            expires_at_unix: now_unix.saturating_add(ttl_seconds),
            input_budget,
            output_budget,
            used_input: 0,
            used_output: 0,
        })
    }

    pub fn authorize(
        &mut self,
        run_id: &str,
        model: &str,
        now_unix: i64,
        budget: TokenBudget,
    ) -> Result<(), BudgetError> {
        if now_unix >= self.expires_at_unix {
            return Err(BudgetError::TokenExpired);
        }
        if self.run_id != run_id {
            return Err(BudgetError::TokenRunMismatch);
        }
        if self.model != model {
            return Err(BudgetError::TokenModelMismatch);
        }
        let input = self
            .used_input
            .checked_add(budget.input_tokens)
            .ok_or(BudgetError::ContextWindowExceeded)?;
        let output = self
            .used_output
            .checked_add(budget.output_tokens)
            .ok_or(BudgetError::ContextWindowExceeded)?;
        if input > self.input_budget || output > self.output_budget {
            return Err(BudgetError::ShortTokenBudgetExceeded);
        }
        self.used_input = input;
        self.used_output = output;
        Ok(())
    }
}

impl ModelProfile {
    pub fn validate(&self) -> Result<(), BudgetError> {
        if self.model.trim().is_empty()
            || self.context_window == 0
            || self.max_output_tokens == 0
            || self.short_token_budget == 0
            || self.max_output_tokens > self.context_window
            || self.short_token_budget > self.max_output_tokens
        {
            return Err(BudgetError::InvalidProfile);
        }
        Ok(())
    }
    pub fn validate_budget(&self, budget: TokenBudget) -> Result<(), BudgetError> {
        self.validate()?;
        if budget.output_tokens > self.short_token_budget {
            return Err(BudgetError::ShortTokenBudgetExceeded);
        }
        if budget.output_tokens > self.max_output_tokens {
            return Err(BudgetError::OutputLimitExceeded);
        }
        if budget
            .input_tokens
            .checked_add(budget.output_tokens)
            .is_none()
            || budget.input_tokens + budget.output_tokens > self.context_window
        {
            return Err(BudgetError::ContextWindowExceeded);
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocols_are_distinct() {
        assert_eq!(
            ModelProtocol::from_profile("openai_responses"),
            Some(ModelProtocol::OpenAiResponses)
        );
        assert_eq!(ModelProtocol::from_profile("unknown"), None);
        assert_eq!(ModelProtocol::from_profile("revoked"), None);
        assert_ne!(
            ModelProtocol::OpenAiCompatible,
            ModelProtocol::AnthropicCompatible
        );
    }
    #[test]
    fn budget_is_checked_before_provider_call() {
        let p = ModelProfile {
            base_url: "http://mock".into(),
            api_key_ref: None,
            model: "offline".into(),
            protocol: ModelProtocol::OpenAiCompatible,
            context_window: 100,
            max_output_tokens: 40,
            short_token_budget: 20,
            scope: ModelScope::Instance,
            harness: None,
            adaptation_status: AdaptationStatus::Unadapted,
        };
        assert!(p
            .validate_budget(TokenBudget {
                input_tokens: 70,
                output_tokens: 20
            })
            .is_ok());
        assert_eq!(
            p.validate_budget(TokenBudget {
                input_tokens: 1,
                output_tokens: 21
            }),
            Err(BudgetError::ShortTokenBudgetExceeded)
        );
        assert_eq!(
            p.validate_budget(TokenBudget {
                input_tokens: 90,
                output_tokens: 20
            }),
            Err(BudgetError::ContextWindowExceeded)
        );
    }

    #[test]
    fn short_lived_token_is_bound_to_run_and_budget() {
        let mut token = GatewayToken::issue("run-1", "offline", 100, 60, 10, 20).unwrap();
        assert!(token
            .authorize(
                "run-1",
                "offline",
                120,
                TokenBudget {
                    input_tokens: 5,
                    output_tokens: 10,
                }
            )
            .is_ok());
        assert_eq!(
            token.authorize(
                "run-2",
                "offline",
                120,
                TokenBudget {
                    input_tokens: 1,
                    output_tokens: 1,
                }
            ),
            Err(BudgetError::TokenRunMismatch)
        );
        assert_eq!(
            token.authorize(
                "run-1",
                "offline",
                170,
                TokenBudget {
                    input_tokens: 1,
                    output_tokens: 1,
                }
            ),
            Err(BudgetError::TokenExpired)
        );
    }
}
