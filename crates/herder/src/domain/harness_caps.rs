use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct HarnessCaps {
    pub harness: String,
    pub stop_hook_ingress: Option<String>,
    pub single_turn: bool,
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
        Ok(Self {
            harness: harness.into(),
            stop_hook_ingress: caps
                .get("stopHook")
                .and_then(|v| v["ingressId"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
            single_turn: caps.get("singleTurn") == Some(&Value::Bool(true)),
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
        })
    }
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
}
