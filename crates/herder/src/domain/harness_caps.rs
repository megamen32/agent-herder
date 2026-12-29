use serde_json::Value;

#[test]
fn capabilities_are_opt_in_even_for_familiar_names() {
    for (name, block, expected) in [
        ("codex", serde_json::json!({}), false),
        ("other", serde_json::json!({"turnReceipt":"true"}), false),
        ("other", serde_json::json!({"turnReceipt":true}), true),
    ] {
        let caps =
            HarnessCaps::from_init(&serde_json::json!({"harness":name,"capabilities":block}))
                .unwrap();
        assert_eq!(caps.turn_receipt, expected);
    }
}

#[derive(Clone, Debug, Default)]
pub struct HarnessCaps {
    pub harness: String,
    pub stop_hook_ingress: Option<String>,
    pub single_turn: bool,
    pub idle_continuation: bool,
    /// The provider limits messages so tightly (429) that an answer is never
    /// continued unmarked and at most one continuation goes out without progress.
    pub one_continue_in_a_row: bool,
    /// The adapter reports GenUI handoff buttons of a finished turn and can click them.
    pub gen_ui_handoff: bool,
    pub quick_snapshot: bool,
    pub quick_snapshot_or_native: bool,
    pub quick_no_list: bool,
    pub quick_direct_first: bool,
    pub quick_direct_only: bool,
    pub full_list: bool,
    pub quick_skip_models: bool,
    pub native_parent: bool,
    pub live_empty_valid: bool,
    pub live_empty_complete: bool,
    pub live_cache: bool,
    pub observed_cli_output: bool,
    pub no_session_convert: bool,
    pub cold_transport_recovery: bool,
    pub cold_error_recovery: bool,
    pub cold_capacity_recovery: bool,
    pub cold_interrupted_recovery: bool,
    pub cold_busy_queue: bool,
    pub turn_receipt: bool,
    pub external_receipts: bool,
    pub foreign_draft_warnings: bool,
    pub scan_workspaces: bool,
    pub exclusive_writer: bool,
    pub native_workflow_turns: bool,
    pub model_at_create: bool,
    pub notice_hold: bool,
    pub send_diagnostics: bool,
    pub preclick_diagnostics: bool,
    pub callback_alias: Option<String>,
    pub cloud_parent_host: Option<String>,
    pub quota_provider: Option<String>,
    pub quota_wait: bool,
    pub quota_fallback: bool,
    pub quota_operator: bool,
    pub quota_retry_429: bool,
    pub quota_continuation_prefix: Option<String>,
    pub stop_fence: bool,
    pub stop_check_idle: bool,
    pub observe_held: bool,
    pub adopt_running: bool,
    pub resume_loaded: bool,
    pub retry_busy_writer: bool,
    pub fleet_bypass: bool,
    pub operator_question: bool,
    pub semantic_recovery: bool,
    pub suppress_nonpersonal_notice: bool,
    pub native_inventory: bool,
    pub inventory: bool,
    pub reconcile_inventory: bool,
    pub settle_completed: bool,
    /// A finished session keeps spending until it is archived (OpenCode warms its prompt cache, a ChatGPT chat stays in the owner's list).
    pub idle_session_costs: bool,
}

