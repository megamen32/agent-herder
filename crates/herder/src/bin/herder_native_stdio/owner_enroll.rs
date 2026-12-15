//! Local-only enrollment entrypoint. The request key selects an exact approval
//! from the protected owner profile; native identifiers are never CLI/MCP input.
use super::{owner_launch::Ids, owner_opencode, scoped_profile::OpenedOwner};
use herder::{
    application::scoped_stop::enroll::EnrollmentReceipt,
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::address::{InstanceRef, NodeRef},
};
use serde_json::{Value, json};

pub mod profiles {
    //! Trusted local adapter bindings, available before initialize and for offline readers.
    pub const THREAD_OWNER: &str = "codex";
    pub(crate) const BUILTIN_PROVIDERS: &[&str] = &["openai", THREAD_OWNER];
    pub const HTTP_OWNER: &str = "opencode";
    const ENROLL_OWNER: &str = "chatgpt";
    pub const THREAD_LINK: &str = "codex://";
    pub const WEB_HOST: &str = "claude-web";

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum Reader {
        #[default]
        None,
        Archive,
        Yaml,
        Store,
        Mcp,
        Acp,
        External,
    }

    #[derive(Default)]
    pub struct AdapterProfile {
        pub browser: bool,
        pub enroll: bool,
        pub callback_inputs: bool,
        pub observe_messages: bool,
        pub rollout: bool,
        pub indexed_search: bool,
        pub jobs: bool,
        pub native_queue: bool,
        pub task_index: bool,
        pub web_inventory: bool,
        pub thread_binding: bool,
        pub http_binding: bool,
        pub reference: bool,
        pub reader: Reader,
        pub label: Option<&'static str>,
        pub sqlite: Option<(&'static str, &'static str)>,
    }

    pub fn profile(name: &str) -> AdapterProfile {
        use AdapterProfile as P;
        match name {
            THREAD_OWNER => P {
                thread_binding: true,
                rollout: true,
                indexed_search: true,
                reference: true,
                label: Some("Codex"),
                ..P::default()
            },
            HTTP_OWNER => P {
                http_binding: true,
                indexed_search: true,
                reference: true,
                label: Some("OpenCode"),
                sqlite: Some(("OPENCODE_DB_PATH", ".local/share/opencode/opencode.db")),
                ..P::default()
            },
            "zcode" => P {
                jobs: true,
                native_queue: true,
                task_index: true,
                indexed_search: true,
                reference: true,
                sqlite: Some(("ZCODE_DB_PATH", ".zcode/cli/db/db.sqlite")),
                ..P::default()
            },
            "claude" => P {
                web_inventory: true,
                reference: true,
                ..P::default()
            },
            ENROLL_OWNER | "deepseek" | "zai" => P {
                browser: true,
                enroll: name == ENROLL_OWNER,
                callback_inputs: name == ENROLL_OWNER,
                observe_messages: name == ENROLL_OWNER,
                reference: name != "deepseek",
                ..P::default()
            },
            "browser-chat" => P {
                reference: true,
                ..P::default()
            },
            "qoder" => P {
                reader: Reader::Archive,
                reference: true,
                ..P::default()
            },
            "fast-agent" => P {
                reader: Reader::Yaml,
                reference: true,
                ..P::default()
            },
            "minimax" | "minimax-code" => P {
                reader: Reader::Store,
                reference: name == "minimax-code",
                ..P::default()
            },
            "hermes" => P {
                reader: Reader::Mcp,
                reference: true,
                ..P::default()
            },
            "acp" => P {
                reader: Reader::Acp,
                ..P::default()
            },
            "external" | "external-ahap" => P {
                reader: Reader::External,
                ..P::default()
            },
            _ => P::default(),
        }
    }

    use herder::domain::adapter::SendMode;

    pub(crate) fn delivery_modes(
        http_binding: bool,
        caps: &serde_json::Value,
    ) -> (SendMode, SendMode) {
        use SendMode::{Queue, Start};
        if !http_binding {
            (Queue, Queue)
        } else if caps["nativeProtocol"] != "v2" {
            (Start, Start)
        } else if caps["nativeStartAdmission"] == "steer-before-turn-v1" {
            (Queue, Start)
        } else {
            (Queue, Queue)
        }
    }

