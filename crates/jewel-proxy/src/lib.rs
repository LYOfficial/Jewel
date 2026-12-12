// SPDX-License-Identifier: GPL-3.0-or-later
//! Proxy engine abstraction; the default proxy is disabled until configured.
pub trait ProxyEngine {
    fn name(&self) -> &'static str;
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Disabled;
    impl ProxyEngine for Disabled {
        fn name(&self) -> &'static str {
            "disabled"
        }
    }
    #[test]
    fn engine_boundary_is_stable() {
        assert_eq!(Disabled.name(), "disabled");
    }
}
