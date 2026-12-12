// SPDX-License-Identifier: GPL-3.0-or-later
//! Model profiles and gateway policy boundary.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ModelProtocol {
    OpenAiCompatible,
    AnthropicCompatible,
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
}
