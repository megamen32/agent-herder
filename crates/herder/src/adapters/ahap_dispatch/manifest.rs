//! Local ports and AHAP initialize share one adapter manifest.
#[cfg(test)]
use crate::domain::extensions::ExtensionCaps;
use crate::domain::harness_caps::HarnessCaps;
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(crate) const DEFAULT: &str = "codex";
pub(crate) const CREATE_MODEL_OWNER: &str = "opencode";

pub(crate) fn declarations(name: &str) -> Value {
    match name {
        DEFAULT => json!({"turnReceipt":true,"scanWorkspaces":true,"exclusiveWriter":true,
            "nativeWorkflowTurns":true,"quotaProvider":"codex"}),
        CREATE_MODEL_OWNER => {
            json!({"create":true,"modelAtCreate":true,"noticeHold":true,"callbackAlias":"openchamber","idleContinuation":true,"idleSessionCosts":true,
                "extensions":{
                    "mcp":{"scopes":["global","project"],"transports":["stdio","http"],"actions":["list","add","remove","enable","disable"]},
                     "skill":{"scopes":["global","project"],"actions":["list","add","remove","enable","disable","project_only"]}}})
        }
        "claude" => json!({"cloudParentHost":"claude-web"}),
        "chatgpt" => {
            json!({"singleTurn":true,"idleSessionCosts":true,"oneContinueInARow":true,"sendDiagnostics":true,"foreignDraftWarnings":true,"genUiHandoff":true,
            "extensions":{"mcp":{"scopes":["global"],"transports":["http"],"actions":["list","add","remove","enable"],"enableByDisplayName":true}}})
        }
        "zai" => json!({"preclickDiagnostics":true}),
        _ => json!({}),
    }
}

pub(crate) fn browser_init(mut init: Value) -> Value {
    let extra = declarations(init["harness"].as_str().unwrap());
    init["capabilities"]
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    init
}

/// For legacy ports carrying only a binding id, project the same initialize block.
fn local() -> &'static [HarnessCaps] {
    static LOCAL: LazyLock<[HarnessCaps; 5]> = LazyLock::new(|| {
        [DEFAULT, CREATE_MODEL_OWNER, "claude", "chatgpt", "zai"].map(|id| {
            HarnessCaps::from_init(&json!({"harness":id,"capabilities":declarations(id)}))
                .expect("valid local adapter manifest")
        })
    });
    &*LOCAL
}

pub(crate) fn caps(name: &str) -> &'static HarnessCaps {
    static EMPTY: LazyLock<HarnessCaps> = LazyLock::new(HarnessCaps::default);
    local().iter().find(|c| c.harness == name).unwrap_or(&EMPTY)
}

pub(crate) fn callback_owner(name: &str) -> &str {
    local()
        .iter()
        .find(|c| c.callback_alias.as_deref() == Some(name))
        .map_or(name, |c| c.harness.as_str())
}

pub(crate) fn quota_provider(provider: &str) -> bool {
    caps(DEFAULT).quota_provider.as_deref() == Some(provider)
}

pub(crate) fn quota_model(model: &str) -> Option<&str> {
    let (provider, id) = model.split_once('/')?;
    quota_provider(provider).then_some(id)
}

/// The part of a local manifest that callers of a native owner need: whether it
/// can create a chat and what it can attach.
pub fn local_extensions(name: &str) -> Value {
    let mut declared = declarations(name);
    if let Some(fields) = declared.as_object_mut() {
        fields.retain(|key, _| matches!(key.as_str(), "create" | "extensions"));
    }
    declared
}

#[test]
fn local_port_contracts() {
    assert_eq!(declarations(CREATE_MODEL_OWNER)["idleContinuation"], true);
    assert_eq!(callback_owner("openchamber"), "opencode");
    assert_eq!(
        local_extensions("chatgpt")["extensions"]["mcp"]["actions"],
        json!(["list", "add", "remove", "enable"])
    );
    assert_eq!(local_extensions("chatgpt")["extensions"]["mcp"]["enableByDisplayName"], true);
    assert!(local_extensions("opencode")["extensions"]["mcp"]["enableByDisplayName"].is_null());
    assert_eq!(callback_owner("other"), "other");
    for id in ["chatgpt", "opencode", "codex", "claude"] {
        let profile = super::Profile::new(id, &["init"]).unwrap();
        assert_eq!(
            profile.initialize_result()["capabilities"],
            json!({"methods":["init"]})
        );
        let init = profile.with_local_manifest().initialize_result();
        for (key, value) in declarations(id).as_object().unwrap() {
            assert_eq!(init["capabilities"][key], *value);
        }
    }
    assert_eq!(quota_model("codex/gpt"), Some("gpt"));
    assert_eq!(quota_model("other/gpt"), None);
    assert_eq!(quota_model("gpt"), None);
    for name in ["codex", "opencode", "chatgpt", "zai", "claude", "other"] {
        let c = caps(name);
        let init = browser_init(json!({"harness":name,"capabilities":{"methods":[]}}));
        assert_eq!(init["capabilities"]["methods"], json!([]));
        assert_eq!(
            HarnessCaps::from_init(&init).unwrap().single_turn,
            c.single_turn
        );
        assert_eq!(c.turn_receipt, name == "codex");
        assert_eq!(c.scan_workspaces, name == "codex");
        assert_eq!(c.exclusive_writer, name == "codex");
        assert_eq!(c.native_workflow_turns, name == "codex");
        assert_eq!(
            c.quota_provider.as_deref(),
            (name == "codex").then_some("codex")
        );
        assert_eq!(c.model_at_create, name == "opencode");
        assert_eq!(c.notice_hold, name == "opencode");
        assert_eq!(
            c.callback_alias.as_deref(),
            (name == "opencode").then_some("openchamber")
        );
        assert_eq!(c.single_turn, name == "chatgpt");
        assert_eq!(c.idle_continuation, name == CREATE_MODEL_OWNER);
        assert_eq!(c.one_continue_in_a_row, name == "chatgpt");
        assert_eq!(c.foreign_draft_warnings, name == "chatgpt");
        assert_eq!(c.send_diagnostics, name == "chatgpt");
        assert_eq!(c.preclick_diagnostics, name == "zai");
        assert_eq!(
            local_extensions(name)["create"] == true,
            name == CREATE_MODEL_OWNER
        );
        assert_eq!(
            ExtensionCaps::declared(&local_extensions(name)) != ExtensionCaps::default(),
            matches!(name, CREATE_MODEL_OWNER | "chatgpt")
        );
        assert_eq!(
            c.cloud_parent_host.as_deref(),
            (name == "claude").then_some("claude-web")
        );
    }
}
