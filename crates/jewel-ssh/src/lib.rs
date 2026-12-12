// SPDX-License-Identifier: GPL-3.0-or-later
//! SSH pool abstractions. Commands remain argument arrays at this boundary.
use thiserror::Error;
#[derive(Debug, Error)]
pub enum SshError {
    #[error("empty command argument")]
    EmptyArgument,
}
pub fn validate_argv(argv: &[String]) -> Result<(), SshError> {
    if argv.iter().any(String::is_empty) {
        Err(SshError::EmptyArgument)
    } else {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_argument_arrays() {
        assert!(validate_argv(&["git".into()]).is_ok());
        assert!(validate_argv(&[String::new()]).is_err());
    }
}
