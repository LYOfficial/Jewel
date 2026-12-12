// SPDX-License-Identifier: GPL-3.0-or-later
//! Workflow and job abstractions.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum JobKind {
    Presubmit,
    Postsubmit,
    Periodic,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn job_kinds_are_explicit() {
        assert_ne!(JobKind::Presubmit, JobKind::Postsubmit);
    }
}
