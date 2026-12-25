//! The span of time a question names. Pure.
use chrono::{DateTime, Days, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat};

/// From is inside the span, to is the first moment after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub from_ms: i64,
    pub to_ms: i64,
}

impl Window {
    /// Nothing when neither end is given. A date alone is a whole UTC day, also as the end.
    pub fn parse(from: Option<&str>, to: Option<&str>) -> Result<Option<Self>, &'static str> {
        if from.is_none() && to.is_none() {
            return Ok(None);
        }
        let from_ms = from.map(|text| moment(text, false).ok_or("invalid_time")).transpose()?.unwrap_or(0);
        let to_ms = to.map(|text| moment(text, true).ok_or("invalid_time")).transpose()?.unwrap_or(i64::MAX);
        if from_ms >= to_ms {
            return Err("invalid_time");
        }
        Ok(Some(Self { from_ms, to_ms }))
    }

    pub fn contains(self, at_ms: i64) -> bool {
        self.from_ms <= at_ms && at_ms < self.to_ms
    }

    /// Whether a session alive between these moments can have worked in the span.
    /// Whether a session could have worked in the span, by the dates its list gives. A date that is
    /// missing or unreadable rules nothing out.
    pub fn may_touch(self, created: Option<&str>, updated: Option<&str>) -> bool {
        let ms = |text: Option<&str>| text.and_then(|text| moment(text, false));
        self.touches(ms(created).unwrap_or(i64::MIN), ms(updated).unwrap_or(i64::MAX))
    }

    pub fn touches(self, created_ms: i64, updated_ms: i64) -> bool {
        created_ms < self.to_ms && updated_ms >= self.from_ms
    }
}

fn moment(text: &str, end: bool) -> Option<i64> {
    let text = text.trim();
    if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let day = if end { day.checked_add_days(Days::new(1))? } else { day };
        return Some(day.and_time(NaiveTime::MIN).and_utc().timestamp_millis());
    }
    let text = text.replacen(' ', "T", 1);
    if let Ok(time) = DateTime::parse_from_rfc3339(&text) {
        return Some(time.timestamp_millis());
    }
    let zoned = text.strip_suffix(['Z', 'z']).map_or_else(|| text.clone(), |bare| format!("{bare}+00:00"));
    if let Ok(time) = DateTime::parse_from_str(&zoned, "%Y-%m-%dT%H:%M%:z") {
        return Some(time.timestamp_millis());
    }
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(&text, format).ok())
        .map(|time| time.and_utc().timestamp_millis())
}

/// Seconds are enough to find the place again.
pub fn iso(at_ms: i64) -> Option<String> {
    DateTime::from_timestamp_millis(at_ms).map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(text: &str) -> i64 {
        DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis()
    }

    #[test]
    fn table_dates_of_a_list_rule_a_session_out() {
        let day = Window { from_ms: ms("2026-12-13T00:00:00Z"), to_ms: ms("2026-12-14T00:00:00Z") };
        for (created, updated, expected) in [
            (None, None, true),
            (Some("garbled"), Some("garbled"), true),
            (Some("2026-12-10T00:00:00Z"), Some("2026-12-20T00:00:00Z"), true),
            (None, Some("2026-12-12T23:59:59Z"), false),
            (None, Some("2026-12-13T00:00:00Z"), true),
            (Some("2026-12-14T00:00:00Z"), None, false),
            (Some("2026-12-13T23:59:59.5Z"), None, true),
        ] {
            assert_eq!(day.may_touch(created, updated), expected, "{created:?} {updated:?}");
        }
    }

    #[test]
    fn table_moments_a_person_or_an_agent_writes() {
        for (text, end, expected) in [
            ("2026-12-13", false, Some("2026-12-13T00:00:00Z")),
            ("2026-12-13", true, Some("2026-12-14T00:00:00Z")),
            ("2026-12-13T06:00:00Z", true, Some("2026-12-13T06:00:00Z")),
            ("2026-12-13T09:09:00+03:00", false, Some("2026-12-13T06:09:00Z")),
            ("2026-12-13T09:09+03:00", false, Some("2026-12-13T06:09:00Z")),
            ("2026-12-13T06:09Z", false, Some("2026-12-13T06:09:00Z")),
            ("2026-12-13 06:09", false, Some("2026-12-13T06:09:00Z")),
            ("2026-12-13T06:09:30", false, Some("2026-12-13T06:09:30Z")),
            (" 2026-12-13 ", false, Some("2026-12-13T00:00:00Z")),
            ("13.12", false, None),
            ("2026-02-30", false, None),
            ("", false, None),
        ] {
            assert_eq!(moment(text, end), expected.map(ms), "{text}");
        }
    }

    #[test]
    fn table_spans() {
        assert_eq!(Window::parse(None, None), Ok(None));
        assert_eq!(Window::parse(Some("2026-12-14"), Some("2026-12-13")), Err("invalid_time"));
        assert_eq!(Window::parse(Some("yesterday"), None), Err("invalid_time"));
        let day = Window::parse(Some("2026-12-13"), Some("2026-12-13")).unwrap().unwrap();
        for (time, inside) in [
            ("2026-12-12T23:59:59Z", false),
            ("2026-12-13T00:00:00Z", true),
            ("2026-12-13T23:59:59Z", true),
            ("2026-12-14T00:00:00Z", false),
        ] {
            assert_eq!(day.contains(ms(time)), inside, "{time}");
        }
        let since = Window::parse(Some("2026-12-13"), None).unwrap().unwrap();
        assert!(since.contains(ms("2030-01-01T00:00:00Z")));
        assert!(day.touches(0, day.from_ms) && day.touches(day.from_ms, i64::MAX));
        assert!(!day.touches(0, day.from_ms - 1) && !day.touches(day.to_ms, i64::MAX));
    }

    #[test]
    fn a_moment_is_written_in_utc() {
        assert_eq!(iso(ms("2026-12-13T09:09:00+03:00")).as_deref(), Some("2026-12-13T06:09:00Z"));
        assert_eq!(iso(i64::MAX), None);
    }
}
