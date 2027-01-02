use super::{
    decide::{Do, Proposal},
    Project, Request, Skill, DAY_MS,
};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
    #[serde(default)]
    deferred: BTreeMap<String, i64>,
    pending: Option<Pending>,
}

#[derive(Deserialize, Serialize)]
struct Pending {
    id: String,
    proposals: Vec<Proposal>,
    destination: Destination,
    // Old pending rows retain their original question (and use their epoch ID as the start time).
    deadline: Option<i64>,
    // Persist the disposition before closing the goal, which removes `answered`.
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
enum Step {
    Prepare {
        now: i64,
        slot: Option<i64>,
        stored: Stored,
        destination: Destination,
        proposals: Vec<Proposal>,
    },
    Resume {
        #[serde(default)]
        now: i64,
        stored: Stored,
        task: Value,
    },
    Expire {
        now: i64,
        stored: Stored,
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
            slot,
            stored,
            destination,
            proposals,
        } => prepare(now, slot, stored, destination, proposals),
        Step::Resume { now, stored, task } => stored
            .pending
            .as_ref()
            .map(|pending| resume(pending, &task, now))
            .ok_or_else(|| "missing pending review".into()),
        Step::Expire { now, stored } => expire(now, stored),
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
    slot: Option<i64>,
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
    stored.deferred.retain(|_, until| *until > now);
    proposals.retain(|p| {
        !stored.seen.contains_key(&p.id)
            && !stored.deferred.contains_key(&p.id)
            && !p.skills.iter().any(|name| stored.kept.contains_key(name))
    });
    if proposals.is_empty() {
        return Ok(json!({"proposals":[]}));
    }
    let slot = slot.unwrap_or(now).min(now);
    let deadline = slot.saturating_add(7 * DAY_MS);
    if now >= deadline {
        return Ok(json!({"proposals":[]}));
    }
    let moscow = DateTime::from_timestamp_millis(slot)
        .ok_or("invalid review time")?
        .with_timezone(&FixedOffset::east_opt(3 * 3600).expect("Moscow offset"));
    let pending = Pending {
        id: format!("skill-review-{}", moscow.format("%Y-%m-%d")),
        proposals,
        destination,
        deadline: Some(deadline),
        note: None,
    };
    let ask = question(&pending);
    stored.pending = Some(pending);
    Ok(json!({"stored":stored,"question":ask}))
}

fn question_text(pending: &Pending) -> String {
    if pending.deadline.is_none() {
        return format!(
            "Предложения по скиллам ({}): выключить или ограничить их проектом?",
            pending.proposals.len()
        );
    }
    let off = pending
        .proposals
        .iter()
        .filter(|p| p.action == Do::Off)
        .count();
    let project = pending.proposals.len() - off;
    format!("За 35 дней предложено выключить скиллы в {off} случаях и оставить их только в одном проекте в {project} случаях — применить всё?")
}

fn question(pending: &Pending) -> Value {
    let count = pending.proposals.len();
    let ending = match (count % 100, count % 10) {
        (11..=14, _) => "предложений",
        (_, 1) => "предложение",
        (_, 2..=4) => "предложения",
        _ => "предложений",
    };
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
        "title":format!("Лишние скиллы: {count} {ending}"),
        "text":format!("{text}\n\n{}", details.chars().take(1500).collect::<String>()),
        "check":"Владелец выбрал действие.",
        "question":{"text":text,"options":[APPLY,MYSELF,LATER]}
    })
}

#[derive(PartialEq, Eq)]
enum Decision {
    Apply,
    Keep,
    Later,
    Wait,
}

