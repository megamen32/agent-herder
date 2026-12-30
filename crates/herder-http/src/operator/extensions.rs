//! Owner-cabinet extension inventory and batch switching.

use super::connections::Owner;
use axum::{extract::State, http::StatusCode, Json};
use herder::domain::extensions::{valid_project, ExtensionKind};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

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
    state: SwitchState,
    project: Option<String>,
}

impl SwitchBody {
    fn action(&self) -> Result<&'static str, &'static str> {
        match (self.state, self.project.as_deref()) {
            (SwitchState::On, None) => Ok("enable"),
            (SwitchState::Off, None) => Ok("disable"),
            (SwitchState::Project, Some(folder)) if self.kind == ExtensionKind::Skill && valid_project(folder) => Ok("project_only"),
            _ => Err("invalid_project"),
        }
    }
}

fn state(row: &Value) -> &str {
    if row["project"].is_string() { "project" }
    else if row["status"] == "disabled" { "off" }
    else { "on" }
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
        let place = json!({
            "instance_ref": row["instance_ref"],
            "scope": row["scope"],
            "status": row["status"],
            "source": row["source"],
            "state": state(row),
            "project": row["project"],
            "pending": row["error"] == "skill_scope_pending",
        });
        let item = merged.entry(key).or_insert_with(|| {
            json!({
                "kind": kind,
                "name": name,
                "description": row["description"],
                "pack": plugin_pack(row["source"].as_str()),
                "state": state(row),
                "project": row["project"],
                "places": [],
            })
        });
        if item["state"] != place["state"] || item["project"] != place["project"] {
            item["state"] = json!("mixed");
            item["project"] = Value::Null;
        }
        item["places"]
            .as_array_mut()
            .expect("places is an array")
            .push(place);
    }
    Value::Array(merged.into_values().collect())
}

fn instance_summary(instance: &Value, support: &Value) -> Value {
    json!({
        "instance_ref": instance["instance_ref"],
        "harness": instance["harness"],
        "node_ref": instance["node_ref"],
        "actions": support,
    })
}

async fn read_instance(
    owner: &Owner,
    instance: &Value,
) -> Result<(Value, Vec<Value>), (Value, StatusCode)> {
    let instance_ref = instance["instance_ref"].as_str().ok_or_else(|| {
        (
            json!({"error":"missing_instance_ref"}),
            StatusCode::BAD_GATEWAY,
        )
    })?;
    let answer = owner
        .discover("extension_list", json!({"instance_ref":instance_ref}))
        .await
        .map_err(|error| (error.1 .0, error.0))?;
    let rows = answer["extensions"].as_array().cloned().ok_or_else(|| {
        (
            json!({"error":"invalid_extensions"}),
            StatusCode::BAD_GATEWAY,
        )
    })?;
    let support = answer["support"].clone();
    Ok((instance_summary(instance, &support), rows))
}

pub(super) async fn list(
    State(owner): State<Owner>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let instances = owner
        .instances()
        .await
        .map_err(|error| (error.0, error.1))?;
    let mut summaries = Vec::new();
    let mut rows = Vec::new();
    for instance in instances {
        match read_instance(&owner, &instance).await {
            Ok((summary, mut found)) => {
                rows.append(&mut found);
                summaries.push(summary);
            }
            Err((error, _)) => {
                summaries.push(json!({
                    "instance_ref": instance["instance_ref"],
                    "harness": instance["harness"],
                    "node_ref": instance["node_ref"],
                    "actions": {},
                    "error": error["error"],
                }));
            }
        }
    }
    Ok(Json(
        json!({"instances":summaries,"items":merge_items(&rows)}),
    ))
}