impl HarnessCaps {
    pub fn from_init(init: &Value) -> Result<Self, &'static str> {
        let caps = init["capabilities"]
            .as_object()
            .ok_or("AHAP capabilities object required")?;
        let harness = init["harness"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("AHAP harness required")?;
        let flag = |key: &str| caps.get(key) == Some(&Value::Bool(true));
        let text = |key: &str| {
            caps.get(key)?
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .map(str::to_owned)
        };
        Ok(Self {
            harness: harness.into(),
            stop_hook_ingress: caps
                .get("stopHook")
                .and_then(|v| v["ingressId"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
            quick_snapshot: caps.get("quickSnapshot") == Some(&Value::Bool(true)),
            quick_snapshot_or_native: caps.get("quickSnapshotOrNative") == Some(&Value::Bool(true)),
            quick_no_list: caps.get("quickNoList") == Some(&Value::Bool(true)),
            quick_direct_first: caps.get("quickDirectFirst") == Some(&Value::Bool(true)),
            quick_direct_only: caps.get("quickDirectOnly") == Some(&Value::Bool(true)),
            full_list: caps.get("fullList") == Some(&Value::Bool(true)),
            quick_skip_models: caps.get("quickSkipModels") == Some(&Value::Bool(true)),
            native_parent: caps.get("nativeParent") == Some(&Value::Bool(true)),
            live_empty_valid: caps.get("liveEmptyValid") == Some(&Value::Bool(true)),
            live_empty_complete: caps.get("liveEmptyComplete") == Some(&Value::Bool(true)),
            live_cache: caps.get("liveCache") == Some(&Value::Bool(true)),
            observed_cli_output: caps.get("observedCliOutput") == Some(&Value::Bool(true)),
            no_session_convert: caps.get("noSessionConvert") == Some(&Value::Bool(true)),
            cold_transport_recovery: caps.get("coldTransportRecovery") == Some(&Value::Bool(true)),
            cold_error_recovery: caps.get("coldErrorRecovery") == Some(&Value::Bool(true)),
            cold_capacity_recovery: caps.get("coldCapacityRecovery") == Some(&Value::Bool(true)),
            cold_interrupted_recovery: caps.get("coldInterruptedRecovery")
                == Some(&Value::Bool(true)),
            cold_busy_queue: caps.get("coldBusyQueue") == Some(&Value::Bool(true)),
            single_turn: flag("singleTurn"),
            idle_continuation: flag("idleContinuation"),
            one_continue_in_a_row: flag("oneContinueInARow"),
            gen_ui_handoff: flag("genUiHandoff"),
            turn_receipt: flag("turnReceipt"),
            external_receipts: flag("externalReceipts"),
            foreign_draft_warnings: flag("foreignDraftWarnings"),
            scan_workspaces: flag("scanWorkspaces"),
            exclusive_writer: flag("exclusiveWriter"),
            native_workflow_turns: flag("nativeWorkflowTurns"),
            model_at_create: flag("modelAtCreate"),
            notice_hold: flag("noticeHold"),
            send_diagnostics: flag("sendDiagnostics"),
            preclick_diagnostics: flag("preclickDiagnostics"),
            callback_alias: text("callbackAlias"),
            cloud_parent_host: text("cloudParentHost"),
            quota_provider: text("quotaProvider"),
            quota_wait: caps.get("quotaWait") == Some(&Value::Bool(true)),
            quota_fallback: caps.get("quotaFallback") == Some(&Value::Bool(true)),
            quota_operator: caps.get("quotaOperator") == Some(&Value::Bool(true)),
            quota_retry_429: caps.get("quotaRetry429") == Some(&Value::Bool(true)),
            quota_continuation_prefix: caps
                .get("quotaContinuationPrefix")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            stop_fence: caps.get("stopFence") == Some(&Value::Bool(true)),
            stop_check_idle: caps.get("stopCheckIdle") == Some(&Value::Bool(true)),
            observe_held: caps.get("observeHeld") == Some(&Value::Bool(true)),
            adopt_running: caps.get("adoptRunning") == Some(&Value::Bool(true)),
            resume_loaded: caps.get("resumeLoaded") == Some(&Value::Bool(true)),
            retry_busy_writer: caps.get("retryBusyWriter") == Some(&Value::Bool(true)),
            fleet_bypass: caps.get("fleetBypass") == Some(&Value::Bool(true)),
            operator_question: caps.get("operatorQuestion") == Some(&Value::Bool(true)),
            semantic_recovery: caps.get("semanticRecovery") == Some(&Value::Bool(true)),
            suppress_nonpersonal_notice: caps.get("suppressNonpersonalNotice") == Some(&Value::Bool(true)),
            native_inventory: caps.get("nativeInventory") == Some(&Value::Bool(true)),
            inventory: caps.get("inventory") == Some(&Value::Bool(true)),
            reconcile_inventory: caps.get("reconcileInventory") == Some(&Value::Bool(true)),
            settle_completed: caps.get("settleCompleted") == Some(&Value::Bool(true)),
            idle_session_costs: flag("idleSessionCosts"),
        })
    }
}

/// A local create-model binding owns dispatch even when the caller supplied an override.
pub(crate) fn workflow_target<'a>(
    local: Option<(&'a str, &HarnessCaps)>,
    requested: Option<&'a str>,
) -> (Option<&'a str>, bool) {
    match local {
        Some((id, caps)) if caps.model_at_create => (Some(id), true),
        _ => (requested, false),
    }
}

pub(crate) fn leader_model(caps: &HarnessCaps, requested: Option<&str>) -> Option<String> {
    requested
        .filter(|_| !caps.model_at_create)
        .map(str::to_owned)
}

#[test]
fn workflow_binding_and_leader_model() {
    let standard = HarnessCaps::default();
    let bound = HarnessCaps {
        model_at_create: true,
        ..Default::default()
    };
    for (local, requested, expected) in [
        (
            Some(("bound", &bound)),
            Some("override"),
            (Some("bound"), true),
        ),
        (Some(("default", &standard)), None, (None, false)),
        (
            Some(("custom", &standard)),
            Some("override"),
            (Some("override"), false),
        ),
        (None, Some("remote"), (Some("remote"), false)),
        (None, None, (None, false)),
    ] {
        assert_eq!(workflow_target(local, requested), expected);
    }
    assert_eq!(
        leader_model(&standard, Some("model")).as_deref(),
        Some("model")
    );
    assert_eq!(leader_model(&bound, Some("model")), None);
    assert_eq!(leader_model(&standard, None), None);
}

/// A personal override has no explicit selector, but still needs a stop hook.
pub fn judge_applicable(caps: &HarnessCaps, enabled: bool, selector: Option<(&str, &str)>) -> bool {
    enabled
        && caps.stop_hook_ingress.as_deref().is_some_and(|id| {
            selector.is_none_or(|(harness, ingress)| harness == caps.harness && ingress == id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn launcher_capabilities_are_explicit_and_default_false() {
        let empty = HarnessCaps::from_init(&json!({"harness":"custom","capabilities":{}})).unwrap();
        assert!(!empty.stop_fence);
        assert!(!empty.stop_check_idle);
        assert!(!empty.quota_fallback);
        assert!(!empty.observe_held && !empty.adopt_running && !empty.resume_loaded);
        assert!(!empty.retry_busy_writer && !empty.fleet_bypass && !empty.operator_question);
        assert!(!empty.semantic_recovery && !empty.suppress_nonpersonal_notice);
        assert!(!empty.inventory && !empty.native_inventory && !empty.reconcile_inventory && !empty.settle_completed);
        let declared = HarnessCaps::from_init(&json!({"harness":"custom","capabilities":{
            "stopFence":true,"stopCheckIdle":true,"quotaFallback":true
        }}))
        .unwrap();
        assert!(declared.stop_fence && declared.stop_check_idle && declared.quota_fallback);
    }

    #[test]
    fn launcher_features_are_explicit_and_default_to_false() {
        let caps = HarnessCaps::from_init(&json!({"harness":"custom","capabilities":{}})).unwrap();
        assert!(!caps.quick_snapshot);
        assert!(!caps.cold_capacity_recovery);
        let caps = HarnessCaps::from_init(&json!({"harness":"custom","capabilities":{
            "quickSnapshot":true,"coldCapacityRecovery":true
        }}))
        .unwrap();
        assert!(caps.quick_snapshot);
        assert!(caps.cold_capacity_recovery);
    }

    #[test]
    fn handshake_requires_block_but_not_optional_features() {
        for bad in [
            json!({"harness":"other"}),
            json!({"harness":"other","capabilities":null}),
            json!({"harness":"other","capabilities":[]}),
            json!({"capabilities":{}}),
        ] {
            assert!(HarnessCaps::from_init(&bad).is_err());
        }
        for block in [
            json!({}),
            json!({"stopHook":{}}),
            json!({"stopHook":{"ingressId":" "}}),
        ] {
            let caps =
                HarnessCaps::from_init(&json!({"harness":"other","capabilities":block})).unwrap();
            assert!(!caps.single_turn);
            assert!(!judge_applicable(&caps, true, None));
        }
    }

    #[test]
    fn judge_requires_enabled_hook_and_matching_explicit_selector() {
        let caps = HarnessCaps::from_init(&json!({"harness":"other","capabilities":{
            "singleTurn":true,"stopHook":{"ingressId":"custom"}}}))
        .unwrap();
        assert!(caps.single_turn);
        assert!(judge_applicable(&caps, true, None));
        assert!(!judge_applicable(&caps, false, None));
        for (harness, ingress, expected) in [
            ("other", "custom", true),
            ("other", "wrong", false),
            ("wrong", "custom", false),
        ] {
            assert_eq!(
                judge_applicable(&caps, true, Some((harness, ingress))),
                expected
            );
        }
    }

    #[test]
    fn gen_ui_handoff_is_declared_by_the_adapter_not_inferred_from_its_name() {
        let empty = HarnessCaps::from_init(&json!({"harness":"any","capabilities":{}})).unwrap();
        assert!(!empty.gen_ui_handoff);
        let declared = HarnessCaps::from_init(&json!({"harness":"any","capabilities":{"genUiHandoff":true}})).unwrap();
        assert!(declared.gen_ui_handoff);
        for (name, expected) in [("chatgpt", true), ("codex", false), ("zai", false), ("unknown", false)] {
            let caps = HarnessCaps::from_init(&json!({"harness":name,"capabilities":
                crate::adapters::ahap_dispatch::manifest::declarations(name)})).unwrap();
            assert_eq!(caps.gen_ui_handoff, expected, "{name}");
        }
    }

    #[test]
    fn quota_capabilities_are_explicit_and_default_false() {
        let empty = HarnessCaps::from_init(&json!({"harness":"any","capabilities":{}})).unwrap();
        assert!(!empty.quota_wait);
        assert!(!empty.quota_fallback);
        assert!(!empty.quota_operator);
        assert!(!empty.quota_retry_429);
        let caps = HarnessCaps::from_init(&json!({"harness":"any","capabilities":{
            "quotaWait":true,"quotaFallback":true,"quotaOperator":true,"quotaRetry429":true
        }}))
        .unwrap();
        assert!(
            caps.quota_wait && caps.quota_fallback && caps.quota_operator && caps.quota_retry_429
        );
    }
}
