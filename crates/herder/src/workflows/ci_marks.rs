//! Native implementation of the saved, model-free CI marks recipe.
mod conditions;
mod github;
mod model;
mod planner;
#[cfg(test)]
mod tests;

use super::{util::unix_ms, PendingCall, WorkflowApplication};
use github::Repo;
use model::{Size, State};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const NAME: &str = "ci-marks";

pub(super) const SOURCE: &str = r#"
export const on = { cron: "15 4 * * *", webhook: { source: "github", event: "push", match: { ref: "refs/heads/main" } } };
export default async function main(event = {}) { return herder("ci_marks_reconcile", event ?? {}, { onCut: "repeat" }); }
"#;

pub(super) fn install(app: &WorkflowApplication) -> Option<String> {
    // The central owner already runs daily-check. Dev and other owners can
    // save the recipe manually without scheduling a second production writer.
    if app.owner_instance() != Some("opencode-noticeplace-local") {
        return None;
    }
    let file = app.workflows.read().ok()?;
    if file.workflows.iter().any(|entry| entry.name == NAME)
        || file.deleted_workflow_revisions.contains_key(NAME)
    {
        return None;
    }
    Some(
        match app
            .workflows
            .save_source_with_triggers(NAME, SOURCE, Some(0), None, Some(0))
        {
            Ok(_) => "saved ci-marks on its owner".into(),
            Err(e) => format!("attention: ci-marks not saved: {e}"),
        },
    )
}

#[derive(Deserialize)]
struct Settings {
    repos: Vec<Repo>,
    #[serde(default)]
    lead: BTreeMap<Size, u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            repos: ["agent-herder", "bezhands", "bezbrowser"]
                .map(|name| Repo {
                    repository: format!("megamen32/{name}"),
                    topic: name.into(),
                    report_workflow: "ci-marks-report.yml".into(),
                    future_workflow: (name == "agent-herder").then(|| "fleet-session.yml".into()),
                })
                .into(),
            lead: BTreeMap::new(),
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    data: State,
    lease_until: Option<u64>,
    overdue: Vec<String>,
    #[serde(default)]
    pending: BTreeMap<String, model::Managed>,
    verified_at: Option<u64>,
}

fn event_matches(event: &Value, repo: &Repo) -> bool {
    if event["source"] != "github" {
        return true;
    }
    event["event"] == "push"
        && event["payload"]["ref"] == "refs/heads/main"
        && event["payload"]["repository"]["full_name"] == repo.repository
}

fn receipt_matches(answer: &Value, id: &str, fields: &serde_json::Map<String, Value>) -> bool {
    if answer["task"]["id"] != id || !answer["heldBy"].is_null() || !answer["code"].is_null() {
        return false;
    }
    fields.iter().all(|(field, wanted)| {
        let got = &answer["task"][field];
        match field.as_str() {
            "text" | "check" => true, // These are trimmed from the ordinary write receipt.
            "urgent" | "untilExternal" if wanted == &json!(false) && got.is_null() => true,
            "after" if wanted == &json!([]) && got.is_null() => true,
            "until" | "parent" if wanted == "" && got.is_null() => true,
            "question" => got["by"] == NAME && got["text"] == wanted["text"],
            "measure" => got["what"] == wanted["what"] && got["now"] == wanted["now"],
            _ => got == wanted,
        }
    })
}

