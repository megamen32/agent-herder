//! The five levers of the automation, each read from its own source and kept
//! apart: the stop of one session, the hooks prohibitions, the hooks runtime,
//! the Codex quota policy and the emergency network pause. A lever that cannot
//! be read is unknown, never inactive.
use super::quota_guard;
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf};

const PAUSE_UNIT: &str = "noticeplace-ai-pause.service";
/// `timeout` exit status when it had to kill the probe.
const TIMED_OUT: i32 = 124;
const KEYS: [(&str, &str, &str); 5] = [
    (
        "session_stop",
        "Остановка конкретной сессии",
        "владелец сессии",
    ),
    ("prohibitions", "Запреты (prohibitions)", "владелец панели"),
    ("hooks", "Рантайм хуков (hooks)", "владелец панели"),
    ("quota_policy", "Квотная политика", "владелец панели"),
    (
        "network_pause",
        "Сетевая аварийная пауза Notice Place",
        "оператор узла",
    ),
];

#[derive(Debug, PartialEq)]
pub(super) struct Reading {
    pub(super) known: bool,
    pub(super) active: bool,
    pub(super) source: &'static str,
    pub(super) reason: String,
    pub(super) facts: Value,
}

fn unknown(source: &'static str, reason: &str, facts: Value) -> Reading {
    Reading {
        known: false,
        active: false,
        source,
        reason: reason.to_owned(),
        facts,
    }
}

fn explicit_identifier(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|s| !s.is_empty() && s.trim() == *s
        && s.len() <= 4096 && !s.chars().any(char::is_control))
}

/// One dimension per key, in the owner's order; `known` and `active` stay apart.
pub(super) fn separate(readings: [Reading; 5]) -> Value {
    let dimensions: Vec<Value> = KEYS
        .iter()
        .zip(readings.iter())
        .map(|(&(key, title, owner), r)| {
            let state = match (r.known, r.active) {
                (false, _) => "unknown",
                (true, true) => "active",
                (true, false) => "inactive",
            };
            json!({
                "key": key,
                "title": title,
                "state": state,
                "active": r.known && r.active,
                "known": r.known,
                "source": r.source,
                "owner": owner,
                "reason": r.reason,
                "facts": r.facts,
            })
        })
        .collect();
    let unknown_keys: Vec<&str> = KEYS
        .iter()
        .zip(readings.iter())
        .filter(|(_, r)| !r.known)
        .map(|(&(key, _, _), _)| key)
        .collect();
    let active_count = readings.iter().filter(|r| r.known && r.active).count();
    json!({
        "ok": true,
        "keys": KEYS.iter().map(|k| k.0).collect::<Vec<_>>(),
        "dimensions": dimensions,
        "activeCount": active_count,
        "unknown": unknown_keys,
    })
}

const SESSION_SOURCE: &str = "session_context (human_stop.held)";

fn named_target(query: &HashMap<String,String>) -> Option<(&str,&str,&str)> {
    Some((explicit_identifier(query.get("hostId"))?, explicit_identifier(query.get("harness"))?,
        explicit_identifier(query.get("sessionId"))?))
}

fn session_stop(named: bool, held: Option<bool>) -> Reading {
    match held {
        Some(held) => Reading { known:true, active:held, source:SESSION_SOURCE,
            reason: if held {"Явная остановка сессии действует"} else {"Явная остановка сессии не действует"}.into(),
            facts:json!({"held":held}) },
        None => unknown(SESSION_SOURCE, if named {"Состояние остановки сессии не подтверждено"}
            else {"Для остановки конкретной сессии нужны hostId, harness и sessionId"}, json!({})),
    }
}

