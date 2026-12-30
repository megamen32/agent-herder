//! Owner-cabinet extension inventory and batch switching.

mod hook_installations;

use crate::fleet_api::{Fleet, Peer};
use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use herder::domain::extensions::{valid_project, ExtensionKind};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum SwitchState {
    On,
    Off,
    Project,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SwitchBody {
    kind: ExtensionKind,
    names: Vec<String>,
    state: Option<SwitchState>,
    enabled: Option<bool>,
    project: Option<String>,
}

impl SwitchBody {
    fn state(&self) -> Option<SwitchState> {
        match (self.state, self.enabled) {
            (Some(state), None) => Some(state),
            (None, Some(true)) => Some(SwitchState::On),
            (None, Some(false)) => Some(SwitchState::Off),
            _ => None,
        }
    }

    fn action(&self) -> Result<&'static str, &'static str> {
        match (
            self.state().ok_or("invalid_state")?,
            self.project.as_deref(),
        ) {
            (SwitchState::On, None) => Ok("enable"),
            (SwitchState::Off, None) => Ok("disable"),
            (SwitchState::Project, Some(folder))
                if self.kind == ExtensionKind::Skill && valid_project(folder) =>
            {
                Ok("project_only")
            }
            _ => Err("invalid_project"),
        }
    }
}

fn state(row: &Value) -> &str {
    if row["project"].is_string() {
        "project"
    } else if row["status"] == "disabled" {
        "off"
    } else {
        "on"
    }
}

pub(super) fn plugin_pack(source: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = source?.split('/').filter(|part| !part.is_empty()).collect();
    let skills = parts.iter().position(|part| *part == "skills")?;
    let plugins = parts.iter().position(|part| *part == "plugins")?;
    if plugins > skills {
        return None;
    }
    let before = parts.get(skills.checked_sub(1)?)?;
    if before.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        parts
            .get(skills.checked_sub(2)?)
            .map(|part| (*part).to_owned())
    } else {
        Some((*before).to_owned())
    }
}

pub(super) fn merge_items(rows: &[Value]) -> Value {
    let mut merged: BTreeMap<(String, String), Value> = BTreeMap::new();
    for row in rows {
        let Some(kind) = row["kind"].as_str() else {
            continue;
        };
        let Some(name) = row["name"].as_str() else {
            continue;
        };
        let key = (kind.to_owned(), name.to_owned());
        let source = row["source"].as_str();
        let pack = if kind == "skill" {
            plugin_pack(source)
        } else {
            None
        };
        let place = json!({
            "instance_ref": row["instance_ref"],
            "scope": row["scope"],
            "status": row["status"],
            "source": source.filter(|source| !source.contains("://")),
            "state": state(row),
            "project": row["project"],
            "pending": row["error"] == "skill_scope_pending",
        });
        let item = merged.entry(key).or_insert_with(|| {
            json!({
                "kind": kind,
                "name": name,
                "description": row["description"],
                "pack": &pack,
                "places": [],
            })
        });
        if item["pack"].is_null()
            && let Some(pack) = pack
        {
            item["pack"] = json!(pack);
        }
        let places = item["places"].as_array_mut().expect("places is an array");
        if let Some(previous) = places
            .iter_mut()
            .find(|old| {
                old["instance_ref"] == place["instance_ref"]
                    && old["scope"] == place["scope"]
                    && old["project"] == place["project"]
            })
        {
            // A journal annotation carries the instance's policy, not a copy's status.
            if place["pending"] == true
                || (previous["pending"] != true
                    && (place["state"] == "project"
                        || (previous["state"] != "project"
                            && previous["status"] == "disabled"
                            && place["status"] != "disabled")))
            {
                *previous = place;
            }
        } else {
            places.push(place);
        }
    }
    Value::Array(
        merged
            .into_values()
            .map(|mut item| {
                let places = item["places"].as_array().expect("places is an array");
                let first = &places[0];
                let (state, project) = if places.iter().all(|place| {
                    place["state"] == first["state"] && place["project"] == first["project"]
                }) {
                    (first["state"].clone(), first["project"].clone())
                } else {
                    (json!("mixed"), Value::Null)
                };
                item["state"] = state;
                item["project"] = project;
                item
            })
            .collect(),
    )
}

pub(super) fn routes(fleet: Arc<Fleet>, sso: Option<Arc<crate::oauth::OAuthService>>) -> Router {
    let routes = Router::new()
        .route("/api/extensions", get(list))
        .route("/api/extensions/hooks", get(hook_installations::list))
        .route("/api/extensions/switch", post(switch))
        .with_state(fleet);
    match sso {
        Some(sso) => routes.route_layer(axum::middleware::from_fn_with_state(
            sso,
            crate::panel::human_question_owner,
        )),
        None => routes,
    }
}