pub(super) async fn run(
    app: &WorkflowApplication,
    run_id: &str,
    call: &PendingCall,
) -> Result<Value, String> {
    let (workflow, revision) = app.workflow_identity_for_run(run_id)?;
    if workflow != NAME
        || revision == 0
        || !app
            .workflows
            .get(NAME)
            .ok()
            .flatten()
            .is_some_and(|saved| saved.revision == revision && saved.source == SOURCE)
    {
        return Err("CI marks reconciliation requires the shipped saved workflow".into());
    }
    let event = &call.args["args"];
    let rows = app
        .workflows
        .list_state_for_revision(NAME, Some(revision))
        .map_err(|e| e.to_string())?;
    let settings = rows
        .iter()
        .find(|r| r.key == "settings")
        .and_then(|r| r.value.clone())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| "Некорректная настройка CI-меток")?
        .unwrap_or_else(Settings::default);
    let mut result = BTreeMap::new();
    let mut topics = BTreeSet::new();
    for repo in settings.repos.iter().filter(|r| event_matches(event, r)) {
        if app.is_cancelling(run_id) {
            break;
        }
        if !repo.valid() || !topics.insert(&repo.topic) {
            result.insert(
                &repo.repository,
                json!({"warning":"Некорректная или повторная настройка репозитория"}),
            );
            continue;
        }
        let key = format!("repo/{}", repo.repository);
        let row = rows.iter().find(|r| r.key == key);
        let mut stored: Stored = match row
            .and_then(|r| r.value.clone())
            .map(serde_json::from_value)
            .transpose()
        {
            Ok(value) => value.unwrap_or_default(),
            Err(_) => {
                result.insert(
                    &repo.repository,
                    json!({"warning":"Не прочитано состояние CI-меток"}),
                );
                continue;
            }
        };
        let time = unix_ms();
        if stored.lease_until.is_some_and(|until| until > time) {
            result.insert(
                &repo.repository,
                json!({"warning":"Уже проверяется; следующий запуск повторит"}),
            );
            continue;
        }
        let mut rev = row.map_or(0, |r| r.revision);
        let save = |state: &Stored, rev| {
            let value = serde_json::to_value(state).map_err(|e| e.to_string())?;
            app.workflows
                .set_state_for_revision(
                    NAME,
                    &key,
                    value,
                    false,
                    None,
                    Some(rev),
                    Some(run_id),
                    &format!("{}:{}:{}", call.key, run_id, rev),
                    Some(revision),
                    false,
                )
                .map(|row| row.revision)
                .map_err(|e| e.to_string())
        };
        stored.lease_until = Some(time + 15 * 60_000);
        match save(&stored, rev) {
            Ok(value) => rev = value,
            Err(error) => {
                result.insert(&repo.repository, json!({"warning":error}));
                continue;
            }
        }
        stored.data.lead = settings.lead.clone();
        let scanned = async {
            let snapshots = github::snapshots(repo, stored.data.latest.as_ref(), event["source"] == "github").await?;
            if snapshots.is_empty() { return Ok::<_, String>(json!({"warning":"Нет подтверждённого отчёта main"})) }
            let mut writes = 0;
            let mut warnings = Vec::new();
            for report in snapshots {
                if app.is_cancelling(run_id) || stored.lease_until.is_some_and(|until| until <= unix_ms()) {
                    return Err("Сверка остановлена до следующего запуска".into());
                }
                let list = nested(app, run_id, "goal_list", json!({"topic":repo.topic,"all":true})).await?;
                let items: Vec<model::Item> = serde_json::from_value(list["tasks"].clone())
                    .map_err(|_| "Не прочитан полный список дел")?;
                let now = unix_ms();
                for item in &items {
                    if let Some(pending) = stored.pending.get(&item.id) {
                        let managed = stored.data.managed.entry(item.id.clone()).or_default();
                        if item.note.as_ref().is_some_and(|note| note.contains(&pending.block)) {
                            managed.block = pending.block.clone();
                        }
                        if !pending.after.is_empty() && pending.after.iter().all(|dep| item.after.contains(dep)) {
                            managed.after = pending.after.clone();
                        }
                        managed.urgent |= pending.urgent && item.urgent;
                    }
                }
                let mut planned = planner::plan(&report, &items, &stored.data, now);
                if !planned.verified {
                    warnings.extend(planned.warnings);
                    continue;
                }
                // Write observation/proof before any goal mutation. Journal the proposed
                // ownership separately; after a cut only actual goal readback can adopt it.
                stored.pending = planned.actions.iter().filter_map(|a|
                    planned.next.managed.get(&a.id).map(|m| (a.id.clone(), m.clone()))).collect();
                let mut observed = planned.next.clone();
                observed.managed.clone_from(&stored.data.managed);
                for t in observed.tracks.values_mut() {
                    t.asked = stored.data.tracks.get(&t.mark.id).is_some_and(|old| old.asked);
                }
                stored.data = observed;
                rev = save(&stored, rev)?;
                for action in planned.actions {
                    if app.is_cancelling(run_id) || stored.lease_until.is_some_and(|until| until <= unix_ms()) {
                        return Err("Сверка остановлена до следующего запуска".into());
                    }
                    let mut args = action.fields.clone();
                    args.extend([("id".into(), json!(action.id)), ("topic".into(), json!(repo.topic)),
                        ("me".into(), json!(NAME)), ("conditionOnly".into(), json!(true))]);
                    match nested(app, run_id, "goal_set", Value::Object(args)).await {
                        Ok(receipt) if receipt_matches(&receipt, &action.id, &action.fields) => writes += 1,
                        _ => {
                            // Read the current card again next run. Keep verified removal proof
                            // and unrelated work even if a held item refused this particular patch.
                            planned.warnings.push(format!("Запись дела {} не подтверждена", action.id));
                            match stored.data.managed.get(&action.id) {
                                Some(managed) => { planned.next.managed.insert(action.id.clone(), managed.clone()); }
                                None => { planned.next.managed.remove(&action.id); }
                            }
                            for t in planned.next.tracks.values_mut().filter(|t| conditions::target(&report.repo, &t.mark) == action.id) {
                                t.asked = stored.data.tracks.get(&t.mark.id).is_some_and(|old| old.asked);
                            }
                        }
                    }
                }
                stored.data = planned.next;
                stored.pending.clear();
                stored.overdue = planned.overdue;
                stored.verified_at = Some(now);
                stored.lease_until = Some(now + 15 * 60_000);
                rev = save(&stored, rev)?;
                warnings.extend(planned.warnings);
            }
            Ok(json!({"writes":writes,"commit":stored.data.latest.as_ref().map(|r| &r.commit),"warnings":warnings}))
        }.await;
        stored.lease_until = None;
        let outcome = scanned.unwrap_or_else(|warning| json!({"warning":warning}));
        result.insert(
            &repo.repository,
            match save(&stored, rev) {
                Ok(_) => outcome,
                Err(error) => json!({"warning":error,"result":outcome}),
            },
        );
    }
    Ok(json!(result))
}

