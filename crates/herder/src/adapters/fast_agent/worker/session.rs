//! Early native identity from FastAgent's session ownership record. The
//! prompt marker is a second proof when the owner record has been removed.
use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

pub(super) fn marker(turn: &str) -> String {
    format!("<!-- herder-fast-agent-turn:{turn} -->")
}

pub(super) fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

/// A missing persisted identity permits the existing fresh/worktree path.
/// An identity that is present but cannot be verified never permits that path.
pub(super) fn resume_id(
    recorded: Option<&str>, absent: bool, verified: bool,
) -> Result<Option<&str>, ()> {
    match (recorded, absent) {
        (None, true) => Ok(None),
        (Some(id), false) if verified && safe_id(id) => Ok(Some(id)),
        _ => Err(()),
    }
}

fn owner_file(id: &str) -> String {
    let digest: String = Sha256::digest(id.as_bytes())[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = &id[id.len().saturating_sub(48)..]; // validated ASCII
    format!("{name}-{digest}.owner.json")
}

struct Launch<'a> {
    pid: u32,
    not_before: DateTime<Utc>,
    host: &'a str,
}

fn owns(owner: &Value, launch: &Launch<'_>) -> bool {
    owner["pid"].as_u64() == Some(u64::from(launch.pid))
        && owner["host"].as_str() == Some(launch.host)
        && owner["surface"] == "harness"
        && owner["started_at"]
            .as_str()
            .and_then(|at| at.parse::<DateTime<Utc>>().ok())
            .is_some_and(|at| at >= launch.not_before)
}

fn matches_turn(meta: &Value, cwd: &str, marker: &str) -> bool {
    meta["continuation"]["cwd"].as_str() == Some(cwd)
        && meta["metadata"]["last_user_prompt"]
            .as_str()
            .is_some_and(|p| p.starts_with(marker))
}

fn unambiguous<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn regular_json(path: &Path) -> Option<Value> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub(super) fn metadata(home: &Path, id: &str) -> Option<Value> {
    if !safe_id(id) {
        return None;
    }
    let root = home.join("sessions");
    let dir = root.join(id);
    if !root.symlink_metadata().ok()?.is_dir() || !dir.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let meta = regular_json(&dir.join("session.json"))?;
    (meta["session_id"] == id).then_some(meta)
}

pub(super) fn hostname() -> Option<String> {
    let mut name = [0u8; 256];
    // gethostname reports the same local host as Python's socket.gethostname.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let end = name.iter().position(|b| *b == 0)?;
    String::from_utf8(name[..end].to_vec()).ok()
}

/// `child` is provided only by the supervisor, while the actual child is
/// still unreaped. A replacement must not match leases by an old PID.
pub(super) fn find(
    home: &Path,
    cwd: &str,
    marker: &str,
    child: Option<(u32, DateTime<Utc>, &str)>,
) -> Option<String> {
    let root = home.join("sessions");
    if !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let locks = root.join(".locks");
    let launch = child.map(|(pid, not_before, host)| Launch {
        pid,
        not_before,
        host,
    });
    let launch = launch.filter(|_| locks.symlink_metadata().is_ok_and(|m| m.is_dir()));
    let candidates: Vec<_> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().into_string().ok()?;
            if !safe_id(&id) || !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let owned = launch.as_ref().is_some_and(|launch| {
                regular_json(&locks.join(owner_file(&id))).is_some_and(|owner| owns(&owner, launch))
            });
            let meta = metadata(home, &id)?;
            let marked = matches_turn(&meta, cwd, marker);
            (owned || marked).then_some((id, owned))
        })
        .collect();
    select(candidates)
}

/// An exact child-generation owner is stronger than a persisted turn marker.
/// Neither tier may choose between two candidates.
fn select(candidates: Vec<(String, bool)>) -> Option<String> {
    if candidates.iter().any(|(_, owned)| *owned) {
        return unambiguous(
            candidates
                .into_iter()
                .filter(|(_, owned)| *owned)
                .map(|(id, _)| id),
        );
    }
    unambiguous(candidates.into_iter().map(|(id, _)| id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resume_requires_verification_of_a_persisted_identity() {
        for (recorded, absent, verified, expected) in [
            (None, true, false, Ok(None)),
            (None, false, false, Err(())),
            (Some("native-two"), false, false, Err(())),
            (Some("native-two"), false, true, Ok(Some("native-two"))),
            (Some("../unsafe"), false, true, Err(())),
            (Some("native-two"), true, true, Err(())),
        ] {
            assert_eq!(resume_id(recorded, absent, verified), expected);
        }
    }

    #[test]
    fn recovery_choice_prefers_one_owner_and_rejects_ambiguity() {
        for (candidates, expected) in [
            (vec![], None),
            (vec![("marker", false)], Some("marker")),
            (vec![("marker", false), ("other", false)], None),
            (vec![("owner", true)], Some("owner")),
            (vec![("marker", false), ("owner", true)], Some("owner")),
            (
                vec![("owner", true), ("marker", false), ("other", false)],
                Some("owner"),
            ),
            (vec![("owner", true), ("other", true)], None),
            (
                vec![("owner", true), ("marker", false), ("other", true)],
                None,
            ),
        ] {
            let candidates = candidates
                .into_iter()
                .map(|(id, owned)| (id.to_owned(), owned))
                .collect();
            assert_eq!(select(candidates).as_deref(), expected);
        }
    }

    #[test]
    fn exact_owner_generation_and_turn_marker() {
        let start = "2026-12-30T09:00:00Z";
        let launch = Launch {
            pid: 42,
            not_before: start.parse().unwrap(),
            host: "fixture",
        };
        let row = |pid, host, at, surface| json!({"pid":pid,"host":host,"started_at":at,"surface":surface});
        assert!(owns(&row(42, "fixture", start, "harness"), &launch));
        for other in [
            row(43, "fixture", start, "harness"),
            row(42, "another-host", start, "harness"),
            row(42, "fixture", "2026-12-30T08:59:59Z", "harness"),
            row(42, "fixture", start, "acp"),
        ] {
            assert!(!owns(&other, &launch));
        }
        let marker = marker("t1");
        assert_eq!(marker, "<!-- herder-fast-agent-turn:t1 -->");
        let meta = json!({"continuation":{"cwd":"/work"}, "metadata":{"last_user_prompt":format!("{marker}\nwork")}});
        assert!(matches_turn(&meta, "/work", &marker));
        assert!(!matches_turn(&meta, "/other", &marker));
        assert!(!matches_turn(&meta, "/work", "<!-- foreign -->"));
        assert_eq!(
            owner_file("2612301231-Sb9Rxx"),
            "2612301231-Sb9Rxx-a16e53c6b538.owner.json"
        );
        assert_eq!(unambiguous([1].into_iter()), Some(1));
        assert_eq!(unambiguous([1, 2].into_iter()), None);
        for id in ["", "-x", "../x", "é"] {
            assert!(!safe_id(id));
        }
        assert!(safe_id("2612301231-Sb9Rxx"));
    }
}
