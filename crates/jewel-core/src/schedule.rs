// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded UTC cron subset shared by workflow discovery and durable scheduling.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Schedule {
    minute: u8,
    step: u8,
    hour: Option<u8>,
}

impl Schedule {
    pub fn parse(text: &str) -> Option<Self> {
        fn number(s: &str, max: u8) -> Option<u8> {
            if s.len() > 2 || !s.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            s.parse().ok().filter(|&n| n <= max)
        }
        if text.len() > 64 || text.chars().any(char::is_control) {
            return None;
        }
        let mut fields = text.split_ascii_whitespace();
        let (minute, step) = match fields.next()? {
            "*" => (0, 1),
            s if s.starts_with("*/") => (0, number(&s[2..], 59).filter(|&n| n > 0)?),
            s => (number(s, 59)?, 60),
        };
        let hour = match fields.next()? {
            "*" => None,
            s => Some(number(s, 23)?),
        };
        fields
            .eq(["*", "*", "*"])
            .then_some(Self { minute, step, hour })
    }

    /// First matching minute strictly after `now`. Steps restart each hour.
    pub fn next_after(self, now: i64) -> i64 {
        let start = now.div_euclid(60) + 1;
        for candidate in start..=start + 1440 {
            let minute = candidate.rem_euclid(60) as u8;
            let hour = candidate.div_euclid(60).rem_euclid(24) as u8;
            if self.hour.is_none_or(|h| h == hour)
                && minute >= self.minute
                && (minute - self.minute).is_multiple_of(self.step)
            {
                return candidate * 60;
            }
        }
        unreachable!("each schedule matches at least once per UTC day")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advances_strictly_and_restarts_steps_at_the_hour() {
        for (cron, now, next) in [
            ("0 0 * * *", 0, 86400),
            ("* * * * *", 59, 60),
            ("*/17 * * * *", 50 * 60, 51 * 60),
            ("*/17 * * * *", 51 * 60, 3600),
            ("*/15 23 * * *", 86399, 86400 + 23 * 3600),
            ("03 01 * * *", 0, 3780),
        ] {
            assert_eq!(Schedule::parse(cron).unwrap().next_after(now), next);
        }
    }
}
