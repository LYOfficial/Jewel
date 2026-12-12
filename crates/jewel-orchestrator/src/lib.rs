// SPDX-License-Identifier: GPL-3.0-or-later
//! Run orchestration composes the domain, Git, node and Agent services.
pub use jewel_core::{transition, DomainError, RunState};
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reexports_domain_transition() {
        assert!(transition(RunState::Created, RunState::Queued).is_ok());
    }
}
