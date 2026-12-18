use super::*;

#[test]
fn workspace_updates_are_authorized_durable_clearable_and_replay_safe() {
    let f = Fixture::new();
    let probe = Probe::new("profile-a");
    let registered = f
        .register(&probe, "first", Some(&workspace("/one")))
        .unwrap();
    let session = SessionRef(registered.session_ref);
    let grants = session_grants(&session.0);
    assert_eq!(
        f.authority().update_session_workspace(
            &identity("owner"),
            &[],
            &session,
            probe.instance(),
            None,
            "no-grant",
            "now"
        ),
        Err(RegistrationError::Unauthorized)
    );
    let second = f
        .authority()
        .update_session_workspace(
            &identity("owner"),
            &grants,
            &session,
            probe.instance(),
            Some(&workspace("/two")),
            "second",
            "then",
        )
        .unwrap();
    assert_eq!(second.revision, 2);
    let third = f
        .authority()
        .update_session_workspace(
            &identity("owner"),
            &grants,
            &session,
            probe.instance(),
            Some(&workspace("/three")),
            "third",
            "later",
        )
        .unwrap();
    let replay = f
        .authority()
        .update_session_workspace(
            &identity("owner"),
            &grants,
            &session,
            probe.instance(),
            Some(&workspace("/two")),
            "second",
            "later",
        )
        .unwrap();
    assert_eq!(replay, second);
    assert_eq!(
        f.authority()
            .session_workspace(&identity("owner"), &grants, &session, probe.instance())
            .unwrap(),
        third
    );
    assert_eq!(
        f.authority().update_session_workspace(
            &identity("owner"),
            &grants,
            &session,
            probe.instance(),
            None,
            "second",
            "later"
        ),
        Err(RegistrationError::RequestKeyConflict)
    );
    let cleared = f
        .authority()
        .update_session_workspace(
            &identity("owner"),
            &grants,
            &session,
            probe.instance(),
            None,
            "clear",
            "later",
        )
        .unwrap();
    assert_eq!(cleared.workspace, None);
    assert_eq!(cleared.revision, 4);
    assert_eq!(
        f.authority()
            .session_workspace(&identity("owner"), &grants, &session, probe.instance())
            .unwrap(),
        cleared
    );
    assert_eq!(f.count("session_bindings"), 1);
}

struct Issuer;
impl SessionRefIssuer for Issuer {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef("created-ref".into()))
    }
}
impl ScopeGenerationIssuer for Issuer {
    fn issue(&self) -> Result<String, ()> {
        Ok("created-scope".into())
    }
}
struct Creator(InstanceRef);
impl BoundedFreshRootCreate for Creator {
    fn instance(&self) -> &InstanceRef {
        &self.0
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        Ok(SessionAddress {
            instance: self.0.clone(),
            native_session_id: "native".into(),
        })
    }
}
#[test]
fn existing_native_create_keeps_original_ref_and_provenance() {
    let f = Fixture::new();
    let probe = Probe::new("profile-a");
    let created = f
        .authority()
        .create_fresh_root(
            &identity("owner"),
            &instance_grants("owner", probe.instance()),
            &Creator(probe.instance().clone()),
            &Issuer,
            &Issuer,
            CreateRequest {
                intent_id: "create-intent",
                task_id: "create-task",
                request_key: "create-key",
                specification: "fresh root",
                now: "now",
                retain_until: RETAIN_FOREVER,
            },
        )
        .unwrap();
    assert_eq!(
        created,
        CreateResult::Created(SessionRef("created-ref".into()))
    );
    let registered = f
        .register(&probe, "register-key", Some(&workspace("/repo")))
        .unwrap();
    assert!(!registered.registered);
    assert_eq!(registered.session_ref, "created-ref");
    assert_eq!(
        f.source(&registered.session_ref, probe.instance()),
        Some("verified_fresh_root_receipt")
    );
    assert!(
        is_owned_session_for_harness(
            f.db().connection(),
            "owner",
            probe.instance(),
            "authority",
            &SessionRef(registered.session_ref),
            "chatgpt"
        )
        .unwrap()
    );
    assert_eq!(f.count("session_bindings"), 1);
    assert_eq!(f.count("humanstop_scopes"), 2);
}

#[test]
fn ambiguous_registration_provenance_is_not_repaired_or_granted() {
    let f = Fixture::new();
    let probe = Probe::new("profile-a");
    let registered = f.register(&probe, "first", None).unwrap();
    let mut writer = f.db();
    let tx = writer.connection_mut().transaction().unwrap();
    let (target, payload, raw): (String, String, String) = tx
        .query_row(
            "SELECT target,payload_hash,native_receipt FROM intents",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let mut proof: RegistrationProof = serde_json::from_str(&raw).unwrap();
    proof.request_key = "duplicate".into();
    record_completed(
        &tx,
        "owner",
        &target,
        "duplicate",
        &payload,
        Some(&serde_json::to_string(&proof).unwrap()),
        &registered,
        "now",
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(f.source(&registered.session_ref, probe.instance()), None);
    assert_eq!(
        f.register(&probe, "retry", None),
        Err(RegistrationError::UnverifiedExistingSession)
    );
    assert_eq!(f.count("session_bindings"), 1);
}

#[test]
fn nested_project_visibility_is_symmetric_and_component_bound() {
    let root = WorkspaceDeclaration {
        node_ref: "node".into(),
        path: "/workspace/A".into(),
        project_ref: Some("/workspace/A".into()),
        purpose: None,
    };
    let nested = WorkspaceDeclaration {
        node_ref: "node".into(),
        path: "/workspace/A/B".into(),
        project_ref: Some("/workspace/A/B".into()),
        purpose: None,
    };
    assert!(nested_project_matches(
        "/workspace/A",
        Some(&root),
        Some("/workspace/A")
    ));
    assert!(nested_project_matches(
        "/workspace/A",
        Some(&nested),
        Some("/workspace/A/B")
    ));
    assert!(nested_project_matches(
        "/workspace/A/B",
        Some(&root),
        Some("/workspace/A")
    ));
    assert!(!nested_project_matches(
        "/workspace/AB",
        Some(&root),
        Some("/workspace/A")
    ));
    assert!(!nested_workspace_path_matches(
        "/workspace/A",
        "/workspace/AB"
    ));
    assert!(!nested_workspace_path_matches(
        "/workspace/A/../secret",
        "/workspace/A"
    ));
}

#[test]
fn common_project_identity_and_canonical_paths_preserve_nested_projects() {
    let a = WorkspaceDeclaration {
        node_ref: "node".into(),
        path: "/workspace/A".into(),
        project_ref: Some("shared-project".into()),
        purpose: None,
    };
    let b = WorkspaceDeclaration {
        node_ref: "node".into(),
        path: "/workspace/A/B/./".into(),
        project_ref: Some("shared-project".into()),
        purpose: None,
    };
    assert!(nested_project_matches("shared-project", Some(&a), None));
    assert!(nested_project_matches("shared-project", Some(&b), None));
    assert_eq!(
        canonical_nested_workspace_path("/workspace//A/B/./"),
        Some("/workspace/A/B".into())
    );
    assert!(nested_workspace_path_matches(
        "/workspace/A",
        "/workspace/A/B"
    ));
    assert!(!nested_workspace_path_matches(
        "/workspace/A",
        "/workspace/AB"
    ));
}
