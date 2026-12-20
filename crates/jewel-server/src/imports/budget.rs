// SPDX-License-Identifier: GPL-3.0-or-later
//! One job owns the budget. Pending imports share it with committed trees.
use super::{provider::Diagnostic, SIZE_ERROR};
use anyhow::{ensure, Result};
use std::sync::Mutex;

pub(super) struct Budget {
    bytes: Mutex<Bytes>,
    per_repo: u64,
}

struct Bytes {
    remaining: u64,
    in_flight: u64,
}

impl Budget {
    pub(super) fn new(remaining: u64, per_repo: u64) -> Self {
        Self {
            bytes: Mutex::new(Bytes {
                remaining,
                in_flight: 0,
            }),
            per_repo,
        }
    }

    pub(super) fn start(&self) -> Charge<'_> {
        Charge {
            budget: self,
            staged: 0,
        }
    }

    // Other in-flight transfers can shrink or fail. Their live samples must
    // not invalidate an estimate before this repository even starts fetching.
    pub(super) fn limit(&self) -> u64 {
        self.per_repo.min(self.bytes.lock().unwrap().remaining)
    }
}

pub(super) struct Charge<'a> {
    budget: &'a Budget,
    staged: u64,
}

impl Charge<'_> {
    // Replace the previous sample under one lock. On overflow return the
    // losing transfer's bytes immediately so both contenders cannot lose.
    pub(super) fn sample(&mut self, bytes: u64) -> Result<()> {
        let mut state = self.budget.bytes.lock().unwrap();
        state.in_flight -= std::mem::take(&mut self.staged);
        ensure!(
            bytes <= self.budget.per_repo && bytes <= state.remaining - state.in_flight,
            Diagnostic(SIZE_ERROR)
        );
        state.in_flight += bytes;
        self.staged = bytes;
        Ok(())
    }

    // Call immediately after a successful publish, with no intervening await.
    pub(super) fn commit(mut self) {
        let mut state = self.budget.bytes.lock().unwrap();
        state.remaining -= self.staged;
        state.in_flight -= std::mem::take(&mut self.staged);
    }
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        if self.staged != 0 {
            self.budget.bytes.lock().unwrap().in_flight -= self.staged;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_samples_refund_failure_and_keep_committed_bytes() -> Result<()> {
        let pool = Budget::new(100, 65);
        let (mut a, mut b) = (pool.start(), pool.start());
        assert!(a.sample(66).is_err());
        a.sample(50)?;
        b.sample(50)?;
        assert_eq!(pool.limit(), 65);
        assert!(a.sample(60).is_err());
        b.sample(60)?;
        b.commit();
        assert_eq!(pool.limit(), 40);
        drop(a);
        let mut c = pool.start();
        assert!(c.sample(41).is_err());
        c.sample(40)?;
        c.sample(12)?;
        let mut d = pool.start();
        d.sample(28)?;
        drop(c);
        d.sample(40)?;
        d.commit();
        assert!(pool.start().sample(1).is_err());
        Ok(())
    }
}
