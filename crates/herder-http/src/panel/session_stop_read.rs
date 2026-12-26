//! Read-only human-stop evidence from the exact resolved owner.
use super::*;

pub(super) fn resolved_binding<'a>(
    host: &str,
    harness: &str,
    id: &str,
    target: &'a Value,
) -> Option<(&'a str, &'a str)> {
    let owner = &target["owner"];
    let reference = target["session_ref"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    let instance = owner["instance_ref"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    (target["complete"] == true
        && owner["node_ref"] == host
        && owner["harness"] == harness
        && owner["native_session_id"] == id)
        .then_some((reference, instance))
}

/// The returned bool proves only the human-stop hold, not any other session state.
pub(super) fn verified_held(
    host: &str,
    harness: &str,
    id: &str,
    target: &Value,
    context: &Value,
) -> Option<bool> {
    let (reference, instance) = resolved_binding(host, harness, id, target)?;
    if context["session_ref"] != reference
        || context["node_ref"] != host
        || context["instance_ref"] != instance
        || context["address"]["native_session_id"] != id
        || context["address"]["instance"]["node"] != host
        || context["address"]["instance"]["instance_id"] != instance
    {
        return None;
    }
    context["human_stop"]["held"].as_bool()
}

/// Only the existing session-page guard may open a named diagnostic read.
#[derive(Clone)]
pub(crate) struct SessionStopRead {
    panel: Panel,
    guard_sessions: bool,
    owner_sso: Option<Arc<crate::oauth::OAuthService>>,
}
impl SessionStopRead {
    pub(crate) fn new(
        panel: Panel,
        guard_sessions: bool,
        owner_sso: Option<Arc<crate::oauth::OAuthService>>,
    ) -> Self {
        Self {
            panel,
            guard_sessions,
            owner_sso,
        }
    }
    pub(crate) async fn held(
        &self,
        headers: &axum::http::HeaderMap,
        host: &str,
        harness: &str,
        id: &str,
    ) -> Option<bool> {
        if self.guard_sessions {
            self.owner_sso.as_ref()?.check_owner(headers).await.ok()?;
        }
        let (owner, target) = self.panel.target(harness, Some(host), id).await.ok()?;
        let (reference, _) = resolved_binding(host, harness, id, &target)?;
        let context = owner
            .call("session_context", json!({"session_ref":reference}))
            .await
            .ok()?;
        verified_held(host, harness, id, &target, &context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_typed_owner_receipt_is_evidence() {
        let target = json!({"complete":true,"session_ref":"ref","owner":{"node_ref":"h","harness":"codex","native_session_id":"id","instance_ref":"i"}});
        let context = json!({"session_ref":"ref","node_ref":"h","instance_ref":"i","address":{"native_session_id":"id","instance":{"node":"h","instance_id":"i"}},"human_stop":{"held":true}});
        assert_eq!(
            verified_held("h", "codex", "id", &target, &context),
            Some(true)
        );
        let mut false_context = context.clone();
        false_context["human_stop"]["held"] = json!(false);
        assert_eq!(
            verified_held("h", "codex", "id", &target, &false_context),
            Some(false)
        );
        for pointer in [
            "/session_ref",
            "/node_ref",
            "/instance_ref",
            "/address/native_session_id",
            "/address/instance/node",
            "/address/instance/instance_id",
            "/human_stop/held",
        ] {
            for value in [Value::Null, json!("false"), json!(0)] {
                let mut invalid = context.clone();
                *invalid.pointer_mut(pointer).unwrap() = value;
                assert_eq!(
                    verified_held("h", "codex", "id", &target, &invalid),
                    None,
                    "{pointer}"
                );
            }
        }
        for pointer in [
            "/complete",
            "/session_ref",
            "/owner/node_ref",
            "/owner/harness",
            "/owner/native_session_id",
            "/owner/instance_ref",
        ] {
            let mut invalid = target.clone();
            *invalid.pointer_mut(pointer).unwrap() = Value::Null;
            assert_eq!(
                verified_held("h", "codex", "id", &invalid, &context),
                None,
                "{pointer}"
            );
        }
    }
}