pub(super) async fn switch(
    State(owner): State<Owner>,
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
    let action = body.action().map_err(|error| (
        StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":error})),
    ))?;
    let instances = owner
        .instances()
        .await
        .map_err(|error| (error.0, error.1))?;
    let mut answers = Vec::new();
    for instance in instances {
        let instance_ref = instance["instance_ref"].as_str().unwrap_or_default();
        let (summary, rows) = match read_instance(&owner, &instance).await {
            Ok(value) => value,
            Err((error, _)) => {
                answers.push(json!({"instance_ref":instance_ref,"harness":instance["harness"],"node_ref":instance["node_ref"],"error":error["error"]}));
                continue;
            }
        };
        let actions = summary["actions"][body.kind.key()]["actions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let supported = actions.iter().any(|value| value.as_str() == Some(action));
        let present: Vec<String> = body
            .names
            .iter()
            .filter(|name| {
                rows.iter().any(|row| {
                    row["kind"].as_str() == Some(body.kind.key()) && row["name"] == name.as_str()
                })
            })
            .cloned()
            .collect();
        let mut results: Vec<Value> = body
            .names
            .iter()
            .filter(|name| !present.contains(name))
            .map(|name| json!({"name":name,"changed":false,"code":"not_present"}))
            .collect();
        if supported && !present.is_empty() {
            let response = owner
                .discover(
                    "extension_set",
                    json!({
                        "instance_ref": instance_ref,
                        "change": action,
                        "kind": body.kind,
                        "name": present[0],
                        "names": present,
                        "project": body.project,
                    }),
                )
                .await;
            match response {
                Ok(value) => {
                    results.extend(value["results"].as_array().cloned().unwrap_or_else(|| vec![value.clone()]))
                }
                Err(error) => {
                    results.extend(present.into_iter().map(
                        |name| json!({"name":name,"changed":false,"code":error.1 .0["error"]}),
                    ))
                }
            }
        } else if !supported {
            results.extend(
                present
                    .iter()
                    .map(|name| json!({"name":name,"changed":false,"code":"action_unsupported"})),
            );
        }
        answers.push(json!({"instance_ref":instance_ref,"harness":instance["harness"],"node_ref":instance["node_ref"],"results":results}));
    }
    let changed = answers.iter().flat_map(|answer| answer["results"].as_array().into_iter().flatten())
        .any(|result| result["changed"] == true);
    Ok(Json(json!({"state":body.state,"project":body.project,"changed":changed,"instances":answers})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_selects_the_native_switch_and_requires_an_absolute_project() {
        let parse = |value| serde_json::from_value::<SwitchBody>(value).unwrap();
        assert_eq!(parse(json!({"kind":"skill","names":["note"],"state":"project","project":"/work"})).action(), Ok("project_only"));
        assert_eq!(parse(json!({"kind":"skill","names":["note"],"state":"project","project":"work"})).action(), Err("invalid_project"));
        assert_eq!(parse(json!({"kind":"skill","names":["note"],"state":"on"})).action(), Ok("enable"));
        assert_eq!(parse(json!({"kind":"skill","names":["note"],"state":"off"})).action(), Ok("disable"));
        let rows = json!([{"kind":"skill","name":"note","project":"/work","status":"project","instance_ref":"a"}]);
        assert_eq!(merge_items(rows.as_array().unwrap())[0]["project"], "/work");
        assert_eq!(merge_items(rows.as_array().unwrap())[0]["places"][0]["state"], "project");
    }

    #[test]
    fn packs_plugin_skill_paths_without_leaking_the_path() {
        assert_eq!(
            plugin_pack(Some(
                "/home/.config/opencode/plugins/cache/x/gsd/1.42.3/skills/foo/SKILL.md"
            )),
            Some("gsd".into())
        );
        assert_eq!(
            plugin_pack(Some("/home/.agents/skills/foo/SKILL.md")),
            None
        );
        assert_eq!(plugin_pack(None), None);
    }

    #[test]
    fn merges_same_name_into_places() {
        let rows = vec![
            json!({"kind":"skill","name":"one","scope":"global","status":"loaded","source":"/a","description":"d","instance_ref":"i1"}),
            json!({"kind":"skill","name":"one","scope":"global","status":"disabled","source":"/b","description":"d","instance_ref":"i2"}),
        ];
        let result = merge_items(&rows);
        assert_eq!(result.as_array().unwrap().len(), 1);
        assert_eq!(result[0]["places"].as_array().unwrap().len(), 2);
    }
}