async fn nested(
    app: &WorkflowApplication,
    run_id: &str,
    tool: &str,
    args: Value,
) -> Result<Value, String> {
    let call = PendingCall {
        key: String::new(),
        kind: "herder".into(),
        args: json!({"tool":tool,"args":args}),
        issued_rev: 0,
    };
    // These are the same coordination reads/writes as a normal saved workflow.
    Box::pin(app.execute_immediate(run_id, &call)).await
}

fn overdue_line(rows: &[super::WorkflowStateView], now: u64) -> Option<String> {
    let names = rows
        .iter()
        .filter_map(|row| {
            let repo = row.key.strip_prefix("repo/")?;
            let data = row.value.as_ref()?;
            let verified = data["verifiedAt"].as_u64()?;
            (now.saturating_sub(verified) <= 2 * model::DAY)
                .then_some((repo, data["overdue"].as_array()?))
        })
        .flat_map(|(repo, ids)| {
            ids.iter().filter_map(move |id| {
                let id = id.as_str().filter(|s| conditions::slug(s))?;
                Some(format!("{repo}:{id}"))
            })
        })
        .collect::<BTreeSet<_>>();
    if names.is_empty() {
        return None;
    }
    let shown = names
        .iter()
        .take(20)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let remaining = names.len().saturating_sub(20);
    Some(if remaining == 0 {
        format!("CI-метки: сроки прошли: {shown}")
    } else {
        format!("CI-метки: сроки прошли: {shown}; ещё {remaining}")
    })
}

pub(super) fn daily_line(app: &WorkflowApplication) -> Result<Value, String> {
    let rows = app.workflows.list_state(NAME).map_err(|e| e.to_string())?;
    Ok(json!(overdue_line(&rows, unix_ms())))
}
