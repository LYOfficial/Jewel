// SPDX-License-Identifier: GPL-3.0-or-later
//! Model profiles and gateway policy boundary.
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum ModelProtocol {
    OpenAiCompatible,
    AnthropicCompatible,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelProfile {
    pub model: String,
    pub protocol: ModelProtocol,
    pub context_window: u32,
    pub max_output_tokens: u32,
    pub short_token_budget: u32,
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
        assert_ne!(
            ModelProtocol::OpenAiCompatible,
            ModelProtocol::AnthropicCompatible
        );
    }
    #[test]
    fn budget_is_checked_before_provider_call() {
        let p = ModelProfile {
            model: "offline".into(),
            protocol: ModelProtocol::OpenAiCompatible,
            context_window: 100,
            max_output_tokens: 40,
            short_token_budget: 20,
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
}
