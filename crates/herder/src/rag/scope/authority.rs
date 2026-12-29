//! Reuse the protected launcher and current scoped owner registry, without a
//! native session or new grant. No manifests can manufacture owner membership.
use super::Record;
use crate::domain::address::InstanceRef;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::{excluded, paths};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::{
    adapters::profiles::profile,
    application::{scoped_stop::registration, target::SessionRegistry},
    domain::address::NodeRef,
    local_owner::scoped_profile,
};
use std::path::{Path, PathBuf};

/// Pure authority decisions (functional core): observations in, verdict out.
/// Error strings are the adapter contract; do not change them without the callers.
type Verdict = Result<(), &'static str>;

fn decide_owner_identity(
    observed_principal: &str,
    observed_kind: &str,
    observed_instance: &InstanceRef,
    expected_principal: &str,
    expected_kind: &str,
    expected_instance: &InstanceRef,
) -> Verdict {
    if observed_principal != expected_principal
        || observed_kind != expected_kind
        || observed_instance != expected_instance
    {
        return Err("RAG owner identity mismatch");
    }
    Ok(())
}

fn decide_session_identity(owned: bool, address_matches: bool) -> Verdict {
    if !owned || !address_matches {
        return Err("RAG session identity mismatch");
    }
    Ok(())
}

fn decide_scope_allowed(project_denied: bool) -> Verdict {
    if project_denied {
        return Err("RAG scope denied");
    }
    Ok(())
}

fn decide_source_identity(
    observed_file: &Path,
    observed_project: &Path,
    expected_file: &Path,
    expected_project: &Path,
) -> Verdict {
    if observed_file != expected_file || observed_project != expected_project {
        return Err("RAG source identity mismatch");
    }
    Ok(())
}

