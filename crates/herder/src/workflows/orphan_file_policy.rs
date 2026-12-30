//! Pure, conservative decisions for the periodic loose-file sweep.
//!
//! This policy intentionally does not scan or move files. Callers must provide observed facts;
//! unknown provenance is report-only, and archival is a reversible action handled at the edge.

use std::path::PathBuf;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrphanFileObservation {
    pub path: PathBuf,
    pub age_days: u64,
    pub named_in_session_or_script: bool,
    pub in_use: bool,
    pub provenance_known: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OrphanFileDecision {
    Archive { path: PathBuf, reason: &'static str },
    List { path: PathBuf, reason: &'static str },
    Keep { path: PathBuf, reason: &'static str },
}

/// Decide whether a loose file is old and demonstrably safe to archive.
/// Never authorizes deletion; unknown origin is always listed, never moved.
pub fn decide_orphan_file(observation: &OrphanFileObservation, minimum_age_days: u64) -> OrphanFileDecision {
    let path = observation.path.clone();
    if !observation.provenance_known {
        return OrphanFileDecision::List { path, reason: "origin unknown; review before any action" };
    }
    if observation.in_use {
        return OrphanFileDecision::Keep { path, reason: "file is currently in use" };
    }
    if observation.named_in_session_or_script {
        return OrphanFileDecision::Keep { path, reason: "referenced by a session or script" };
    }
    if observation.age_days < minimum_age_days {
        return OrphanFileDecision::Keep { path, reason: "younger than the configured minimum age" };
    }
    OrphanFileDecision::Archive { path, reason: "known origin, unreferenced, unused, and older than the configured minimum age" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(known: bool, named: bool, in_use: bool, age_days: u64) -> OrphanFileObservation {
        OrphanFileObservation { path: PathBuf::from("fixture/left-behind.txt"), age_days, named_in_session_or_script: named, in_use, provenance_known: known }
    }

    #[test]
    fn old_unreferenced_fixture_is_archived_without_touching_it() {
        let file = observation(true, false, false, 45);
        assert_eq!(decide_orphan_file(&file, 30), OrphanFileDecision::Archive {
            path: PathBuf::from("fixture/left-behind.txt"),
            reason: "known origin, unreferenced, unused, and older than the configured minimum age",
        });
        assert_eq!(std::fs::read_to_string(&file.path).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn unknown_origin_is_only_listed_and_protective_observations_are_kept() {
        assert!(matches!(decide_orphan_file(&observation(false, false, false, 90), 30), OrphanFileDecision::List { .. }));
        assert!(matches!(decide_orphan_file(&observation(true, true, false, 90), 30), OrphanFileDecision::Keep { reason: "referenced by a session or script", .. }));
        assert!(matches!(decide_orphan_file(&observation(true, false, true, 90), 30), OrphanFileDecision::Keep { reason: "file is currently in use", .. }));
        assert!(matches!(decide_orphan_file(&observation(true, false, false, 2), 30), OrphanFileDecision::Keep { .. }));
    }
}
