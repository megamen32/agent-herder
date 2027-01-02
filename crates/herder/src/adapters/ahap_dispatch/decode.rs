use super::*;
use crate::{
    adapters::ahap_contract::{Extension, ExtensionReceipt, HistoryOptions, HistorySpan, ListExtensionsOptions, SkillSwitchOptions, SkillSwitchResult},
    domain::{extension_change::ExtensionChange, extensions::valid_project},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::de::DeserializeOwned;

fn exact(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        !s.trim().is_empty()
            && s.encode_utf16().count() <= 4096
            && !s.chars().any(|c| c.is_ascii_control())
    })
}

pub(super) fn params(method: &str, mut v: Value, browser: bool) -> Result<Params, Fault> {
    let fields = v.as_object_mut().ok_or(PARAMS)?;
    if method == "respondPermission"
        && let Some(alias) = fields.remove("sessionId")
        && fields.entry("id").or_insert(alias.clone()) != &alias
    {
        return Err(PARAMS);
    }
    let (required, optional) = match method {
        "init"
        | "isReady"
        | "getExecutionProfile"
        | "listActiveSessions"
        | "getSessionSnapshotReceipt"
        | "listModels"
        | "subscribeEvents"
        | "pollEvents"
        | "listProjects" => ("", ""),
        "listSessions" | "listExtensions" => ("", "options"),
        "validateTurnModel" => ("model", ""),
        "findNamedSessions" => ("name cwd", ""),
        "getSession" => ("id", "options"),
        "observeTurn" => ("id", "turnId lastMessageId"),
        "getCoordinationMessageAdmission" => ("id inputId", ""),
        "getMessageAdmission" => ("id inputId", "cwd"),
        "getCodexHistoryPage" => ("id limit", "cursor"),
        "getSessionMessages" | "getSessionMessagesPage" => ("id", "limit"),
        "readModelCatalog" => ("", "forceRefresh"),
        "createSession" | "createSessionWithOptions" | "applyExtension" | "applySkillSwitch" | "listHistory" => ("options", ""),
        "renameSession" | "sendMessage" | "sendActiveMessage" | "compactSession"
        | "setPermissions" => ("id options", ""),
        "stopSession" => ("id", "inputId"),
        "cancelTurn" => ("id", "inputId inputMessageId"),
        "recover" | "forkSession" => ("id", "message"),
        "respondPermission" => ("id permissionId response", "remember expectedDetail"),
        "setServiceTier" => ("id tier", ""),
        "changeModel" => ("id model", ""),
        "setSessionPinned" => ("id pinned", ""),
        _ => ("id", ""),
    };
    if required.split_whitespace().any(|k| !fields.contains_key(k))
        || fields.iter().any(|(k, x)| {
            !required
                .split_whitespace()
                .chain(optional.split_whitespace())
                .any(|s| s == k)
                || x.is_null()
                || (k == "options" && !x.is_object())
                || (x.is_string() && k != "message" && !exact(x))
        })
    {
        return Err(PARAMS);
    }
    let o = &v["options"];
    let valid = match method {
        "listSessions" => {
            o.get("limit")
                .is_none_or(|x| matches!(x.as_u64(), Some(1..=9007199254740991)))
                && o.get("cwd")
                    .is_none_or(|x| x.as_str().is_some_and(|s| s.starts_with('/')))
        }
        "listExtensions" => {
            typed::<Option<ListExtensionsOptions>>(o)
                && o.get("cwd")
                    .is_none_or(|x| x.as_str().is_some_and(valid_project))
        }
        "applyExtension" => typed::<ExtensionChange>(o),
        "applySkillSwitch" => typed::<SkillSwitchOptions>(o)
            && o["changes"].as_array().is_some_and(|changes| (1..=256).contains(&changes.len())),
        "listHistory" => typed::<HistoryOptions>(o),
        "createSession" | "createSessionWithOptions" => {
            exact(&o["name"]) && o["cwd"].as_str().is_some_and(|s| s.starts_with('/'))
        }
        "renameSession" => exact(&o["title"]) && o.get("expectedPriorTitle").is_none_or(exact),
        "compactSession" => exact(&o["inputId"]),
        "sendMessage" | "sendActiveMessage" => {
            o["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && (!browser || crate::domain::attachment::browser_message_fits(s)))
                && o.get("queue").is_none_or(Value::is_boolean)
                && o.get("inputId").is_none_or(exact)
                && (method != "sendActiveMessage"
                    || (exact(&o["inputId"])
                        && o["queue"] != true
                        && o.get("steer").is_none_or(|v| v == true)
                        && o.get("activeTurnOnly").is_none_or(|v| v == true)
                        && o.get("origin").is_none_or(|v| v == "automation")
                        && o.get("attachments").is_none()))
        }
        _ => true,
    };
    let p: Params = serde_json::from_value(v).map_err(|_| PARAMS)?;
    if !valid || p.expected_detail.as_ref().is_some_and(|detail| !detail.valid() || p.remember == Some(true)) || p.limit.is_some_and(|n| n == 0 || (browser && n > 200)) {
        return Err(PARAMS);
    }
    Ok(p)
}

fn typed<T: DeserializeOwned>(v: &Value) -> bool {
    T::deserialize(v).is_ok()
}

pub(super) fn result(call: &Call, mut v: Value) -> Result<Value, Fault> {
    let m = call.method();
    let id = call.params.id.as_deref();
    let rows = |x: &Value| {
        x.as_array()
            .is_some_and(|a| a.iter().all(|r| exact(&r["id"])))
    };
    let valid = match m {
        "init" | "validateTurnModel" | "invalidateHistory" | "subscribeEvents" => v.is_null(),
        "isReady" => v.is_boolean(),
        "getExecutionProfile" => v.is_object() && typed::<BTreeMap<String, String>>(&v),
        "listModels" => typed::<Vec<String>>(&v),
        "listExtensions" => typed::<Vec<Extension>>(&v),
        "applyExtension" => typed::<ExtensionReceipt>(&v),
        "applySkillSwitch" => typed::<Vec<SkillSwitchResult>>(&v),
        "pollEvents" => v.is_object() && typed::<EventBatch>(&v),
        "getTranscript" | "getCoordinationActiveTurnId" => v.is_null() || v.is_string(),
        "listSessions" | "listActiveSessions" | "findNamedSessions" | "listProjects" => {
            if let (Some(a), Some(limit)) = (
                v.as_array_mut(),
                call.params
                    .options
                    .as_ref()
                    .and_then(|o| o["limit"].as_u64()),
            ) {
                a.truncate(limit as usize);
            }
            rows(&v)
        }
        "getSession" | "getQueuedContinuationState" => v.is_null() || v["id"].as_str() == id,
        "getParent" | "getFirstUserMessage" => v.is_null() || exact(&v["id"]),
        "createSession" | "createSessionWithOptions" => exact(&v["id"]),
        "listChildren" => rows(&v),
        "getSessionMessages" => v.is_null() || rows(&v),
        "listHistory" => typed::<HistorySpan>(&v),
        "getSessionMessagesPage" => {
            v.is_null()
                || (v["sessionId"].as_str() == id
                    && rows(&v["messages"])
                    && v["complete"].is_boolean()
                    && v["source"] == "native-db")
        }
        "getCodexHistoryPage" => v.is_null() || (v["data"].is_array() ^ v["events"].is_array()),
        "getRawTranscript" => {
            v.is_null()
                || (v["complete"].is_boolean()
                    && v["source"].is_object()
                    && v["bytes_base64"]
                        .as_str()
                        .is_some_and(|s| STANDARD.decode(s).is_ok()))
        }
        "readCompletionState" => {
            v.is_null() || (v["sessionId"].as_str() == id && exact(&v["turnId"]))
        }
        "getNativeWorkspaceDirectory" => {
            v.is_null() || (v["sessionId"].as_str() == id && exact(&v["cwd"]))
        }
        "observeTurn" => {
            typed::<crate::adapters::ahap_contract::ObserveTurnResult>(&v)
                && v["sessionId"].as_str() == id
                && match call.params.turn_id.as_deref() {
                    Some(turn) => v["turnId"] == turn,
                    None => v.get("turnId").is_none(),
                }
        }
        "getPermissionState" => v.is_null() || v["target"]["sessionId"].as_str() == id,
        // A confirmed fork names the new session, not the source of the call.
        "forkSession" => typed::<ControlResult>(&v)
            && if v["ok"] == true {
                exact(&v["sessionId"]) && v["sessionId"].as_str() != id
            } else {
                v.get("sessionId").is_none_or(|x| x.as_str() == id || (exact(x) && v["nonRetryable"] == true))
            },
        "getNativeMessageLinkage" => v.is_null() || typed::<BTreeMap<String, String>>(&v),
        "getSessionSettings" => ["model", "reasoningEffort", "serviceTier"]
            .iter()
            .all(|k| v.get(k).is_some_and(|x| x.is_null() || x.is_string())),
        "getServiceTier" => v["sessionId"].as_str() == id && v["canSet"].is_boolean(),
        "getSessionSnapshotReceipt" => {
            v["exhaustive"].is_boolean() && exact(&v["source"]) && exact(&v["observedAt"])
        }
        "getMessageAdmission" | "getCoordinationMessageAdmission" => matches!(
            v["state"].as_str(),
            Some("not_found" | "admitted" | "failed" | "unknown")
        ),
        "cancelTurn" if call.params.input_message_id.is_some() => {
            v["cancelled"].is_boolean()
                && v["sessionId"].as_str() == id
                && v["inputMessageId"].as_str() == call.params.input_message_id.as_deref()
        }
        "readModelCatalog" => {
            v["models"].is_array() && matches!(v["source"].as_str(), Some("live" | "config"))
        }
        _ => {
            v.is_object()
                && typed::<ControlResult>(&v)
                && v.get("sessionId").is_none_or(|x| x.as_str() == id)
        }
    };
    valid.then_some(v).ok_or(BAD_RESULT)
}