async fn read_instance(peer: &Peer) -> (Value, Vec<Value>) {
    let mut summary = instance_summary(peer);
    summary["actions"] = json!({});
    match peer
        .read("extension_list", json!({"instance_ref":peer.instance}))
        .await
    {
        Ok(answer)
            if answer["instance_ref"] == peer.instance && answer["extensions"].is_array() =>
        {
            summary["actions"] = answer["support"].clone();
            let rows = answer["extensions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    let mut row = row.clone();
                    row["instance_ref"] = json!(peer.instance);
                    row
                })
                .collect();
            (summary, rows)
        }
        Ok(_) => {
            summary["error"] = json!("invalid_extensions");
            (summary, vec![])
        }
        Err(code) => {
            summary["error"] = json!(code);
            (summary, vec![])
        }
    }
}

fn instance_summary(peer: &Peer) -> Value {
    json!({"instance_ref":peer.instance,"harness":peer.harness,"node_ref":peer.host})
}

async fn list(State(fleet): State<Arc<Fleet>>) -> Json<Value> {
    let peers = fleet.everyone().await;
    let (summaries, rows): (Vec<_>, Vec<_>) =
        futures_util::future::join_all(peers.iter().map(|peer| read_instance(peer)))
            .await
            .into_iter()
            .unzip();
    let rows: Vec<_> = rows.into_iter().flatten().collect();
    Json(json!({"instances":summaries,"items":merge_items(&rows)}))
}

fn public_results(answer: &Value) -> Option<Vec<Value>> {
    let rows = answer["results"].as_array()?;
    Some(
        rows.iter()
            .map(|row| {
                let mut result = serde_json::Map::new();
                for key in [
                    "name", "changed", "code", "effect", "outcome", "status", "scope", "project",
                ] {
                    if let Some(value) = row
                        .get(key)
                        .filter(|value| value.is_string() || value.is_boolean())
                    {
                        result.insert(key.to_owned(), value.clone());
                    }
                }
                if result.get("outcome").and_then(Value::as_str) == Some("not_confirmed")
                    && let Some(
                        code @ ("permission_rule_unoverridable"
                        | "skill_state_not_effective"
                        | "config_confirmation_failed"),
                    ) = row["error"].as_str()
                {
                    result.insert("code".into(), json!(code));
                }
                if row["status"] == "pending" {
                    result.insert("effect".into(), json!("pending"));
                    if let Some(code) = row["error"].as_str() {
                        result.insert("code".into(), json!(code));
                    }
                }
                if row["error"] == "project_skill_edited_copy_kept" {
                    result.insert("code".into(), row["error"].clone());
                    if let Some(source) = row["source"].as_str().filter(|s| !s.contains("://")) {
                        result.insert("source".into(), json!(source));
                    }
                }
                Value::Object(result)
            })
            .collect(),
    )
}

async fn switch_instance(peer: &Peer, args: &Value) -> Value {
    let mut row = instance_summary(peer);
    let mut args = args.clone();
    args["instance_ref"] = json!(peer.instance);
    if args["names"].is_null()
        && let Some(name) = args["name"].as_str()
    {
        args["names"] = json!([name]);
    }
    match peer.call("extension_set", args).await {
        Ok(answer) if answer["instance_ref"] == peer.instance && answer["error"].is_string() => {
            row["error"] = answer["error"].clone();
        }
        Ok(answer) if answer["instance_ref"] == peer.instance => {
            if let Some(results) = public_results(&answer) {
                row["results"] = json!(results);
            } else {
                row["error"] = json!("invalid_switch_receipt");
            }
        }
        Ok(_) => row["error"] = json!("invalid_switch_receipt"),
        Err(code) => row["error"] = json!(code),
    }
    row
}

pub(crate) async fn switch_fleet(fleet: &Fleet, args: &Value) -> Value {
    let peers = fleet.everyone().await;
    let instances =
        futures_util::future::join_all(peers.iter().map(|peer| switch_instance(peer, args))).await;
    json!({"instances":instances})
}

