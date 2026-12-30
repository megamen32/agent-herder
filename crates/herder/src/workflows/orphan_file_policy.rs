//! Pure, conservative decisions for the periodic loose-file sweep.
//!
//! The filesystem adapter supplies observations and applies only the reversible archive
//! decision. Unknown files are reported, never moved. A path mentioned as an active
//! reference is protected even when it also appears in old creation evidence.

use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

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

/// Evidence extracted from durable session/job records and scripts.
///
/// `created` establishes agent provenance. `referenced` is a live/protective
/// reference and therefore wins over archival. The distinction lets an old
/// creation record identify an abandoned file without moving a file still used
/// by a script or current session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OrphanFileEvidence {
    pub created: BTreeSet<PathBuf>,
    pub referenced: BTreeSet<PathBuf>,
}

impl OrphanFileEvidence {
    pub fn merge(&mut self, other: Self) {
        self.created.extend(other.created);
        self.referenced.extend(other.referenced);
    }
}

/// Decide whether a loose file is old and demonstrably safe to archive.
///
/// Deletion is never authorized. Unknown origin is always listed, and a
/// reference or in-use observation always protects the file.
pub fn decide_orphan_file(
    observation: &OrphanFileObservation,
    minimum_age_days: u64,
) -> OrphanFileDecision {
    let path = observation.path.clone();
    if !observation.provenance_known {
        return OrphanFileDecision::List {
            path,
            reason: "origin unknown; review before any action",
        };
    }
    if observation.in_use {
        return OrphanFileDecision::Keep {
            path,
            reason: "file is currently in use",
        };
    }
    if observation.named_in_session_or_script {
        return OrphanFileDecision::Keep {
            path,
            reason: "referenced by a session or script",
        };
    }
    if observation.age_days < minimum_age_days {
        return OrphanFileDecision::Keep {
            path,
            reason: "younger than the configured minimum age",
        };
    }
    OrphanFileDecision::Archive {
        path,
        reason: "known origin, unreferenced, unused, and older than the configured minimum age",
    }
}

/// Normalize a path without touching the filesystem. Relative evidence is
/// resolved against `base`; this keeps extraction deterministic and testable.
pub fn normalize_path(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_owned()
    } else {
        base.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn path_key(key: &str) -> EvidenceKind {
    let key = key.to_ascii_lowercase();
    if key.contains("created")
        || key.contains("produced")
        || key.contains("output")
        || key.contains("artifact")
    {
        EvidenceKind::Created
    } else if key.contains("path")
        || key.contains("file")
        || key.contains("script")
        || key.contains("cwd")
        || key.contains("workspace")
    {
        EvidenceKind::Referenced
    } else {
        EvidenceKind::None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EvidenceKind {
    Created,
    Referenced,
    None,
}

fn add_path(evidence: &mut OrphanFileEvidence, raw: &str, base: &Path, kind: EvidenceKind) {
    let raw = raw.trim().trim_matches(|character| {
        matches!(
            character,
            '"' | '\'' | '`' | ',' | ';' | ')' | ']' | '}' | ':'
        )
    });
    if raw.is_empty() || kind == EvidenceKind::None {
        return;
    }
    let path = normalize_path(Path::new(raw), base);
    if path.as_os_str().is_empty() {
        return;
    }
    match kind {
        EvidenceKind::Created => {
            evidence.created.insert(path);
        }
        EvidenceKind::Referenced => {
            evidence.referenced.insert(path);
        }
        EvidenceKind::None => {}
    }
}

fn visit_json(
    value: &serde_json::Value,
    inherited: EvidenceKind,
    base: &Path,
    evidence: &mut OrphanFileEvidence,
) {
    match value {
        serde_json::Value::Object(object) => {
            for (key, value) in object {
                let kind = path_key(key);
                visit_json(
                    value,
                    if kind == EvidenceKind::None {
                        inherited
                    } else {
                        kind
                    },
                    base,
                    evidence,
                );
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                visit_json(value, inherited, base, evidence);
            }
        }
        serde_json::Value::String(value) => add_path(evidence, value, base, inherited),
        _ => {}
    }
}

/// Extract path evidence from JSON session/job records or a plain script.
///
/// JSON uses field names to distinguish old creation evidence from protective
/// references. Plain scripts conservatively treat path-looking tokens as
/// references, so a script can never make a file eligible for archival.
pub fn extract_evidence(text: &str, base: &Path) -> OrphanFileEvidence {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
        let mut evidence = OrphanFileEvidence::default();
        visit_json(&value, EvidenceKind::None, base, &mut evidence);
        return evidence;
    }

    let mut evidence = OrphanFileEvidence::default();
    for token in text.split_whitespace() {
        let token = token.trim_matches(|character: char| {
            matches!(
                character,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'
            )
        });
        if token.starts_with('/') || token.starts_with("./") || token.starts_with("../") {
            add_path(&mut evidence, token, base, EvidenceKind::Referenced);
        }
    }
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn observation(known: bool, named: bool, in_use: bool, age_days: u64) -> OrphanFileObservation {
        OrphanFileObservation {
            path: PathBuf::from("fixture/left-behind.txt"),
            age_days,
            named_in_session_or_script: named,
            in_use,
            provenance_known: known,
        }
    }

    #[test]
    fn old_unreferenced_fixture_is_archived_without_touching_it() {
        let file = observation(true, false, false, 45);
        assert_eq!(
            decide_orphan_file(&file, 30),
            OrphanFileDecision::Archive {
                path: PathBuf::from("fixture/left-behind.txt"),
                reason:
                    "known origin, unreferenced, unused, and older than the configured minimum age",
            }
        );
    }

    #[test]
    fn unknown_origin_is_only_listed_and_protective_observations_are_kept() {
        assert!(matches!(
            decide_orphan_file(&observation(false, false, false, 90), 30),
            OrphanFileDecision::List { .. }
        ));
        assert!(matches!(
            decide_orphan_file(&observation(true, true, false, 90), 30),
            OrphanFileDecision::Keep {
                reason: "referenced by a session or script",
                ..
            }
        ));
        assert!(matches!(
            decide_orphan_file(&observation(true, false, true, 90), 30),
            OrphanFileDecision::Keep {
                reason: "file is currently in use",
                ..
            }
        ));
        assert!(matches!(
            decide_orphan_file(&observation(true, false, false, 2), 30),
            OrphanFileDecision::Keep { .. }
        ));
    }

    #[test]
    fn record_evidence_separates_created_files_from_active_references() {
        let evidence = extract_evidence(
            r#"{"created_files":["runs/left.txt"],"active_script":{"path":"scripts/use.sh"}}"#,
            Path::new("/tmp/project"),
        );
        assert!(evidence
            .created
            .contains(Path::new("/tmp/project/runs/left.txt")));
        assert!(evidence
            .referenced
            .contains(Path::new("/tmp/project/scripts/use.sh")));
    }

    #[test]
    fn plain_scripts_are_protective() {
        let evidence = extract_evidence("cat ./runs/left.txt\n", Path::new("/tmp/project"));
        assert!(evidence
            .referenced
            .contains(Path::new("/tmp/project/runs/left.txt")));
        assert!(evidence.created.is_empty());
    }
}
