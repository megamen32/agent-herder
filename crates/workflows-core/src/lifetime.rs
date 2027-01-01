//! Pure decisions about the kind of a saved workflow: permanent, or temporary
//! with a time to live. Archived is derived from the stored fields and the
//! clock the caller passes; it is never stored and nothing is ever deleted.

use crate::store_model::{WorkflowAutomation, WorkflowTrigger};
use std::io;

pub const DAY_MS: u64 = 86_400_000;
/// A new workflow without triggers is a one-off script: it lives this long unused.
pub const DEFAULT_TEMPORARY_DAYS: u32 = 14;
pub const MAX_KEEP_DAYS: u32 = 365;
/// A manual run records its use at most once per this interval.
pub const USE_WRITE_INTERVAL_MS: u64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifetime {
    Permanent,
    Temporary { until_ms: u64 },
    Archived { since_ms: u64 },
}

impl Lifetime {
    pub fn is_archived(self) -> bool {
        matches!(self, Lifetime::Archived { .. })
    }

    /// The moment a temporary workflow leaves (or left) the list.
    pub fn expires_at_ms(self) -> Option<u64> {
        match self {
            Lifetime::Permanent => None,
            Lifetime::Temporary { until_ms } => Some(until_ms),
            Lifetime::Archived { since_ms } => Some(since_ms),
        }
    }
}

/// `None` (no kind recorded, older definitions) and `0` are permanent.
pub fn is_temporary(keep_days: Option<u32>) -> bool {
    keep_days.is_some_and(|days| days > 0)
}

pub fn kind_name(keep_days: Option<u32>) -> &'static str {
    if is_temporary(keep_days) { "temporary" } else { "permanent" }
}

/// T = max(updated, used) + keep_days days; archived from T on.
pub fn lifetime(keep_days: Option<u32>, updated_at_ms: u64, used_at_ms: Option<u64>, now_ms: u64) -> Lifetime {
    let Some(days) = keep_days.filter(|days| *days > 0) else {
        return Lifetime::Permanent;
    };
    let until_ms = updated_at_ms
        .max(used_at_ms.unwrap_or(0))
        .saturating_add(u64::from(days).saturating_mul(DAY_MS));
    if now_ms >= until_ms {
        Lifetime::Archived { since_ms: until_ms }
    } else {
        Lifetime::Temporary { until_ms }
    }
}

pub fn validate_keep_days(requested: u64) -> Result<u32, String> {
    u32::try_from(requested)
        .ok()
        .filter(|days| *days <= MAX_KEEP_DAYS)
        .ok_or_else(|| format!(
            "keep_days must be 0 (permanent) or 1..={MAX_KEEP_DAYS} days (temporary), got {requested}"
        ))
}

/// The kind a save records. `existing` is `Some(kind)` when the name is already saved.
pub fn saved_keep_days(requested: Option<u32>, existing: Option<Option<u32>>, has_triggers: bool) -> Option<u32> {
    match (requested, existing) {
        (Some(days), _) => Some(days),
        (None, Some(kind)) => kind,
        (None, None) if has_triggers => Some(0),
        (None, None) => Some(DEFAULT_TEMPORARY_DAYS),
    }
}

/// A manual run writes its use only for a temporary workflow whose stored use is
/// missing or older than the interval, so most runs do not touch the store.
pub fn should_record_use(keep_days: Option<u32>, used_at_ms: Option<u64>, now_ms: u64) -> bool {
    is_temporary(keep_days)
        && used_at_ms.is_none_or(|used| now_ms.saturating_sub(used) >= USE_WRITE_INTERVAL_MS)
}

/// The use recorded by a change of kind alone: it counts as use only when it
/// brings an archived workflow back, so an old one set temporary is archived at once.
pub fn used_at_after_kind_change(was_archived: bool, used_at_ms: Option<u64>, now_ms: u64) -> Option<u64> {
    if was_archived { Some(now_ms) } else { used_at_ms }
}

