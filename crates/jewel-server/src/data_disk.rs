// SPDX-License-Identifier: GPL-3.0-or-later
//! Measure the volume holding SQLite, independently of the SSH server pool.
use super::*;

#[derive(Serialize)]
pub(super) struct Sample {
    disk_available_bytes: Option<u64>,
    disk_total_bytes: Option<u64>,
    reserve_bytes: u64,
}

pub(super) fn sample() -> Sample {
    let data = &config::get().data;
    let stats = fs4::statvfs(&data.dir).ok();
    Sample {
        disk_available_bytes: stats.as_ref().map(fs4::FsStats::available_space),
        disk_total_bytes: stats.as_ref().map(fs4::FsStats::total_space),
        reserve_bytes: data.reserve_mib << 20,
    }
}

impl Sample {
    pub(super) fn unknown(&self) -> bool {
        self.disk_available_bytes.is_none()
    }

    pub(super) fn allows(&self, additional: u64) -> bool {
        self.disk_available_bytes
            .and_then(|n| n.checked_sub(self.reserve_bytes))
            .is_some_and(|remaining| remaining >= additional)
    }

    pub(super) fn low(&self) -> bool {
        self.disk_available_bytes.is_some_and(|free| {
            free < (2 << 30)
                || free < self.reserve_bytes
                || free.saturating_mul(10) < self.disk_total_bytes.unwrap_or_default()
        })
    }
}

pub(super) async fn report(auth: server_access::Session) -> Response {
    if !schedules::authorized(&auth) {
        return store_error(StoreError::Forbidden);
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(sample())).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_missing_capacity_pressure_and_admission() {
        let gib = 1 << 30;
        let mut s = Sample {
            disk_available_bytes: None,
            disk_total_bytes: Some(40 * gib),
            reserve_bytes: 2 * gib,
        };
        assert!(s.unknown() && !s.low() && !s.allows(0));
        s.disk_available_bytes = Some(4 * gib);
        assert!(!s.low() && s.allows(2 * gib) && !s.allows(2 * gib + 1));
        s.disk_available_bytes = Some(4 * gib - 1);
        assert!(s.low() && s.allows(0) && !s.allows(u64::MAX));
        s.disk_total_bytes = None;
        s.reserve_bytes = 5 * gib;
        assert!(s.low() && !s.allows(0));
        s.disk_available_bytes = Some(0);
        assert!(!s.unknown() && s.low() && !s.allows(0));
    }
}