    #[test]
    fn admission_is_negotiated_for_the_bound_transport() {
        use herder::domain::adapter::SendMode::{Queue, Start};
        use serde_json::json;
        let v2 = json!({"nativeProtocol":"v2","nativeStartAdmission":"steer-before-turn-v1"});
        for (bound, caps, expected) in [
            (false, json!({}), (Queue, Queue)),
            (false, v2.clone(), (Queue, Queue)),
            (true, json!({}), (Start, Start)),
            (true, json!({"nativeProtocol":"v2"}), (Queue, Queue)),
            (true, v2, (Queue, Start)),
        ] {
            assert_eq!(delivery_modes(bound, &caps), expected);
        }
    }

    #[test]
    fn offline_sources_and_reader_aliases() {
        for (name, reader) in [
            ("qoder", Reader::Archive),
            ("fast-agent", Reader::Yaml),
            ("minimax", Reader::Store),
            ("minimax-code", Reader::Store),
            ("hermes", Reader::Mcp),
            ("acp", Reader::Acp),
            ("external", Reader::External),
            ("external-ahap", Reader::External),
            ("unknown", Reader::None),
        ] {
            let p = profile(name);
            assert_eq!(p.reader, reader);
            assert!(!p.indexed_search && !p.rollout && p.sqlite.is_none());
        }
        assert!(profile("codex").rollout);
        assert!(profile("claude").web_inventory);
        for (name, env) in [("opencode", "OPENCODE_DB_PATH"), ("zcode", "ZCODE_DB_PATH")] {
            assert_eq!(profile(name).sqlite.unwrap().0, env);
            assert!(profile(name).indexed_search);
        }
    }

    #[test]
    fn adapter_contracts() {
        for (name, browser, enroll, jobs, reference) in [
            ("unknown", false, false, false, false),
            ("chatgpt", true, true, false, true),
            ("deepseek", true, false, false, false),
            ("zai", true, false, false, true),
            ("zcode", false, false, true, true),
            ("opencode", false, false, false, true),
            ("codex", false, false, false, true),
        ] {
            let p = profile(name);
            assert_eq!(
                (p.browser, p.enroll, p.jobs, p.reference),
                (browser, enroll, jobs, reference)
            );
        }
    }
}

fn verify_native(
    owner: &str,
    native: &str,
    call: impl Fn(&str, Value) -> Result<Value, ()>,
) -> Result<(), ()> {
    if native.starts_with("draft:") {
        return Err(());
    }
    let listed = call("listSessions", json!({"options":{"limit":256}}))?;
    let matches = listed
        .as_array()
        .ok_or(())?
        .iter()
        .filter(|row| row.get("id").and_then(Value::as_str) == Some(native))
        .collect::<Vec<_>>();
    if matches.len() != 1
        || matches[0].get("harness").and_then(Value::as_str) != Some(owner)
    {
        return Err(());
    }
    let exact = call("getSession", json!({"id":native}))?;
    if exact.get("id").and_then(Value::as_str) != Some(native)
        || exact.get("harness").and_then(Value::as_str) != Some(owner)
        || exact.get("needsPermission") == Some(&Value::Bool(true))
    {
        return Err(());
    }
    Ok(())
}

/// Preserve the single-key entrypoint and its exact per-entry verification.
pub fn run(
    opened: OpenedOwner,
    request_key: &str,
) -> Result<EnrollmentReceipt, Box<dyn std::error::Error>> {
    let mut receipt = None;
    run_selected(opened, &[request_key.to_string()], |confirmed| {
        receipt = Some(confirmed);
        Ok(())
    })?;
    receipt.ok_or_else(|| "existing-session enrollment produced no receipt".into())
}

/// Local-only selection of the already protected allowlist. Each successful
/// enrollment is committed and flushed before the next entry is attempted.
pub fn run_all(
    opened: OpenedOwner,
    output: &mut impl std::io::Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let keys = opened
        .owner
        .existing_sessions
        .iter()
        .map(|approval| approval.request_key.clone())
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return Err("protected owner profile has no approved existing sessions".into());
    }
    run_selected(opened, &keys, |receipt| {
        serde_json::to_writer(&mut *output, &receipt)?;
        output.write_all(b"\n")?;
        output.flush()?;
        Ok(())
    })
}