/// `failure` is the hooks store's reason when the document is damaged or unreadable.
pub(super) fn prohibitions(state: &Value, failure: Option<&str>) -> Reading {
    let source = "hooks-prohibitions.json (prohibitionsEnabled)";
    match failure {
        Some(reason) => unknown(source, reason, json!({})),
        None => {
            let on = state["prohibitionsEnabled"] == true;
            let reason = if on {
                "Запреты хуков действуют"
            } else {
                "Запреты хуков выключены"
            };
            Reading {
                known: true,
                active: on,
                source,
                reason: reason.to_owned(),
                facts: json!({
                    "prohibitionsEnabled": on,
                    "changedAt": state["changedAt"],
                    "changedBy": state["changedBy"],
                }),
            }
        }
    }
}

pub(super) fn hooks(state: &Value, failure: Option<&str>) -> Reading {
    let source = "hooks-prohibitions.json (hooksEnabled, disabledHooks, inactiveHooks)";
    match failure {
        Some(reason) => unknown(source, reason, json!({})),
        None => {
            let on = state["hooksEnabled"] == true;
            let reason = if on {
                "Рантайм хуков включён"
            } else {
                "Рантайм хуков выключен"
            };
            Reading {
                known: true,
                active: on,
                source,
                reason: reason.to_owned(),
                facts: json!({
                    "hooksEnabled": on,
                    "disabledHooks": state["disabledHooks"],
                    "inactiveHooks": state["inactiveHooks"],
                }),
            }
        }
    }
}

pub(super) fn quota_policy(loaded: Option<&quota_guard::Loaded>) -> Reading {
    let source = "codex-quota-guard.json (policy)";
    match loaded {
        None => unknown(
            source,
            "Файл квотной политики повреждён или недоступен",
            json!({}),
        ),
        Some(loaded) => {
            let enabled = loaded.policy.enabled;
            let reason = if enabled {
                "Квотный гард включён"
            } else {
                "Квотный гард выключен"
            };
            let mut facts = quota_guard::policy_json(&loaded.policy);
            facts["revision"] = json!(loaded.revision);
            Reading {
                known: true,
                active: enabled,
                source,
                reason: reason.to_owned(),
                facts,
            }
        }
    }
}

/// `probe` is `(exit status, stdout)` of `systemctl is-active`, or `None` when
/// the probe could not run. Only a plain state word counts as an answer.
pub(super) fn network_pause(probe: Option<(Option<i32>, &str)>) -> Reading {
    let source = "systemctl is-active noticeplace-ai-pause.service";
    let state = match probe {
        Some((Some(code), out)) if code != TIMED_OUT => Some(out.trim()).filter(|s| {
            !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        }),
        _ => None,
    };
    match state {
        Some(state) => {
            let active = state == "active";
            let reason = if active {
                "Аварийная пауза Notice Place действует".to_owned()
            } else {
                format!("Аварийная пауза Notice Place не действует ({state})")
            };
            Reading {
                known: true,
                active,
                source,
                reason,
                facts: json!({"unit": PAUSE_UNIT, "unitState": state}),
            }
        }
        None => unknown(
            source,
            "Состояние юнита не прочитано",
            json!({"unit": PAUSE_UNIT}),
        ),
    }
}

