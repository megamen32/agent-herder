use super::*;
use super::autostart::QuotaPolicy;

use crate::domain::{
    adapter::{ReadError, SendMode},
    address::NodeRef,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
};

#[test]
fn scan_interval_preserves_completed_and_failed_page_cooldowns() {
    for error in [
        None,
        Some(GateError::Unavailable),
        Some(GateError::Invalid),
        Some(GateError::InvalidAttachments("invalid")),
        Some(GateError::AttachmentsUnsupported(
            "adapter_does_not_support_attachments",
        )),
        Some(GateError::SettingsUnsupported(json!({}))),
        Some(GateError::IdempotencyConflict),
        Some(GateError::Store),
    ] {
        assert_eq!(scan_interval_after_page(error.as_ref()), SCAN_INTERVAL);
    }
}

#[test]
fn scan_interval_retries_gate_contention_on_next_driver_tick() {
    assert_eq!(
        scan_interval_after_page(Some(&GateError::Busy)),
        Duration::ZERO
    );
}

/// Owner state is private by contract (0600). A fixture must not inherit the caller's umask:
/// under 0002 a plain write is group-writable and the guard rightly refuses it.
fn write_private(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

pub(super) struct TestState(pub(super) PathBuf);

impl TestState {
    pub(super) fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("herder-disarm-{}-{stamp}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }

    fn write_disarm(&self, document: Value) {
        let temporary = self.0.join("new-disarm.json");
        write_private(&temporary, &document.to_string());
        fs::rename(temporary, self.0.join("automation-disarm.json")).unwrap();
    }
}

impl Drop for TestState {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn owner_disarm_prefers_narrow_scopes_and_matches_possible_works_by_realpath() {
    let state = TestState::new();
    let project = state.0.join("project");
    let child = project.join("child");
    let alias = state.0.join("alias");
    fs::create_dir_all(child.join("deeper")).unwrap();
    symlink(&project, &alias).unwrap();
    let key = format!(
        "codex\0{}\0the logical title",
        alias.join("child").display()
    );
    state.write_disarm(json!({"version": 2, "disarmed": false, "records": [
        {"scope": "*", "forbidden": true},
        {"scope": alias, "forbidden": false},
        {"scope": child, "forbidden": true, "workKeys": [key]},
    ]}));
    let held = |harness, cwd: &Path| automation_disarm_held(&state.0, harness, cwd);
    assert!(held("codex", &state.0.join("project-sibling")));
    assert!(!held("codex", &project));
    assert!(!held("codex", &alias.join("future")));
    assert!(held("codex", &child));
    assert!(held("codex", &alias.join("child")));
    assert!(!held("opencode", &child));
    assert!(!held("codex", &child.join("deeper")));
}

#[test]
fn owner_disarm_reads_v1_and_fails_closed_except_for_absence() {
    let state = TestState::new();
    let path = state.0.join("automation-disarm.json");
    let project = state.0.join("project");
    let child = project.join("child");
    let held = |cwd: &Path| automation_disarm_held(&state.0, "codex", cwd);
    assert!(!held(&child));
    state.write_disarm(json!({"version": 1, "disarmed": false, "blockedWorkKeys": [
        format!("project\0{}", project.display()),
    ]}));
    assert!(held(&child));
    assert!(!held(&state.0.join("project-sibling")));
    state.write_disarm(json!({"version": 1, "disarmed": true}));
    assert!(held(&state.0));
    for invalid in [
        "{",
        r#"{"version": 3, "records": []}"#,
        r#"{"version": 2, "disarmed": false}"#,
        r#"{"version": 2, "records": [["*", false, []]]}"#,
        r#"{"version": 2, "records": [{"scope": "*", "forbidden": false, "workKeys": null}]}"#,
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(held(&child), "{invalid}");
    }
    state.write_disarm(json!({"version": 2, "records": [], "disarmed": true}));
    assert!(!held(&child));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o620)).unwrap();
    assert!(held(&child));
    let other = state.0.join("permitted.json");
    fs::rename(&path, &other).unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(other, path).unwrap();
    assert!(held(&child));
}

struct RouteControl {
    target: SessionAddress,
    quota: Option<bool>,
    alternate: bool,
    capacity: bool,
}

impl RecoveryControl for RouteControl {
    fn harness(&self) -> &'static str {
        "codex"
    }
    fn instance(&self) -> &InstanceRef {
        &self.target.instance
    }
    fn mode(&self) -> SendMode {
        SendMode::Start
    }
    fn read_boundary(&self, _: &SessionAddress) -> Result<Option<RecoveryBoundary>, ReadError> {
        unreachable!()
    }
    fn quota(&self, provider: &str, _: &str, _: u8) -> Option<bool> {
        match provider {
            "saved" => self.quota,
            "unknown-quota" => None,
            _ => Some(true),
        }
    }
    fn credential(&self, _: &str, _: &str, _: &str) -> Option<RecoveryCredential> {
        None
    }
    fn same_route_retry(&self, _: &SessionAddress, _: &RecoveryBoundary) -> SameRouteRetry {
        if self.capacity {
            SameRouteRetry::UseQuotaPolicy
        } else {
            SameRouteRetry::Ready
        }
    }
    fn supports_alternate(
        &self,
        _: &SessionAddress,
        _: &RecoveryBoundary,
        route: &RecoveryRoute,
    ) -> bool {
        self.alternate && route.provider != "unsupported"
    }
    fn submit(
        &self,
        _: &SessionAddress,
        _: &RecoveryBoundary,
        _: &RecoveryRoute,
        _: RecoveryPermit<'_>,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        unreachable!()
    }
}

