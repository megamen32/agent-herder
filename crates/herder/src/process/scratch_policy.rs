//! Disk admission decisions only. Observations and policy come from the adapter.
//! This module intentionally has no filesystem, process, clock, or async access.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub reserve_bytes: u64,
    pub max_task_bytes: u64,
    pub max_reserved_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    pub available_bytes: u64,
    /// Full peaks remain reserved until an immutable whole-tree receipt exists.
    /// Written bytes are deliberately not credited to another running task.
    pub reserved_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denial {
    InvalidRequest,
    TaskLimit,
    AggregateLimit,
    AvailableSpace,
    Overflow,
}

pub fn admit(budget: Budget, observed: Observation, peak_bytes: u64) -> Result<(), Denial> {
    if peak_bytes == 0 {
        return Err(Denial::InvalidRequest);
    }
    if peak_bytes > budget.max_task_bytes {
        return Err(Denial::TaskLimit);
    }
    let total = observed
        .reserved_bytes
        .checked_add(peak_bytes)
        .ok_or(Denial::Overflow)?;
    if total > budget.max_reserved_bytes {
        return Err(Denial::AggregateLimit);
    }
    let needed = total
        .checked_add(budget.reserve_bytes)
        .ok_or(Denial::Overflow)?;
    if observed.available_bytes < needed {
        return Err(Denial::AvailableSpace);
    }
    Ok(())
}

pub fn tree_stopped(tree_complete: bool, process_may_be_running: bool) -> bool {
    tree_complete && !process_may_be_running
}

pub fn under_pressure(available_bytes: u64, reserve_bytes: u64) -> bool {
    available_bytes < reserve_bytes
}

/// Compact on-disk label; the immutable allocation keeps the full identity.
/// A collision is not reusable storage: the adapter must create the directory exclusively.
pub fn allocation_basename(execution_ref: &str) -> Option<String> {
    let digest = execution_ref.strip_prefix("exec-")?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some(format!("exec-{}", &digest[..24]))
}

/// Existing full-name allocations remain readable; new allocations use the compact label.
pub fn allocation_name_matches(execution_ref: &str, name: &str) -> bool {
    allocation_basename(execution_ref)
        .is_some_and(|compact| name == compact || name == execution_ref)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocation_names_are_bounded_and_keep_legacy_identity() {
        let full = format!("exec-{}", "a".repeat(64));
        let compact = format!("exec-{}", "a".repeat(24));
        assert_eq!(allocation_basename(&full), Some(compact.clone()));
        assert_eq!(compact.len(), 29);
        assert!(allocation_name_matches(&full, &compact));
        assert!(allocation_name_matches(&full, &full));
        assert!(!allocation_name_matches(&full, "exec-wrong"));
        for invalid in ["", "exec-short", "../exec-a", "exec-"] {
            assert_eq!(allocation_basename(invalid), None);
        }
        assert_eq!(
            allocation_basename(&format!("exec-{}", "A".repeat(64))),
            None
        );
    }

    #[test]
    fn compact_labels_do_not_claim_to_resolve_digest_prefix_collisions() {
        let first = format!("exec-{}{}", "a".repeat(24), "0".repeat(40));
        let second = format!("exec-{}{}", "a".repeat(24), "1".repeat(40));
        assert_ne!(first, second);
        assert_eq!(allocation_basename(&first), allocation_basename(&second));
        // Exclusive directory creation, full reference and inode binding are mandatory.
    }

    fn limits() -> Budget {
        Budget {
            reserve_bytes: 100,
            max_task_bytes: 500,
            max_reserved_bytes: 800,
        }
    }

    #[test]
    fn admits_exact_free_and_aggregate_boundaries() {
        assert_eq!(
            admit(
                limits(),
                Observation {
                    available_bytes: 900,
                    reserved_bytes: 300
                },
                500
            ),
            Ok(())
        );
    }

    #[test]
    fn denies_competing_full_peaks_without_underflow() {
        assert_eq!(
            admit(
                limits(),
                Observation {
                    available_bytes: 1000,
                    reserved_bytes: 500
                },
                400
            ),
            Err(Denial::AggregateLimit)
        );
        assert_eq!(
            admit(
                limits(),
                Observation {
                    available_bytes: 899,
                    reserved_bytes: 300
                },
                500
            ),
            Err(Denial::AvailableSpace)
        );
        assert_eq!(
            admit(
                limits(),
                Observation {
                    available_bytes: 1,
                    reserved_bytes: 0
                },
                1
            ),
            Err(Denial::AvailableSpace)
        );
    }

    #[test]
    fn rejects_zero_oversize_and_overflow() {
        let observation = Observation {
            available_bytes: u64::MAX,
            reserved_bytes: 0,
        };
        assert_eq!(admit(limits(), observation, 0), Err(Denial::InvalidRequest));
        assert_eq!(admit(limits(), observation, 501), Err(Denial::TaskLimit));
        let huge = Budget {
            reserve_bytes: 1,
            max_task_bytes: u64::MAX,
            max_reserved_bytes: u64::MAX,
        };
        assert_eq!(admit(huge, observation, u64::MAX), Err(Denial::Overflow));
        assert_eq!(
            admit(
                huge,
                Observation {
                    available_bytes: u64::MAX,
                    reserved_bytes: u64::MAX
                },
                1
            ),
            Err(Denial::Overflow)
        );
    }

    #[test]
    fn only_a_proven_stopped_tree_releases_peak_or_allows_cleanup() {
        assert!(!tree_stopped(false, true));
        assert!(!tree_stopped(false, false));
        assert!(!tree_stopped(true, true));
        assert!(tree_stopped(true, false));
    }

    #[test]
    fn pressure_is_strictly_below_the_installed_floor() {
        assert!(under_pressure(99, 100));
        assert!(!under_pressure(100, 100));
        assert!(!under_pressure(101, 100));
    }
}
