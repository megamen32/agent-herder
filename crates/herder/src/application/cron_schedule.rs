//! Pure shared cron parser and calendar calculation; no authority or storage.
use chrono::{DateTime, Datelike, Timelike, Utc};

type Result<T> = std::result::Result<T, &'static str>;

pub fn parse_cron(expression: &str) -> std::result::Result<CronSchedule, &'static str> {
    CronSchedule::parse(expression)
}

pub struct CronSchedule {
    fields: [CronField; 5],
}

impl CronSchedule {
    pub(super) fn parse(expression: &str) -> std::result::Result<Self, &'static str> {
        let parts: Vec<&str> = expression.split_whitespace().collect();
        if parts.len() != 5 {
            return Err("invalid_cron");
        }
        let minute = CronField::parse(parts[0], 0, 59)?;
        let hour = CronField::parse(parts[1], 0, 23)?;
        let day = CronField::parse(parts[2], 1, 31)?;
        let month = CronField::parse(parts[3], 1, 12)?;
        let weekday = CronField::parse(parts[4], 0, 6)?;
        Ok(Self {
            fields: [minute, hour, day, month, weekday],
        })
    }

    pub fn next_fire(
        &self,
        after_unix_ms: u64,
        timezone: &str,
    ) -> std::result::Result<u64, &'static str> {
        if timezone != "UTC" {
            return Err("invalid_timezone");
        }
        let start = DateTime::<Utc>::from_timestamp_millis(
            i64::try_from(after_unix_ms).map_err(|_| "invalid_timer")?,
        )
        .ok_or("invalid_timer")?;
        let mut candidate = start
            .with_second(0)
            .and_then(|t| t.with_nanosecond(0))
            .ok_or("invalid_timer")?;
        if candidate <= start {
            candidate += chrono::Duration::minutes(1);
        }
        for _ in 0..(366 * 24 * 60) {
            if self.fields[1].contains(candidate.hour())
                && self.fields[0].contains(candidate.minute())
                && self.fields[3].contains(candidate.month())
                && (self.fields[2].contains(candidate.day())
                    || self.dom_dow_union_matches(candidate))
            {
                return u64::try_from(candidate.timestamp_millis()).map_err(|_| "invalid_timer");
            }
            candidate += chrono::Duration::minutes(1);
        }
        Err("invalid_cron")
    }

    pub(super) fn dom_dow_union_matches(&self, t: DateTime<Utc>) -> bool {
        let day_restricted = self.fields[2] != CronField::wildcard(1, 31);
        let dow_restricted = self.fields[4] != CronField::wildcard(0, 6);
        day_restricted
            && dow_restricted
            && (self.fields[2].contains(t.day())
                || self.fields[4].contains(t.weekday().num_days_from_sunday()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CronField {
    bits: u128,
    wildcard: bool,
}

impl CronField {
    pub(super) fn parse(raw: &str, min: u32, max: u32) -> std::result::Result<Self, &'static str> {
        let mut bits = 0u128;
        let mut any = false;
        for part in raw.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => {
                    let step: u32 = step.parse().map_err(|_| "invalid_cron")?;
                    if step == 0 {
                        return Err("invalid_cron");
                    }
                    (range, step)
                }
                None => (part, 1),
            };
            let (start, end) = if range == "*" {
                (min, max)
            } else if let Some((start, end)) = range.split_once('-') {
                let start: u32 = start.parse().map_err(|_| "invalid_cron")?;
                let end: u32 = end.parse().map_err(|_| "invalid_cron")?;
                (start, end)
            } else {
                let value: u32 = range.parse().map_err(|_| "invalid_cron")?;
                (value, value)
            };
            if start < min || end > max || start > end {
                return Err("invalid_cron");
            }
            let mut value = start;
            while value <= end {
                bits |= 1u128 << value;
                any = true;
                value = value.saturating_add(step);
            }
        }
        if !any {
            return Err("invalid_cron");
        }
        Ok(Self {
            bits,
            wildcard: raw == "*",
        })
    }

    pub(super) fn contains(&self, value: u32) -> bool {
        self.bits & (1u128 << value) != 0
    }

    pub(super) fn wildcard(min: u32, max: u32) -> Self {
        let mut bits = 0u128;
        for value in min..=max {
            bits |= 1u128 << value;
        }
        Self {
            bits,
            wildcard: true,
        }
    }
}

pub(crate) fn next_cron_fire(now: u64, expression: &str, timezone: &str) -> Result<u64> {
    parse_cron(expression)?.next_fire(now, timezone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_schedule_is_portable_and_strictly_after_observation() {
        let schedule = parse_cron("*/15 * * * *").unwrap();
        assert_eq!(schedule.next_fire(0, "UTC"), Ok(900_000));
        assert_eq!(next_cron_fire(900_000, "*/15 * * * *", "UTC"), Ok(1_800_000));
        assert_eq!(schedule.next_fire(0, "not-UTC"), Err("invalid_timezone"));
        assert!(parse_cron("*/0 * * * *").is_err());
        assert!(parse_cron("61 * * * *").is_err());
    }
}