fn decision(pending: &Pending, task: &Value, now: i64) -> Decision {
    if task["id"] != pending.id
        || task["answered"]["text"] != question_text(pending)
        || matches!(task["state"].as_str(), Some("done" | "cancelled"))
    {
        return Decision::Wait;
    }
    let deadline = pending.deadline.or_else(|| {
        let start = pending
            .id
            .strip_prefix("skill-review-")?
            .parse::<i64>()
            .ok()?;
        Some(start.saturating_add(7 * DAY_MS))
    });
    if deadline.is_some_and(|deadline| {
        now >= deadline
            && task["at"]
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .is_none_or(|at| at.timestamp_millis() >= deadline)
    }) {
        return Decision::Wait;
    }
    match task["answered"]["answer"].as_str().map(str::trim) {
        Some(APPLY) => Decision::Apply,
        Some(MYSELF) => Decision::Keep,
        Some(LATER) => Decision::Later,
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

fn resume(pending: &Pending, task: &Value, now: i64) -> Value {
    if task["id"] == pending.id && matches!(task["state"].as_str(), Some("done" | "cancelled")) {
        return json!({"action":"clear"});
    }
    if let Some(note) = &pending.note {
        return json!({"action":"close","note":note});
    }
    if task.is_null() {
        return json!({"action":"ask","question":question(pending)});
    }
    match decision(pending, task, now) {
        Decision::Wait => json!({"action":"wait"}),
        Decision::Keep => json!({"action":"keep"}),
        Decision::Later => json!({"action":"later"}),
        Decision::Apply => json!({
            "action":"apply",
            "mutations":pending.proposals.iter().map(|p| mutation(pending,p)).collect::<Vec<_>>()
        }),
    }
}

fn confirmed<'a>(pending: &Pending, proposal: &'a Proposal, receipt: &Value) -> BTreeSet<&'a str> {
    let Some(rows) = receipt["results"].as_array() else {
        return BTreeSet::new();
    };
    if !receipt["error"].is_null()
        || !receipt["code"].is_null()
        || receipt["instance_ref"] != pending.destination.instance_ref
    {
        return BTreeSet::new();
    }
    proposal
        .skills
        .iter()
        .map(String::as_str)
        .filter(|name| {
            let mut matches = rows.iter().filter(|row| row["name"] == *name);
            let Some(row) = matches.next() else {
                return false;
            };
            matches.next().is_none()
                && row["kind"] == "skill"
                && row["instance_ref"] == pending.destination.instance_ref
                && row["project"] == json!(proposal.project)
                && row["code"].is_null()
                && row["error"].is_null()
                && row["changed"].is_boolean()
                && match proposal.action {
                    Do::Off => row["outcome"] == "disabled" && row["scope"] == "global",
                    Do::Project => {
                        row["outcome"] == "working"
                            && row["scope"] == "project"
                            && row["status"] == "project"
                    }
                }
        })
        .collect()
}

// The owner has seen this question independent of whether the switches succeeded.
fn mark_seen(seen: &mut BTreeMap<String, String>, proposals: &[Proposal], now: i64) {
    for p in proposals {
        seen.insert(p.id.clone(), now.to_string());
    }
}

fn expire(now: i64, mut stored: Stored) -> Result<Value, String> {
    let pending = stored.pending.as_mut().ok_or("missing pending review")?;
    if pending.note.is_none() {
        mark_seen(&mut stored.seen, &pending.proposals, now);
        pending.note = Some(
            "Ответа не было семь дней. Ничего не переключено; предложения остались на странице «Скиллы».".into()
        );
    }
    let note = pending.note.clone();
    Ok(json!({"stored":stored,"note":note}))
}

fn finish(now: i64, mut stored: Stored, task: &Value, receipts: &[Value]) -> Result<Value, String> {
    let pending = stored.pending.as_mut().ok_or("missing pending review")?;
    if pending.note.is_some() {
        return Err("review already settled".into());
    }
    let mut failed = Vec::new();
    let note = match decision(pending, task, now) {
        Decision::Wait => return Err("review has no recognized owner answer".into()),
        Decision::Later => {
            for p in &pending.proposals {
                stored
                    .deferred
                    .insert(p.id.clone(), now.saturating_add(30 * DAY_MS));
            }
            "Предложения отложены на 30 дней. Ничего не переключено.".into()
        }
        Decision::Keep => {
            mark_seen(&mut stored.seen, &pending.proposals, now);
            "Ничего не переключено. Предложения остались на странице «Скиллы».".into()
        }
        Decision::Apply => {
            mark_seen(&mut stored.seen, &pending.proposals, now);
            let mut off = Vec::new();
            let mut project = Vec::new();
            let mut failed_names = Vec::new();
            for (index, p) in pending.proposals.iter().enumerate() {
                let receipt = receipts.get(index).unwrap_or(&Value::Null);
                let confirmed = confirmed(pending, p, receipt);
                let missed: Vec<_> = p
                    .skills
                    .iter()
                    .map(String::as_str)
                    .filter(|name| !confirmed.contains(name))
                    .collect();
                match p.action {
                    Do::Off => off.extend(confirmed),
                    Do::Project => project.extend(confirmed),
                }
                if !missed.is_empty() {
                    failed.push(json!({"id":p.id,"skills":missed}));
                    failed_names.extend(missed);
                }
            }
            [
                ("Выключены", off),
                ("Оставлены только в своих проектах", project),
                ("Не получилось переключить", failed_names),
            ]
            .into_iter()
            .filter(|(_, names)| !names.is_empty())
            .map(|(label, names)| format!("{label}: {}.", names.join(", ")))
            .collect::<Vec<_>>()
            .join(" ")
        }
    };
    pending.note = Some(note.clone());
    Ok(json!({"stored":stored,"note":note,"failed":failed}))
}

#[cfg(test)]
#[path = "workflow_tests.rs"]
mod tests;