async fn switch(
    State(fleet): State<Arc<Fleet>>,
    Json(body): Json<SwitchBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if body.names.is_empty()
        || body.names.len() > 256
        || body.names.iter().any(|name| name.is_empty())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"error":"invalid_names"})),
        ));
    }
    let action = body.action().map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"error":error})),
        )
    })?;
    let mut answer = switch_fleet(
        &fleet,
        &json!({
            "change":action, "kind":body.kind, "names":body.names, "project":body.project,
        }),
    )
    .await;
    answer["changed"] = json!(answer["instances"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|instance| instance["results"].as_array().into_iter().flatten())
        .any(|result| result["changed"] == true));
    answer["state"] = json!(body.state());
    answer["project"] = json!(body.project);
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_selects_the_native_switch_and_requires_an_absolute_project() {
        let parse = |value| serde_json::from_value::<SwitchBody>(value).unwrap();
        assert_eq!(
            parse(json!({"kind":"skill","names":["note"],"state":"project","project":"/work"}))
                .action(),
            Ok("project_only")
        );
        assert_eq!(
            parse(json!({"kind":"skill","names":["note"],"state":"project","project":"work"}))
                .action(),
            Err("invalid_project")
        );
        assert_eq!(
            parse(json!({"kind":"skill","names":["note"],"state":"on"})).action(),
            Ok("enable")
        );
        assert_eq!(
            parse(json!({"kind":"skill","names":["note"],"state":"off"})).action(),
            Ok("disable")
        );
        assert_eq!(
            parse(json!({"kind":"skill","names":["note"],"enabled":true})).action(),
            Ok("enable")
        );
        assert_eq!(
            parse(json!({"kind":"skill","names":["note"],"state":"off","enabled":true})).action(),
            Err("invalid_state")
        );
        let rows = json!([
            {"kind":"skill","name":"note","project":"/work","status":"project","instance_ref":"a"},
            {"kind":"skill","name":"note","status":"disabled","instance_ref":"a"}
        ]);
        assert_eq!(merge_items(rows.as_array().unwrap())[0]["project"], "/work");
        assert_eq!(
            merge_items(rows.as_array().unwrap())[0]["places"][0]["state"],
            "project"
        );
    }

    #[test]
    fn keeps_global_and_project_places_for_the_same_instance() {
        let rows = vec![
            json!({"kind":"skill","name":"one","scope":"global","status":"loaded","source":"/a","instance_ref":"i1"}),
            json!({"kind":"skill","name":"one","scope":"project","status":"loaded","project":"/work","source":"/work/.agents/skills/one/SKILL.md","instance_ref":"i1"}),
        ];
        let result = merge_items(&rows);
        assert_eq!(result[0]["places"].as_array().unwrap().len(), 2);
        assert_eq!(result[0]["state"], "mixed");
    }

    #[test]
    fn packs_plugin_skill_paths_without_leaking_the_path() {
        assert_eq!(
            plugin_pack(Some(
                "/home/.config/opencode/plugins/cache/x/gsd/1.42.3/skills/foo/SKILL.md"
            )),
            Some("gsd".into())
        );
        assert_eq!(plugin_pack(Some("/home/.agents/skills/foo/SKILL.md")), None);
        assert_eq!(plugin_pack(None), None);
    }

    #[test]
    fn switch_receipts_keep_a_code_without_private_configuration() {
        let rows = public_results(&json!({"results":[{
            "name":"one","outcome":"not_confirmed","changed":true,
            "error":"permission_rule_unoverridable","headers":{},"login":{"url":"https://h/private"}
        }]}))
        .unwrap();
        assert_eq!(
            rows,
            [
                json!({"name":"one","outcome":"not_confirmed","changed":true,"code":"permission_rule_unoverridable"})
            ]
        );
    }

    #[tokio::test]
    async fn switch_reads_each_owner_receipt_even_if_a_peer_is_down() {
        let peer = |host: &'static str, id: &'static str, answers: bool| {
            Arc::new(Peer {
                host: String::from(host),
                instance: String::from(id),
                harness: String::from("fixture"),
                call: Box::new(move |tool, args| {
                    Box::pin(async move {
                        assert_eq!(tool, "extension_set");
                        assert_eq!(args["instance_ref"], id);
                        if answers {
                            Ok(json!({"instance_ref":id,"results":[{"name":"one","changed":true}]}))
                        } else {
                            Err("fixture_unavailable")
                        }
                    })
                }),
            })
        };
        let fleet = Fleet {
            local_host: "a".into(),
            profile: "first".into(),
            principal: "owner".into(),
            sender: None,
            peers: vec![
                peer("a", "first", true),
                peer("b", "second", true),
                peer("c", "third", false),
            ],
            local_peers: None,
        };
        let answer = switch_fleet(
            &fleet,
            &json!({"kind":"skill","names":["one"],"change":"disable"}),
        )
        .await;
        assert_eq!(answer["instances"][0]["results"][0]["changed"], true);
        assert_eq!(answer["instances"][1]["results"][0]["name"], "one");
        assert_eq!(answer["instances"][2]["error"], "fixture_unavailable");
    }

    #[test]
    fn merges_same_name_into_places() {
        let rows = vec![
            json!({"kind":"skill","name":"one","scope":"global","status":"loaded","source":"/a","description":"d","instance_ref":"i1"}),
            json!({"kind":"skill","name":"one","scope":"global","status":"disabled","source":"/b","description":"d","instance_ref":"i2"}),
            json!({"kind":"skill","name":"one","scope":"project","status":"loaded","source":"/plugins/cache/x/gsd/1.42.3/skills/one/SKILL.md","instance_ref":"i1"}),
        ];
        let result = merge_items(&rows);
        assert_eq!(result.as_array().unwrap().len(), 1);
        assert_eq!(result[0]["places"].as_array().unwrap().len(), 2);
        assert_eq!(result[0]["pack"], "gsd");
    }
}
