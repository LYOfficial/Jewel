// SPDX-License-Identifier: GPL-3.0-or-later
//! One second of burst capacity. Only loaded hostnames own a bucket.
use axum::http::{header, HeaderMap, HeaderValue};
use std::{sync::Mutex, time::Instant};

#[derive(Default)]
pub(super) struct Bucket {
    rate: u32,
    state: Mutex<Option<(Instant, u64)>>,
}

impl Bucket {
    pub(super) fn new(rate: u32) -> Self {
        Self {
            rate,
            ..Self::default()
        }
    }

    pub(super) fn admit(&self, global: &Self, now: Instant) -> bool {
        // Lock order is always domain then global. A saturated domain cannot
        // consume another domain's share of the instance budget, or vice versa.
        self.take_if(now, || global.take_if(now, || true))
    }

    fn take_if(&self, now: Instant, allowed: impl FnOnce() -> bool) -> bool {
        if self.rate == 0 {
            return allowed();
        }
        let mut state = self.state.lock().unwrap();
        // Fixed-point tokens retain sub-request credit. At most a second of
        // refilling is useful and even u32::MAX * UNIT fits in u64.
        const UNIT: u64 = 1_000_000_000;
        let rate = u64::from(self.rate);
        let capacity = rate * UNIT;
        let (last, tokens) = state.unwrap_or((now, capacity));
        let elapsed = now
            .saturating_duration_since(last)
            .as_nanos()
            .min(UNIT.into()) as u64;
        let available = (tokens + rate * elapsed).min(capacity);
        if available < UNIT || !allowed() {
            return false;
        }
        *state = Some((last.max(now), available - UNIT));
        true
    }
}

#[derive(Default)]
pub(super) struct Hsts(Option<HeaderValue>);

impl Hsts {
    pub(super) fn new(seconds: Option<u32>) -> Self {
        Self(seconds.map(|s| HeaderValue::from_str(&format!("max-age={s}")).unwrap()))
    }

    pub(super) fn apply(&self, headers: &mut HeaderMap, secure: bool) {
        if !secure {
            headers.remove(header::STRICT_TRANSPORT_SECURITY);
        } else if let Some(value) = &self.0 {
            headers.insert(header::STRICT_TRANSPORT_SECURITY, value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn domains_share_only_the_global_budget_and_recover_fractionally() {
        let global = Bucket::new(3);
        let a = Bucket::new(2);
        let b = Bucket::new(2);
        let t = Instant::now();
        assert!(a.admit(&global, t));
        assert!(a.admit(&global, t));
        assert!(!a.admit(&global, t));
        assert!(b.admit(&global, t));
        assert!(!b.admit(&global, t));
        assert!(!a.admit(&global, t + Duration::from_millis(499)));
        assert!(b.admit(&global, t + Duration::from_millis(499)));
        assert!(!a.admit(&global, t + Duration::from_millis(500)));
        assert!(a.admit(&global, t + Duration::from_millis(667)));
        assert!(a.admit(&global, t + Duration::from_secs(1)));
        assert!(!a.admit(&global, t));
        assert!(!a.admit(&global, t + Duration::from_secs(1)));
    }

    #[test]
    fn disabled_limits_and_long_idle_periods_do_not_accumulate_extra_credit() {
        let unlimited = Bucket::default();
        let global = Bucket::new(1);
        let domain = Bucket::new(1);
        let t = Instant::now();
        for now in [t, t + Duration::from_secs(3600)] {
            assert!(unlimited.admit(&global, now));
            assert!(!unlimited.admit(&global, now));
            assert!(domain.admit(&unlimited, now));
            assert!(!domain.admit(&unlimited, now));
        }
    }

    #[test]
    fn hsts_can_be_inherited_overridden_or_explicitly_expired_only_on_tls() {
        let mut headers = HeaderMap::new();
        let name = header::STRICT_TRANSPORT_SECURITY;
        headers.insert(&name, HeaderValue::from_static("max-age=99"));
        Hsts::default().apply(&mut headers, true);
        assert_eq!(headers[&name], "max-age=99");
        headers.append(&name, HeaderValue::from_static("max-age=1"));
        Hsts::new(Some(600)).apply(&mut headers, true);
        assert_eq!(headers.get_all(&name).iter().count(), 1);
        assert_eq!(headers[&name], "max-age=600");
        Hsts::new(Some(0)).apply(&mut headers, true);
        assert_eq!(headers[&name], "max-age=0");
        Hsts::new(Some(600)).apply(&mut headers, false);
        assert!(!headers.contains_key(name));
    }
}
