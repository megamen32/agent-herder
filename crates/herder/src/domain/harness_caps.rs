use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct HarnessCaps {
    pub harness: String,
    pub stop_hook_ingress: Option<String>,
    pub single_turn: bool,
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