fn probe_unit() -> Option<(Option<i32>, String)> {
    use std::process::{Command, Stdio};
    let out = Command::new("/usr/bin/timeout")
        .args(["-k", "1", "3", "systemctl", "is-active", PAUSE_UNIT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

pub(super) async fn read(
    State(home): State<PathBuf>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    reader: Option<Extension<crate::panel::SessionStopRead>>,
) -> Json<Value> {
    let target = named_target(&query);
    let held = match (target, reader) {
        (Some((host,harness,id)), Some(Extension(reader))) => reader.held(&headers,host,harness,id).await,
        _ => None,
    };
    let dir = quota_guard::policy_dir(&home);
    let (hooks_state, failure) = crate::operator::hooks::store::state(&dir);
    let probe = tokio::task::spawn_blocking(probe_unit).await.ok().flatten();
    let probe_ref = probe.as_ref().map(|(code, out)| (*code, out.as_str()));
    Json(separate([
        session_stop(target.is_some(), held),
        prohibitions(&hooks_state, failure),
        hooks(&hooks_state, failure),
        quota_policy(quota_guard::load(&dir).as_ref()),
        network_pause(probe_ref),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_stop_needs_three_explicit_identifiers() {
        let mut query=HashMap::from([("harness".into(),"codex".into()),("sessionId".into(),"s".into())]);
        assert_eq!(named_target(&query),None);
        query.insert("hostId".into()," h ".into());
        assert_eq!(named_target(&query),None);
        query.insert("hostId".into(),"h".into());
        assert_eq!(named_target(&query),Some(("h","codex","s")));
        assert!(!session_stop(true,None).known);
        assert!(session_stop(true,Some(false)).known && !session_stop(true,Some(false)).active);
        assert!(session_stop(true,Some(true)).active);
    }

    #[test]
    fn prohibitions_and_hooks_read_their_own_fields() {
        let doc = json!({"prohibitionsEnabled": true, "hooksEnabled": false, "disabledHooks": [], "inactiveHooks": ["Stop"], "changedAt": "t", "changedBy": "owner"});
        let p = prohibitions(&doc, None);
        assert!(p.known && p.active);
        let h = hooks(&doc, None);
        assert!(h.known && !h.active);
        assert_eq!(h.facts["inactiveHooks"], json!(["Stop"]));
        let broken = prohibitions(
            &Value::Null,
            Some("Файл состояния запретов хуков повреждён"),
        );
        assert!(!broken.known && !broken.active);
        assert_eq!(broken.reason, "Файл состояния запретов хуков повреждён");
        assert!(!hooks(&Value::Null, Some("x")).known);
    }

    #[test]
    fn quota_policy_is_unknown_when_missing_and_mirrors_enabled_otherwise() {
        assert!(!quota_policy(None).known);
        let on = quota_guard::Loaded {
            policy: quota_guard::default_policy(),
            revision: "r".into(),
        };
        let reading = quota_policy(Some(&on));
        assert!(reading.known && reading.active);
        assert_eq!(reading.facts["revision"], "r");
        assert_eq!(reading.facts["minRemainingPercent"], 20.0);
    }

    #[test]
    fn network_pause_table() {
        let cases: Vec<(Option<(Option<i32>, &str)>, bool, bool)> = vec![
            (Some((Some(0), "active\n")), true, true),
            (Some((Some(3), "inactive\n")), true, false),
            (Some((Some(3), "failed")), true, false),
            (Some((Some(TIMED_OUT), "")), false, false),
            (Some((None, "active")), false, false),
            (Some((Some(127), "")), false, false),
            (Some((Some(0), "Active; rm")), false, false),
            (None, false, false),
        ];
        for (probe, known, active) in cases {
            let r = network_pause(probe);
            assert_eq!((r.known, r.active), (known, active), "{probe:?}");
        }
        assert_eq!(
            network_pause(Some((Some(3), "inactive"))).reason,
            "Аварийная пауза Notice Place не действует (inactive)"
        );
    }

    #[test]
    fn separate_keeps_five_dimensions_and_lists_unknown_keys() {
        let readings = [
            session_stop(false, None),
            prohibitions(&json!({"prohibitionsEnabled": false}), None),
            hooks(&json!({"hooksEnabled": true}), None),
            quota_policy(None),
            network_pause(Some((Some(0), "active"))),
        ];
        let view = separate(readings);
        assert_eq!(view["ok"], true);
        assert_eq!(view["dimensions"].as_array().unwrap().len(), 5);
        assert_eq!(view["dimensions"][0]["state"], "unknown");
        assert_eq!(view["dimensions"][1]["state"], "inactive");
        assert_eq!(view["dimensions"][2]["state"], "active");
        assert_eq!(view["dimensions"][4]["key"], "network_pause");
        assert_eq!(view["dimensions"][4]["state"], "active");
        assert_eq!(view["activeCount"], 2);
        assert_eq!(view["unknown"], json!(["session_stop", "quota_policy"]));
    }
}

#[cfg(test)]
mod http_tests;