#[test]
fn capacity_uses_first_authorized_fallback_unless_exhausted() {
    let mut control = RouteControl {
        target: SessionAddress {
            instance: InstanceRef {
                node: NodeRef("local".into()),
                instance_id: "owner".into(),
            },
            native_session_id: "thread".into(),
        },
        quota: Some(true),
        alternate: true,
        capacity: true,
    };
    let mut boundary = RecoveryBoundary {
        turn_id: "failed-turn".into(),
        input_item_id: "user-input".into(),
        cwd: "/project".into(),
        provider: "saved".into(),
        model: Some("saved-model".into()),
        started_at_ms: 1000,
        last_work_at_ms: Some(1000),
        failure: RecoveryFailure::Throttled,
        ancestors: vec![],
    };
    let settings = serde_json::from_value(json!({
        "version": 8, "enabled": true, "fallbackForQuota": false, "waitForQuota": true,
        "sessions": [],
    }))
    .unwrap();
    let profile = serde_json::from_value(json!({
        "autopilot_state_dir": "/state",
        "fallback_routes": [
            {"workspace": "/elsewhere", "provider": "wrong-workspace", "model": "replacement"},
            {"workspace": "/project", "provider": "unsupported", "model": "replacement"},
            {"workspace": "/project", "provider": "unknown-quota", "model": "replacement"},
            {"workspace": "/project", "provider": "alternate", "model": "replacement"},
            {"workspace": "/project", "provider": "other", "model": "replacement"}
        ],
    }))
    .unwrap();
    let select = |control: &RouteControl, boundary: &RecoveryBoundary, stage| {
        select_route(
            &profile,
            &settings,
            &QuotaPolicy::default(),
            &control.target,
            boundary,
            control,
            stage,
        )
    };
    let selected = select(&control, &boundary, RecoveryStage::Primary).unwrap();
    assert_eq!(selected.provider, "unknown-quota");
    assert_eq!(selected.model.as_deref(), Some("replacement"));
    let alternate = select(&control, &boundary, RecoveryStage::Fallback).unwrap();
    assert_eq!(alternate.provider, "unknown-quota");
    let mut unconfigured = profile.clone();
    unconfigured.fallback_routes.clear();
    assert_eq!(
        select_route(
            &unconfigured,
            &settings,
            &QuotaPolicy::default(),
            &control.target,
            &boundary,
            &control,
            RecoveryStage::Fallback,
        )
        .unwrap()
        .provider,
        "saved"
    );

    control.alternate = false;
    assert_eq!(
        select(&control, &boundary, RecoveryStage::Fallback)
            .unwrap()
            .provider,
        "saved"
    );
    control.alternate = true;
    for failure in [
        RecoveryFailure::Throttled,
        RecoveryFailure::Quota,
        RecoveryFailure::Retryable,
    ] {
        boundary.failure = failure;
        control.quota = Some(false);
        assert_eq!(
            select(&control, &boundary, RecoveryStage::Primary)
                .unwrap()
                .provider,
            "unknown-quota"
        );
    }
    boundary.failure = RecoveryFailure::Quota;
    control.quota = None;
    assert_eq!(
        select(&control, &boundary, RecoveryStage::Primary)
            .unwrap()
            .provider,
        "unknown-quota"
    );
    control.quota = Some(true);
    assert_eq!(
        select(&control, &boundary, RecoveryStage::Primary)
            .unwrap()
            .provider,
        "saved"
    );
}

struct DisarmAtSubmit<'a> {
    state: &'a TestState,
    instance: InstanceRef,
}

