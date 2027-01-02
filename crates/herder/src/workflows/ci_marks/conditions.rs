use super::model::*;
use chrono::NaiveDate;
use std::collections::BTreeMap;

pub(super) fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

pub(super) fn sha(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub(super) fn target(repo: &str, mark: &Mark) -> String {
    mark.item
        .clone()
        .unwrap_or_else(|| format!("mark-{repo}-{}", mark.id))
}

pub(super) fn closed(item: &Item) -> bool {
    matches!(item.state.as_str(), "done" | "cancelled")
}

#[derive(Debug)]
pub(super) enum Wait<'a> {
    Ready,
    After(String),
    Until(&'a str),
}

pub(super) fn condition<'a>(
    report: &Report,
    mark: &'a Mark,
    items: &BTreeMap<&str, &Item>,
) -> Wait<'a> {
    let Some(w) = mark.when.as_deref() else {
        return Wait::Ready;
    };
    if let Some(id) = w.strip_prefix("item:") {
        return match items.get(id) {
            Some(item) if closed(item) => Wait::Ready,
            _ if slug(id) && id != target(&report.repo, mark) => Wait::After(id.into()),
            _ => Wait::Until(w),
        };
    }
    if let Some(id) = w.strip_prefix("mark:") {
        return match report.marks.iter().find(|m| m.id == id) {
            None => Wait::Ready,
            Some(other) => {
                let dep = target(&report.repo, other);
                if dep == target(&report.repo, mark)
                    || other.size.is_none()
                    || items.get(dep.as_str()).is_some_and(|item| closed(item))
                {
                    Wait::Until(w)
                } else {
                    Wait::After(dep)
                }
            }
        };
    }
    let ready = if let Some(name) = w.strip_prefix("test:") {
        report.future_tests.get(name).is_some_and(|r| r == "pass")
    } else if let Some(name) = w.strip_prefix("probe:") {
        report.probes.get(name) == Some(&true)
    } else if w == "count0" {
        mark.count == Some(0)
    } else {
        (w.starts_with("gone:") || w.starts_with("unused:")) && mark.when_true
    };
    if ready {
        Wait::Ready
    } else {
        Wait::Until(w)
    }
}

pub(super) fn deadline(track: &Track, now: u64, lead: &BTreeMap<Size, u64>) -> (bool, bool) {
    let size = track.mark.size.unwrap_or(Size::S);
    let days = lead
        .get(&size)
        .copied()
        .unwrap_or(match size {
            Size::S => 2,
            Size::M => 5,
            Size::L => 14,
        })
        .clamp(1, 365);
    if track
        .mark
        .by
        .as_deref()
        .is_some_and(|v| v.starts_with("version:"))
        && track.mark.state.as_deref() == Some("overdue")
    {
        return (true, true);
    }
    let red = match track.mark.by.as_deref() {
        Some(by) => NaiveDate::parse_from_str(by, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_milli_opt(23, 59, 59, 999))
            .and_then(|d| u64::try_from(d.and_utc().timestamp_millis()).ok()),
        None if track.mark.when.is_some() => track.fired.map(|t| (t / DAY + days + 1) * DAY - 1),
        None => None,
    };
    (
        red.is_some_and(|t| t <= now.saturating_add(days * DAY)),
        red.is_some_and(|t| t < now),
    )
}
