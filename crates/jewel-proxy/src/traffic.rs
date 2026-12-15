// SPDX-License-Identifier: GPL-3.0-or-later
//! Process-local statistics: only configured routes get a sample window.
use std::{collections::VecDeque, sync::Mutex, time::Duration};

const WINDOW: usize = 256;

#[derive(Clone, Copy, Default)]
pub struct Totals {
    pub requests: u64,
    pub errors_5xx: u64,
}

impl Totals {
    pub(super) fn observe(&mut self, failed: bool) {
        self.requests += 1;
        self.errors_5xx += u64::from(failed);
    }
}

pub struct Traffic {
    pub totals: Totals,
    pub samples: usize,
    pub p95_us: Option<u64>,
}

#[derive(Default)]
pub(super) struct Window(Mutex<(Totals, VecDeque<u64>)>);

impl Window {
    pub(super) fn observe(&self, failed: bool, elapsed: Duration) {
        let (totals, timings) = &mut *self.0.lock().unwrap();
        totals.observe(failed);
        if timings.len() == WINDOW {
            timings.pop_front();
        }
        timings.push_back(elapsed.as_micros() as u64);
    }

    pub(super) fn snapshot(&self) -> Traffic {
        let (totals, timings) = self.0.lock().unwrap().clone();
        let mut sorted = Vec::from(timings);
        let samples = sorted.len();
        let p95_us = (samples > 0).then(|| {
            *sorted
                .select_nth_unstable((samples * 95).div_ceil(100) - 1)
                .1
        });
        Traffic {
            totals,
            samples,
            p95_us,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_tracks_recent_headers_but_counters_retain_old_failures() {
        let window = Window::default();
        assert_eq!(window.snapshot().p95_us, None);
        for _ in 0..20 {
            window.observe(true, Duration::from_secs(1));
        }
        for us in (1..=256).rev() {
            window.observe(false, Duration::from_micros(us));
        }
        let snapshot = window.snapshot();
        assert_eq!(snapshot.p95_us, Some(244));
        assert_eq!(snapshot.samples, 256);
        assert_eq!(snapshot.totals.requests, 276);
        assert_eq!(snapshot.totals.errors_5xx, 20);
    }
}