impl RecoveryControl for DisarmAtSubmit<'_> {
    fn harness(&self) -> &'static str {
        "codex"
    }
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn mode(&self) -> SendMode {
        SendMode::Start
    }
    fn read_boundary(&self, _: &SessionAddress) -> Result<Option<RecoveryBoundary>, ReadError> {
        unreachable!()
    }
    fn quota(&self, _: &str, _: &str, _: u8) -> Option<bool> {
        None
    }
    fn credential(&self, _: &str, _: &str, _: &str) -> Option<RecoveryCredential> {
        unreachable!()
    }
    fn submit(
        &self,
        _: &SessionAddress,
        _: &RecoveryBoundary,
        _: &RecoveryRoute,
        permit: RecoveryPermit<'_>,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        assert!((permit.still_allowed)());
        self.state.write_disarm(json!({"version": 2, "records": [
            {"scope": self.state.0, "forbidden": true},
        ]}));
        assert!(!(permit.still_allowed)());
        Err(SubmitError::DefinitelyNotSent {
            reason: "held before native effect".into(),
        })
    }
}
#[test]
fn recovery_handoff_rereads_owner_disarm_in_native_permit() {
    let state = TestState::new();
    let profile = RecoveryProfile {
        autopilot_state_dir: state.0.clone(),
        legacy_handoff: None,
        runner: RecoveryRunner::Mcp,
        fallback_routes: Vec::new(),
    };
    let control = DisarmAtSubmit {
        state: &state,
        instance: InstanceRef {
            node: NodeRef("test-node".into()),
            instance_id: "test-owner".into(),
        },
    };
    let settings_path = state.0.join("session-autostart.json");
    write_private(&settings_path, r#"{"version": 8, "enabled": true, "sessions": []}"#);
    let address = SessionAddress {
        instance: control.instance.clone(),
        native_session_id: "test-session".into(),
    };
    let handoff = RecoveryHandoff {
        control: &control,
        boundary: RecoveryBoundary {
            turn_id: "turn".into(),
            input_item_id: "input".into(),
            cwd: state.0.to_str().unwrap().into(),
            provider: "test-provider".into(),
            model: None,
            started_at_ms: now_ms().unwrap(),
            last_work_at_ms: now_ms(),
            failure: RecoveryFailure::Interrupted,
            ancestors: Vec::new(),
        },
        route: RecoveryRoute {
            provider: "test-provider".into(),
            model: None,
        },
        attempt: RecoveryAttempt {
            stage: RecoveryStage::Primary,
            suffix: "test".into(),
            claimed: false,
        },
        boundary_key: "test".into(),
        address: &address,
        now: "2026-11-22T00:00:00Z",
        principal: &PrincipalId("test-principal".into()),
        session: &SessionRef("test-session-ref".into()),
        settings_path,
        profile: &profile,
        age_gate: &AgeGate::default(),
    };
    let plan = DispatchPlan {
        target: address.clone(),
        mode: control.mode(),
        expected_turn: None,
    };
    let key = RequestKey("test-recovery".into());
    assert!(
        matches!(handoff.submit_bounded(plan.clone(), RECOVERY_MESSAGE, &key),
        Err(SubmitError::DefinitelyNotSent { reason }) if reason == "held before native effect")
    );
    assert!(
        matches!(handoff.submit_bounded(plan, RECOVERY_MESSAGE, &key),
        Err(SubmitError::DefinitelyNotSent { reason }) if reason == "Owner automation disarm holds native recovery")
    );
}

#[test]
fn only_confirmed_exhaustion_with_explicit_wait_and_no_alternate_is_waiting() {
    let mut control = RouteControl {
        target: SessionAddress {
            instance: InstanceRef { node: NodeRef("local".into()), instance_id: "owner".into() },
            native_session_id: "thread".into(),
        }, quota: Some(false), alternate: false, capacity: false,
    };
    let mut boundary = RecoveryBoundary {
        turn_id: "failed-turn".into(), input_item_id: "user-input".into(),
        cwd: "/project".into(), provider: "saved".into(), model: Some("saved-model".into()),
        started_at_ms: 1000, last_work_at_ms: Some(1000), failure: RecoveryFailure::Quota,
        ancestors: vec![],
    };
    let profile = serde_json::from_value(json!({"autopilot_state_dir":"/state",
        "fallback_routes":[{"workspace":"/project","provider":"alternate","model":"replacement"}]})).unwrap();
    for (quota, wait, alternate, failure, expected) in [
        (Some(false), true, false, RecoveryFailure::Quota, true),
        (None, true, false, RecoveryFailure::Quota, false),
        (Some(false), false, false, RecoveryFailure::Quota, false),
        (Some(false), true, true, RecoveryFailure::Quota, false),
        (Some(false), true, false, RecoveryFailure::Throttled, false),
        (Some(true), true, false, RecoveryFailure::Quota, false),
    ] {
        control.quota = quota;
        control.alternate = alternate;
        boundary.failure = failure;
        let settings = serde_json::from_value(json!({"version":8,"enabled":true,"waitForQuota":wait,"sessions":[]})).unwrap();
        let (route, waiting) = super::profile::select_route_observed(
            &profile, &settings, &QuotaPolicy::default(), &control.target, &boundary, &control, RecoveryStage::Primary);
        assert_eq!(waiting, expected);
        if waiting { assert!(route.is_none()); }
        assert_eq!(route, select_route(&profile, &settings, &QuotaPolicy::default(), &control.target, &boundary, &control, RecoveryStage::Primary));
    }
}
