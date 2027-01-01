use super::{
    DAY_MS, Project, Request, Skill,
    decide::{Do, Proposal},
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const APPLY: &str = "Сделать всё предложенное";
const MYSELF: &str = "Посмотрю сам на странице «Скиллы»";
const LATER: &str = "Не сейчас";

#[derive(Deserialize)]
#[serde(untagged)]
enum ScanInput {
    Direct(Request),
    Inventory {
        now: i64,
        instance_ref: String,
        kept: BTreeMap<String, i64>,
        listing: Value,
        projects: Value,
    },
}

pub(super) fn scan_input(input: &str) -> Result<Request, String> {
    let request = serde_json::from_str(input).map_err(|error| error.to_string())?;
    let (now, instance_ref, kept, listing, projects) = match request {
        ScanInput::Direct(request) => return Ok(request),
        ScanInput::Inventory {
            now,
            instance_ref,
            kept,
            listing,
            projects,
        } => (now, instance_ref, kept, listing, projects),
    };
    if listing["instance_ref"] != instance_ref || listing["support"]["skill"]["supported"] != true {
        return Err("no supported skill inventory for the configured instance".into());
    }
    let skills = listing["extensions"]
        .as_array()
        .ok_or("missing extension inventory")?
        .iter()
        .map(|row| {
            let mut skill: Skill =
                serde_json::from_value(row.clone()).map_err(|error| error.to_string())?;
            if skill.harness.is_empty() {
                skill.harness = listing["harness"].as_str().unwrap_or_default().into();
            }
            skill.enabled = skill
                .enabled
                .or_else(|| row["status"].as_str().map(|status| status != "disabled"));
            Ok::<_, String>(skill)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let projects = projects["projects"]
        .as_array()
        .ok_or("missing project inventory")?
        .iter()
        .filter_map(|row| {
            let folder = row["folder"]
                .as_str()
                .or_else(|| row["project_ref"].as_str())?;
            let name = row["name"]
                .as_str()
                .or_else(|| row["native"]["name"].as_str())
                .or_else(|| Path::new(folder).file_name()?.to_str())
                .unwrap_or(folder);
            Some(Project {
                name: name.into(),
                folder: folder.into(),
            })
        })
        .collect();
    Ok(Request {
        now,
        skills,
        projects,
        kept,
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Destination {
    target: String,
    instance_ref: String,
}

#[derive(Default, Deserialize, Serialize)]
struct Stored {
    #[serde(default)]
    seen: BTreeMap<String, String>,
    #[serde(default)]
    kept: BTreeMap<String, i64>,
    pending: Option<Pending>,
}

#[derive(Deserialize, Serialize)]
struct Pending {
    id: String,
    proposals: Vec<Proposal>,
    destination: Destination,
    // Persist the disposition before closing the goal, which removes `answered`.
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
enum Step {
    Prepare {
        now: i64,
        stored: Stored,
        destination: Destination,
        proposals: Vec<Proposal>,
    },
    Resume {
        stored: Stored,
        task: Value,
    },
    Finish {
        now: i64,
        stored: Stored,
        task: Value,
        receipts: Vec<Value>,
    },
}

pub fn workflow_step(input: Value) -> Result<Value, String> {
    match serde_json::from_value(input).map_err(|error| error.to_string())? {
        Step::Prepare {
            now,
            stored,
            destination,
            proposals,
        } => prepare(now, stored, destination, proposals),
        Step::Resume { stored, task } => stored
            .pending
            .as_ref()
            .map(|pending| resume(pending, &task))
            .ok_or_else(|| "missing pending review".into()),
        Step::Finish {
            now,
            stored,
            task,
            receipts,
        } => finish(now, stored, &task, &receipts),
    }
}

fn prepare(
    now: i64,
    mut stored: Stored,
    destination: Destination,
    mut proposals: Vec<Proposal>,
) -> Result<Value, String> {
    if stored.pending.is_some() {
        return Err("resolve the pending review before preparing another".into());
    }
    if destination.target.trim().is_empty() || destination.instance_ref.trim().is_empty() {
        return Err("skill review needs an MCP target and a local instance_ref".into());
    }
    stored.kept.retain(|_, until| *until > now);
    proposals.retain(|p| {
        !stored.seen.contains_key(&p.id)
            && !p.skills.iter().any(|name| stored.kept.contains_key(name))
    });
    if proposals.is_empty() {
        return Ok(json!({"proposals":[]}));
    }
    let pending = Pending {
        id: format!("skill-review-{now}"),
        proposals,
        destination,
        note: None,
    };
    let ask = question(&pending);
    stored.pending = Some(pending);
    Ok(json!({"stored":stored,"question":ask}))
}

fn question_text(pending: &Pending) -> String {
    format!(
        "Предложения по скиллам ({}): выключить или ограничить их проектом?",
        pending.proposals.len()
    )
}

fn question(pending: &Pending) -> Value {
    let count = pending.proposals.len();
    let text = question_text(pending);
    let details = pending
        .proposals
        .iter()
        .map(|p| {
            let action = p.project.as_ref().map_or_else(
                || "выключить".into(),
                |path| format!("оставить только в {path}"),
            );
            format!("{}: {action}", p.skills.join(", "))
        })
        .collect::<Vec<_>>()
        .join("\n");
    json!({
        "id":pending.id,"state":"open","gain":"owner",
        "title":format!("Лишние скиллы: {count}"),
        "text":format!("{text}\n\n{}", details.chars().take(1500).collect::<String>()),
        "check":"Владелец выбрал действие.",
        "question":{"text":text,"options":[APPLY,MYSELF,LATER]}
    })
}

#[derive(PartialEq, Eq)]
enum Decision {
    Apply,
    Keep,
    Wait,
}

fn decision(pending: &Pending, task: &Value) -> Decision {
    if task["id"] != pending.id
        || task["answered"]["text"] != question_text(pending)
        || matches!(task["state"].as_str(), Some("done" | "cancelled"))
    {
        return Decision::Wait;
    }
    match task["answered"]["answer"].as_str().map(str::trim) {
        Some(APPLY) => Decision::Apply,
        Some(MYSELF | LATER) => Decision::Keep,
        _ => Decision::Wait,
    }
}

fn mutation(pending: &Pending, proposal: &Proposal) -> Value {
    let change = match proposal.action {
        Do::Off => "disable",
        Do::Project => "project_only",
    };
    json!({
        "target":pending.destination.target, "tool":"extension_set",
        "args":{"instance_ref":pending.destination.instance_ref, "kind":"skill",
                "change":change,"names":proposal.skills,"project":proposal.project}
    })
}

fn resume(pending: &Pending, task: &Value) -> Value {
    if task["id"] == pending.id && matches!(task["state"].as_str(), Some("done" | "cancelled")) {
        return json!({"action":"clear"});
    }
    if let Some(note) = &pending.note {
        return json!({"action":"close","note":note});
    }
    if task.is_null() {
        return json!({"action":"ask","question":question(pending)});
    }
    match decision(pending, task) {
        Decision::Wait => json!({"action":"wait"}),
        Decision::Keep => json!({"action":"keep"}),
        Decision::Apply => json!({
            "action":"apply",
            "mutations":pending.proposals.iter().map(|p| mutation(pending,p)).collect::<Vec<_>>()
        }),
    }
}

fn confirmed(pending: &Pending, proposal: &Proposal, receipt: &Value) -> bool {
    let expected: BTreeSet<_> = proposal.skills.iter().map(String::as_str).collect();
    let Some(rows) = receipt["results"].as_array() else {
        return false;
    };
    if expected.is_empty()
        || rows.len() != expected.len()
        || !receipt["error"].is_null()
        || !receipt["code"].is_null()
        || receipt["instance_ref"] != pending.destination.instance_ref
    {
        return false;
    }
    let mut matched = BTreeSet::new();
    for row in rows {
        let Some(name) = row["name"].as_str() else {
            return false;
        };
        if !expected.contains(name)
            || !matched.insert(name)
            || row["kind"] != "skill"
            || row["instance_ref"] != pending.destination.instance_ref
            || row["project"] != json!(proposal.project)
            || !row["code"].is_null()
            || !row["error"].is_null()
            || !row["changed"].is_boolean()
        {
            return false;
        }
        let correct = match proposal.action {
            Do::Off => row["outcome"] == "disabled" && row["scope"] == "global",
            Do::Project => {
                row["outcome"] == "working"
                    && row["scope"] == "project"
                    && row["status"] == "project"
            }
        };
        if !correct {
            return false;
        }
    }
    true
}

fn finish(now: i64, mut stored: Stored, task: &Value, receipts: &[Value]) -> Result<Value, String> {
    let pending = stored.pending.as_mut().ok_or("missing pending review")?;
    if pending.note.is_some() {
        return Err("review already settled".into());
    }
    let mut failed = Vec::new();
    let note = match decision(pending, task) {
        Decision::Wait => return Err("review has no recognized owner answer".into()),
        Decision::Keep => {
            for skill in pending.proposals.iter().flat_map(|p| &p.skills) {
                stored
                    .kept
                    .insert(skill.clone(), now.saturating_add(30 * DAY_MS));
            }
            "Владелец отложил предложения на 30 дней.".into()
        }
        Decision::Apply => {
            let at = DateTime::from_timestamp_millis(now)
                .ok_or("invalid review time")?
                .to_rfc3339();
            for (index, p) in pending.proposals.iter().enumerate() {
                let receipt = receipts.get(index).unwrap_or(&Value::Null);
                if confirmed(pending, p, receipt) {
                    stored.seen.insert(p.id.clone(), at.clone());
                } else {
                    failed.push(json!({"id":p.id,"skills":p.skills,"receipt":receipt}));
                }
            }
            if failed.is_empty() {
                "Все предложения применены.".into()
            } else {
                let names = pending
                    .proposals
                    .iter()
                    .filter(|p| !stored.seen.contains_key(&p.id))
                    .flat_map(|p| &p.skills)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "Не подтверждены изменения: {}. Они остаются доступны для следующего обзора.",
                    names.chars().take(250).collect::<String>()
                )
            }
        }
    };
    pending.note = Some(note.clone());
    Ok(json!({"stored":stored,"note":note,"failed":failed}))
}

#[cfg(test)]
#[path = "workflow_tests.rs"]
mod tests;
