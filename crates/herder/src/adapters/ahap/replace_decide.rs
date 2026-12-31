//! Decisions of a runner swap as pure functions: what the new runner must keep, whether it runs
//! `init` now, and how a failure is worded (bounded; remote text is cut and never echoed whole).
use super::AhapError;
use serde_json::Value;

/// Values herder reads once when it builds an owner: a swap may not change them.
const PINNED: [&str; 5] = [
    "/deliveryModes",
    "/nativeProtocol",
    "/nativeStartAdmission",
    "/nativeAutomaticContinuation",
    "/browserFeatures/guardedRecovery",
];

/// Longest remote method name carried into an error.
const METHOD_MAX: usize = 64;

/// Whether the new runner can take over: every old method is still advertised and the pinned
/// values are unchanged. Anything else may be added or changed.
pub(super) fn compatible(old: &Value, new: &Value) -> Result<(), String> {
    let advertised = methods(new);
    if let Some(missing) = methods(old).into_iter().find(|method| !advertised.contains(method)) {
        return Err(format!("method {} is no longer advertised", bounded(missing, METHOD_MAX)));
    }
    match PINNED.iter().find(|key| old.pointer(key) != new.pointer(key)) {
        Some(key) => Err(format!("{key} changed")),
        None => Ok(()),
    }
}

fn methods(caps: &Value) -> Vec<&str> {
    caps.pointer("/methods")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// The new runner runs `init` during the swap only when the old one had completed its own.
pub(super) fn eager_init(old_init_pending: bool, old_has_init: bool, new_has_init: bool) -> bool {
    !old_init_pending && old_has_init && new_has_init
}

/// Whether the new runner still owes its first `init` after the swap.
pub(super) fn new_init_pending(eager: bool, new_has_init: bool) -> bool {
    new_has_init && !eager
}

/// Only a runner that is still usable has a process to retire.
pub(super) fn needs_retire(usable: bool) -> bool {
    usable
}

pub(super) fn retired(group_gone: bool) -> Result<(), String> {
    if group_gone {
        Ok(())
    } else {
        Err("old runner process group still alive after kill".to_owned())
    }
}

/// Bounded wording of a startup failure; no remote text is echoed.
pub(super) fn startup_text(error: &AhapError) -> String {
    match error {
        AhapError::Initialization { phase, cause } => {
            format!("{phase} failed: {}", cause_kind(cause.as_ref()))
        }
        other => cause_kind(other).to_owned(),
    }
}

pub(super) fn cause_kind(error: &AhapError) -> &'static str {
    match error {
        AhapError::InvalidConfig => "invalid configuration",
        AhapError::Incompatible(message) => message,
        AhapError::Protocol => "protocol error",
        AhapError::Remote => "refused the request",
        AhapError::BeforeSend => "not sent",
        AhapError::OutcomeUnknown | AhapError::Unavailable => "stopped responding",
        _ => "failed",
    }
}

/// The first `max` characters of `text`.
pub(super) fn bounded(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn caps(methods: Value, extra: Value) -> Value {
        let mut value = json!({"methods": methods});
        if let (Some(base), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
            for (k, v) in extra {
                base.insert(k.clone(), v.clone());
            }
        }
        value
    }

    #[test]
    fn compatible_table() {
        let full = json!({"deliveryModes": ["queue"], "nativeProtocol": "v2", "nativeStartAdmission": "steer", "nativeAutomaticContinuation": true, "browserFeatures": {"guardedRecovery": true}});
        let old = caps(json!(["init", "sendMessage"]), full.clone());
        let mut more = full.clone();
        more["extra"] = json!(1);
        let cases: Vec<(&str, Value, Value, Result<(), &str>)> = vec![
            ("identical", old.clone(), old.clone(), Ok(())),
            ("added method and key", old.clone(), caps(json!(["init", "sendMessage", "listSessions"]), more.clone()), Ok(())),
            ("changed runner name", caps(json!(["init", "sendMessage"]), full.clone()), caps(json!(["init", "sendMessage"]), {let mut f = full.clone(); f["runner"] = json!("new"); f}), Ok(())),
            ("method removed", old.clone(), caps(json!(["init"]), full.clone()), Err("sendMessage")),
            ("delivery modes changed", old.clone(), caps(json!(["init", "sendMessage"]), {let mut f = full.clone(); f["deliveryModes"] = json!(["steer"]); f}), Err("/deliveryModes")),
            ("native protocol removed", old.clone(), caps(json!(["init", "sendMessage"]), {let mut f = full.clone(); f.as_object_mut().unwrap().remove("nativeProtocol"); f}), Err("/nativeProtocol")),
            ("guarded recovery changed", old.clone(), caps(json!(["init", "sendMessage"]), {let mut f = full.clone(); f["browserFeatures"]["guardedRecovery"] = json!(false); f}), Err("/browserFeatures/guardedRecovery")),
            ("pinned key appears", caps(json!(["init"]), json!({})), caps(json!(["init"]), json!({"deliveryModes": ["queue"]})), Err("/deliveryModes")),
            ("pinned key absent on both", caps(json!(["init"]), json!({})), caps(json!(["init"]), json!({})), Ok(())),
        ];
        for (name, old, new, want) in cases {
            let got = compatible(&old, &new);
            match (got, want) {
                (Ok(()), Ok(())) => {}
                (Err(text), Err(fragment)) => assert!(text.contains(fragment), "{name}: {text}"),
                (got, want) => panic!("{name}: got {got:?}, want {want:?}"),
            }
        }
    }

    #[test]
    fn method_name_from_remote_is_bounded() {
        let long = "m".repeat(500);
        let old = caps(json!([long]), json!({}));
        let new = caps(json!([]), json!({}));
        let text = compatible(&old, &new).unwrap_err();
        assert!(text.len() < 120, "{text}");
    }

    #[test]
    fn eager_init_table() {
        assert!(eager_init(false, true, true));
        assert!(!eager_init(true, true, true));
        assert!(!eager_init(false, false, false));
        assert!(!eager_init(false, true, false));
    }

    #[test]
    fn new_init_pending_table() {
        assert!(new_init_pending(false, true));
        assert!(!new_init_pending(true, true));
        assert!(!new_init_pending(false, false));
    }

    #[test]
    fn retirement_table() {
        assert!(needs_retire(true));
        assert!(!needs_retire(false));
        assert_eq!(retired(true), Ok(()));
        assert!(retired(false).is_err());
    }

    #[test]
    fn startup_wording_names_the_phase_only() {
        assert_eq!(startup_text(&AhapError::InvalidConfig), "invalid configuration");
        let init = AhapError::Initialization { phase: "init", cause: Box::new(AhapError::Remote) };
        assert_eq!(startup_text(&init), "init failed: refused the request");
        assert_eq!(startup_text(&AhapError::Protocol), "protocol error");
    }

    #[test]
    fn bounded_cuts_by_characters() {
        assert_eq!(bounded("abcdef", 3), "abc");
        assert_eq!(bounded("ab", 3), "ab");
        assert_eq!(bounded("жжж", 2), "жж");
    }
}