/// A workflow that comes back does not fire the cron times it missed while archived:
/// every enabled cron of `workflow` that is already due is scheduled anew from now.
pub fn reschedule_missed_cron(
    automations: &mut [WorkflowAutomation],
    workflow: &str,
    now_ms: u64,
    next_fire: &dyn Fn(&WorkflowTrigger, u64) -> io::Result<Option<u64>>,
) {
    for automation in automations.iter_mut().filter(|item| {
        item.workflow == workflow && item.enabled && item.trigger.cron.is_some()
            && item.next_fire_at_ms.is_some_and(|due| due <= now_ms)
    }) {
        match next_fire(&automation.trigger, now_ms) {
            Ok(next) => automation.next_fire_at_ms = next,
            Err(error) => {
                automation.next_fire_at_ms = None;
                automation.diagnostic = Some(error.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn lifetime_table() {
        let day = DAY_MS;
        for (keep, updated, used, now, expected) in [
            (None, 0, None, NOW, Lifetime::Permanent),
            (Some(0), 0, None, NOW, Lifetime::Permanent),
            (Some(14), NOW, None, NOW, Lifetime::Temporary { until_ms: NOW + 14 * day }),
            (Some(14), NOW, None, NOW + 14 * day - 1, Lifetime::Temporary { until_ms: NOW + 14 * day }),
            (Some(14), NOW, None, NOW + 14 * day, Lifetime::Archived { since_ms: NOW + 14 * day }),
            (Some(1), NOW, Some(NOW + 5 * day), NOW + 5 * day, Lifetime::Temporary { until_ms: NOW + 6 * day }),
            (Some(1), NOW + 5 * day, Some(NOW), NOW + 7 * day, Lifetime::Archived { since_ms: NOW + 6 * day }),
            (Some(365), u64::MAX - 1, None, u64::MAX - 1, Lifetime::Temporary { until_ms: u64::MAX }),
            (Some(365), u64::MAX, None, u64::MAX, Lifetime::Archived { since_ms: u64::MAX }),
        ] {
            assert_eq!(lifetime(keep, updated, used, now), expected, "{keep:?} {updated} {used:?} {now}");
        }
    }

    #[test]
    fn keep_days_validation_table() {
        for (requested, expected) in [(0, Ok(0)), (14, Ok(14)), (365, Ok(365)), (366, Err(())), (u64::MAX, Err(()))] {
            assert_eq!(validate_keep_days(requested).map_err(|_| ()), expected, "{requested}");
        }
        assert!(validate_keep_days(366).unwrap_err().contains("keep_days"));
    }

    #[test]
    fn saved_kind_table() {
        for (requested, existing, triggers, expected) in [
            (Some(3), None, false, Some(3)),
            (Some(0), Some(Some(14)), false, Some(0)),
            (None, Some(None), false, None),
            (None, Some(Some(5)), true, Some(5)),
            (None, None, true, Some(0)),
            (None, None, false, Some(DEFAULT_TEMPORARY_DAYS)),
        ] {
            assert_eq!(saved_keep_days(requested, existing, triggers), expected);
        }
    }

    #[test]
    fn use_is_written_rarely_and_never_for_permanent() {
        for (keep, used, now, expected) in [
            (None, None, NOW, false),
            (Some(0), None, NOW, false),
            (Some(14), None, NOW, true),
            (Some(14), Some(NOW - USE_WRITE_INTERVAL_MS + 1), NOW, false),
            (Some(14), Some(NOW - USE_WRITE_INTERVAL_MS), NOW, true),
            (Some(14), Some(NOW + 5), NOW, false),
        ] {
            assert_eq!(should_record_use(keep, used, now), expected, "{keep:?} {used:?}");
        }
    }

    #[test]
    fn kind_change_counts_as_use_only_when_it_brings_back() {
        for (archived, used, expected) in [(true, None, Some(NOW)), (true, Some(1), Some(NOW)), (false, None, None), (false, Some(1), Some(1))] {
            assert_eq!(used_at_after_kind_change(archived, used, NOW), expected);
        }
        assert_eq!((kind_name(None), kind_name(Some(0)), kind_name(Some(2))), ("permanent", "permanent", "temporary"));
    }

    #[test]
    fn missed_cron_is_scheduled_from_now() {
        let automation = |workflow: &str, enabled: bool, cron: Option<&str>, next: Option<u64>| WorkflowAutomation {
            automation_ref: format!("{workflow}:{next:?}"), workflow: workflow.into(),
            trigger: WorkflowTrigger { webhook: None, cron: cron.map(str::to_owned), resource: None },
            enabled, revision: 1, created_at_ms: 0, updated_at_ms: 0, next_fire_at_ms: next,
            last_fired_at_ms: None, last_admitted_at_ms: None, last_run_id: None, diagnostic: None,
        };
        let mut automations = vec![
            automation("w", true, Some("* * * * *"), Some(NOW - 5)),
            automation("w", true, Some("* * * * *"), Some(NOW + 5)),
            automation("w", false, Some("* * * * *"), Some(NOW - 5)),
            automation("other", true, Some("* * * * *"), Some(NOW - 5)),
            automation("w", true, None, None),
        ];
        reschedule_missed_cron(&mut automations, "w", NOW, &|_, after| Ok(Some(after + 60_000)));
        let next: Vec<_> = automations.iter().map(|item| item.next_fire_at_ms).collect();
        assert_eq!(next, [Some(NOW + 60_000), Some(NOW + 5), Some(NOW - 5), Some(NOW - 5), None]);
    }
}