fn decide_sqlite_identity(observed_file: &Path, expected_file: &Path) -> Verdict {
    if observed_file != expected_file {
        return Err("RAG source identity mismatch");
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn verify(record: &Record, denied: &[PathBuf]) -> Result<String, &'static str> {
    // Reuse the same protected, canonical path boundary for both grants and profile.
    let _profile = paths::private_manifest(&record.owner_profile)?;
    let opened = scoped_profile::open_owner(&record.owner_profile)
        .map_err(|_| "RAG owner authority unavailable")?;
    let owner = &opened.owner;
    let instance = InstanceRef {
        node: NodeRef(owner.node.clone()),
        instance_id: owner.instance.clone(),
    };
    decide_owner_identity(
        &owner.principal,
        &owner.kind,
        &instance,
        &record.principal,
        &record.harness,
        &record.address.instance,
    )?;
    let read = opened
        .authority
        .read_snapshot()
        .map_err(|_| "RAG owner authority unavailable")?;
    let owned = registration::is_owned_session_for_harness(
        read.connection(),
        &owner.principal,
        &instance,
        &opened.generation,
        &record.session_ref,
        &owner.kind,
    )
    .map_err(|_| "RAG owner authority unavailable")?;
    // Short-circuit like the original: no registry resolve when ownership failed.
    let address_matches = owned
        && read
            .resolve(&record.session_ref)
            .map_err(|_| "RAG owner authority unavailable")?
            .as_ref()
            == Some(&record.address);
    decide_session_identity(owned, address_matches)?;
    let caps = profile(&owner.kind);
    // Use only the protected profile's actual native home; no ambient DB override.
    if caps.rollout {
        let home = owner
            .ahap_env
            .get("CODEX_HOME")
            .map(Path::new)
            .unwrap_or(&owner.code_home);
        decide_scope_allowed(excluded(denied, home, &record.project))?;
        paths::canonical_dir(home)?;
        let (file, cwd) = crate::adapters::codex::inventory::exact_rollout_metadata(
            home,
            &record.address.native_session_id,
        )?;
        decide_source_identity(
            Path::new(&file),
            Path::new(&cwd),
            &record.file,
            &record.project,
        )?;
    } else if let Some((_, relative)) = caps.sqlite {
        let home = &owner.code_home;
        decide_scope_allowed(excluded(denied, home, &record.project))?;
        paths::canonical_dir(home)?;
        decide_sqlite_identity(&home.join(relative), &record.file)?;
    } else {
        return Err("RAG source unsupported");
    }
    Ok(opened.generation)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn verify(_record: &Record, _denied: &[PathBuf]) -> Result<String, &'static str> {
    // A manifest cannot establish a principal/session without the protected
    // local owner registry. No profile lookup, source IO or synthetic generation.
    Err("RAG owner authority unsupported platform")
}

#[cfg(test)]
mod tests {
    use super::{decide_owner_identity, decide_scope_allowed, decide_session_identity, decide_source_identity, decide_sqlite_identity};
    use crate::domain::address::{InstanceRef, NodeRef};
    use std::path::Path;

    fn instance(node: &str, instance_id: &str) -> InstanceRef {
        InstanceRef {
            node: NodeRef(node.to_owned()),
            instance_id: instance_id.to_owned(),
        }
    }

    #[test]
    fn owner_identity_accepts_a_match_and_refuses_any_mismatched_field() {
        let expected = instance("n1", "i1");
        assert_eq!(
            decide_owner_identity("p", "codex", &instance("n1", "i1"), "p", "codex", &expected),
            Ok(())
        );
        assert_eq!(
            decide_owner_identity("p2", "codex", &instance("n1", "i1"), "p", "codex", &expected),
            Err("RAG owner identity mismatch")
        );
        assert_eq!(
            decide_owner_identity("p", "claude", &instance("n1", "i1"), "p", "codex", &expected),
            Err("RAG owner identity mismatch")
        );
        assert_eq!(
            decide_owner_identity("p", "codex", &instance("n2", "i1"), "p", "codex", &expected),
            Err("RAG owner identity mismatch")
        );
        assert_eq!(
            decide_owner_identity("p", "codex", &instance("n1", "i2"), "p", "codex", &expected),
            Err("RAG owner identity mismatch")
        );
    }

    #[test]
    fn session_identity_requires_ownership_and_resolved_address() {
        assert_eq!(decide_session_identity(true, true), Ok(()));
        assert_eq!(
            decide_session_identity(false, true),
            Err("RAG session identity mismatch")
        );
        assert_eq!(
            decide_session_identity(true, false),
            Err("RAG session identity mismatch")
        );
    }

    #[test]
    fn scope_denial_refuses_only_a_denied_project() {
        assert_eq!(decide_scope_allowed(false), Ok(()));
        assert_eq!(decide_scope_allowed(true), Err("RAG scope denied"));
    }

    #[test]
    fn source_identity_accepts_exact_observation_and_refuses_drift() {
        assert_eq!(
            decide_source_identity(Path::new("/h/f"), Path::new("/p"), Path::new("/h/f"), Path::new("/p")),
            Ok(())
        );
        assert_eq!(
            decide_source_identity(Path::new("/h/g"), Path::new("/p"), Path::new("/h/f"), Path::new("/p")),
            Err("RAG source identity mismatch")
        );
        assert_eq!(
            decide_source_identity(Path::new("/h/f"), Path::new("/q"), Path::new("/h/f"), Path::new("/p")),
            Err("RAG source identity mismatch")
        );
        assert_eq!(
            decide_sqlite_identity(Path::new("/h/db.sqlite"), Path::new("/h/db.sqlite")),
            Ok(())
        );
        assert_eq!(
            decide_sqlite_identity(Path::new("/h/other.sqlite"), Path::new("/h/db.sqlite")),
            Err("RAG source identity mismatch")
        );
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn unavailable_owner_registry_cannot_mint_a_generation() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile.json");
        std::fs::write(&profile, b"synthetic profile").unwrap();
        let record: super::Record = serde_json::from_value(serde_json::json!({
            "harness":"codex","source":"synthetic","project":temp.path(),
            "owner_profile":&profile,"principal":"owner",
            "address":{"instance":{"node":"n","instance_id":"i"},"native_session_id":"s"},
            "session_ref":"registered-ref","file":temp.path().join("fixture.jsonl"),
            "device":1,"inode":2
        })).unwrap();
        assert_eq!(super::verify(&record, &[]), Err("RAG owner authority unsupported platform"));
        assert_eq!(std::fs::read(&profile).unwrap(), b"synthetic profile");
    }
}
