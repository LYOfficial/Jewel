// SPDX-License-Identifier: GPL-3.0-or-later
use super::StoreError;

pub(super) fn validate(repository: &str) -> Result<(), StoreError> {
    jewel_core::registry::valid_repository(repository)
        .then_some(())
        .ok_or_else(|| StoreError::InvalidValue("registry repository".into()))
}