fn run_selected(
    opened: OpenedOwner,
    request_keys: &[String],
    mut confirmed: impl FnMut(EnrollmentReceipt) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    if !profiles::profile(&opened.owner.kind).enroll {
        return Err("existing-session enrollment requires a ChatGPT owner profile".into());
    }
    let approvals = request_keys
        .iter()
        .map(|key| {
            opened
                .owner
                .existing_sessions
                .iter()
                .find(|entry| &entry.request_key == key)
                .ok_or("request key is not approved in this protected owner profile")
        })
        .collect::<Result<Vec<_>, _>>()?;
    for approval in &approvals {
        if !approval.valid()
            || opened.owner.ahap_env.get("AHAP_BROWSER_ACCOUNT_SCOPE")
                != Some(&approval.account_scope)
        {
            return Err(
                "existing-session account approval does not match the pinned adapter".into(),
            );
        }
    }
    let instance = InstanceRef {
        node: NodeRef(opened.owner.node.clone()),
        instance_id: opened.owner.instance.clone(),
    };
    let principal = PrincipalId(opened.owner.principal.clone());
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let grants = vec![Grant {
        principal,
        resource: PrivateResource::Resource(format!(
            "instance:{}",
            serde_json::to_string(&instance)?
        )),
        action: Action::Write,
    }];
    // One pinned native client for this CLI invocation. Do not hold a shared
    // authority gate across the loop or reuse a list snapshot between entries.
    let (adapter, _) = owner_opencode::open_adapter(&opened.owner, &instance)?;
    for approval in approvals {
        let receipt = opened.authority.enroll_existing_session(
            &identity, &grants, &instance, approval, &Ids, &Ids,
            || verify_native(&opened.owner.kind, &approval.native_session_id,
                |method, params| adapter.raw_call(method, params).map_err(|_| ())),
        ).map_err(|error| format!(
            "existing-session enrollment refused ({error:?}); no native create or send was attempted"
        ))?;
        // An output/flush failure stops the batch too. The confirmed entry is
        // already durable and exact-key replay returns its existing receipt.
        confirmed(receipt)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[test]
    fn reads_exact_canonical_session_without_writes() {
        let calls = RefCell::new(Vec::new());
        verify_native("second-owner", "dot~conversation", |method, params| {
            calls.borrow_mut().push(method.to_string());
            Ok(match method {
                "listSessions" => json!([{"id":"dot~conversation","harness":"second-owner"}]),
                "getSession" if params["id"] == "dot~conversation" => {
                    json!({"id":"dot~conversation","harness":"second-owner","needsPermission":false})
                }
                _ => panic!("enrollment must not create, send, or use aliases"),
            })
        })
        .unwrap();
        assert_eq!(*calls.borrow(), ["listSessions", "getSession"]);
    }
    #[test]
    fn ambiguous_or_unlisted_or_foreign_ids_fail_before_get() {
        for listed in [
            json!([]),
            json!([{"id":"native","harness":"zai"}]),
            json!([{"id":"native","harness":"chatgpt"},{"id":"native","harness":"chatgpt"}]),
        ] {
            let calls = RefCell::new(0);
            assert!(
                verify_native("chatgpt", "native", |method, _| {
                    assert_eq!(method, "listSessions");
                    *calls.borrow_mut() += 1;
                    Ok(listed.clone())
                })
                .is_err()
            );
            assert_eq!(*calls.borrow(), 1);
        }
        assert!(
            verify_native("chatgpt", "draft:alias", |_, _| panic!(
                "draft aliases are not native identities"
            ))
            .is_err()
        );
    }
    #[test]
    fn get_must_match_canonical_list_identity_and_access() {
        for exact in [
            json!(null),
            json!({"id":"other","harness":"chatgpt"}),
            json!({"id":"native","harness":"zai"}),
            json!({"id":"native","harness":"chatgpt","needsPermission":true}),
        ] {
            assert!(
                verify_native("chatgpt", "native", |method, _| Ok(if method == "listSessions" {
                    json!([{"id":"native","harness":"chatgpt"}])
                } else {
                    exact.clone()
                }))
                .is_err()
            );
        }
    }
}
