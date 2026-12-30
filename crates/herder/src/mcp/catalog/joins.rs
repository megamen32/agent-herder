//! Tools joined into a neighbour (fewer tools, each more universal).
//!
//! A joined tool keeps its old name as a retired row until its `remove_after`;
//! the neighbour takes one more argument, and [`joined`] turns that call into
//! the old row's call, so both answer through exactly the same code. Pure: no
//! I/O, only the name and the arguments decide.

use serde_json::{Value, json};

/// One joined tool: the advertised `target` with `switch` set to `value`
/// answers as the retired row `old`. `rename` moves an argument to the old
/// row's field name; `drop` lists arguments the old row has no use for.
pub struct Join {
    pub target: &'static str,
    pub switch: &'static str,
    pub value: Switch,
    pub old: &'static str,
    pub rename: &'static [(&'static str, &'static str)],
    pub drop: &'static [&'static str],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Switch {
    /// The switch equals this string.
    Is(&'static str),
    /// The switch is `true`.
    True,
    /// The switch is `false`.
    False,
    /// The switch is any string; `rename` moves it.
    Text,
    /// The switch (a required argument of the target) is absent or null.
    Missing,
}

const fn join(target: &'static str, switch: &'static str, value: Switch, old: &'static str) -> Join {
    Join { target, switch, value, old, rename: &[], drop: &[] }
}

pub const JOINS: &[Join] = &[
    join("discover_instances", "kind", Switch::Is("nodes"), "discover_nodes"),
    join("discover_instances", "kind", Switch::Is("projects"), "discover_projects"),
    join("session_archive", "archived", Switch::False, "session_unarchive"),
    join("session_messages", "last_assistant", Switch::True, "session_last_assistant"),
    join("workflow_list", "kind", Switch::Is("block"), "workflow_block_list"),
    join("workflow_get", "kind", Switch::Is("block"), "workflow_block_get"),
    join("workflow_get", "show", Switch::Is("revisions"), "workflow_revisions"),
    join("workflow_get", "show", Switch::Is("automations"), "workflow_automations"),
    join("workflow_save", "kind", Switch::Is("block"), "workflow_block_save"),
    Join { drop: &["value"], ..join("workflow_state_set", "delete", Switch::True, "workflow_state_delete") },
    Join { rename: &[("answer", "text")], ..join("workflow_resume", "answer", Switch::Text, "workflow_answer") },
    join("mailbox_share", "topic", Switch::Missing, "mailbox_invite"),
    join("workflow_runs", "jobs", Switch::True, "job_list"),
    Join { rename: &[("job_id", "jobId")], ..join("workflow_status", "job_id", Switch::Text, "job_get") },
    Join { rename: &[("job_id", "jobId")], ..join("workflow_cancel", "job_id", Switch::Text, "job_cancel") },
];

/// Arguments advertised only for a joined row: when the target itself answers
/// they may be null, and are then dropped.
const ONLY_JOINED: &[(&str, &str)] = &[
    ("discover_instances", "instance_ref"),
    ("workflow_resume", "question_id"),
    ("workflow_runs", "full"),
    ("workflow_save", "signature"),
];

fn picks(switch: Switch, value: Option<&Value>) -> bool {
    match (switch, value) {
        (Switch::Is(want), Some(Value::String(got))) => got == want,
        (Switch::True, Some(Value::Bool(true))) | (Switch::False, Some(Value::Bool(false))) => true,
        (Switch::Text, Some(Value::String(_))) => true,
        (Switch::Missing, None | Some(Value::Null)) => true,
        _ => false,
    }
}

/// A switch value that keeps the target's own answer.
fn is_default(switch: Switch, value: &Value) -> bool {
    match switch {
        Switch::Is(_) => value.is_null() || ["instances", "workflow", "definition"].iter().any(|own| value == own),
        Switch::True => value.is_null() || *value == Value::Bool(false),
        Switch::False => value.is_null() || *value == Value::Bool(true),
        Switch::Text => value.is_null(),
        Switch::Missing => false,
    }
}

/// The call this one stands for: `Some((old, arguments))` when a switch picks a
/// joined row, `Some((target, arguments))` without switches left at their
/// default, `None` when nothing changes.
pub fn joined(name: &str, input: &Value) -> Option<(&'static str, Value)> {
    let fields = input.as_object()?;
    let mut joins = JOINS.iter().filter(|join| join.target == name).peekable();
    let target = joins.peek()?.target;
    let joins: Vec<&Join> = joins.collect();
    if let Some(join) = joins.iter().find(|join| picks(join.value, fields.get(join.switch))) {
        let mut fields = fields.clone();
        fields.retain(|key, value| !value.is_null() && !join.drop.contains(&key.as_str()));
        if join.value != Switch::Text {
            fields.remove(join.switch);
        }
        for (from, to) in join.rename {
            if let Some(value) = fields.remove(*from) {
                fields.insert((*to).into(), value);
            }
        }
        return Some((join.old, Value::Object(fields)));
    }
    let unused = |key: &str, value: &Value| {
        joins.iter().any(|join| join.switch == key && join.value != Switch::Missing && is_default(join.value, value))
            || (value.is_null() && ONLY_JOINED.contains(&(name, key)))
    };
    if !fields.iter().any(|(key, value)| unused(key, value)) {
        return None;
    }
    let mut fields = fields.clone();
    fields.retain(|key, value| !unused(key, value));
    Some((target, Value::Object(fields)))
}

fn nullable(kind: &str, description: &str) -> Value {
    json!({"type": [kind, "null"], "description": description})
}

fn choice(values: &[&str], description: &str) -> Value {
    let mut values: Vec<Value> = values.iter().map(|value| json!(value)).collect();
    values.push(Value::Null);
    json!({"type": ["string", "null"], "enum": values, "description": description})
}

/// The arguments a neighbour advertises for the tools joined into it, and
/// which of its own arguments become optional.
fn additions(name: &str) -> (Vec<(&'static str, Value)>, &'static [&'static str]) {
    match name {
        "discover_instances" => (vec![
            ("kind", choice(&["instances", "nodes", "projects"], "instances (default), nodes, or projects of instance_ref.")),
            ("instance_ref", nullable("string", "With kind projects: whose projects.")),
        ], &[]),
        "session_archive" => (vec![("archived", nullable("boolean", "false brings an archived session back."))], &[]),
        "session_messages" => (vec![("last_assistant", nullable("boolean", "true: only the last assistant answer; takes only session_ref."))], &[]),
        "workflow_list" => (vec![("kind", choice(&["workflow", "block"], "block: reusable blocks instead of workflows."))], &[]),
        "workflow_save" => (vec![
            ("kind", choice(&["workflow", "block"], "block: save a reusable block (needs source and signature).")),
            ("signature", nullable("string", "With kind block: the block's signature.")),
        ], &[]),
        "workflow_get" => (vec![
            ("kind", choice(&["workflow", "block"], "block: a reusable block.")),
            ("show", choice(&["definition", "revisions", "automations"],
                "revisions or automations instead of the definition; automations without name: all of them.")),
        ], &["name"]),
        "workflow_state_set" => (vec![("delete", nullable("boolean", "true deletes key at revision (value is ignored)."))], &["value"]),
        "workflow_resume" => (vec![
            ("question_id", nullable("string", "With answer: which question of the paused run.")),
            ("answer", nullable("string", "Answers question_id instead of resuming.")),
        ], &[]),
        "workflow_runs" => (vec![
            ("jobs", nullable("boolean", "true: durable jobs instead of runs, as summary rows (job_id works in workflow_status and workflow_cancel).")),
            ("full", nullable("boolean", "With jobs: whole job bodies (large).")),
        ], &[]),
        "workflow_status" | "workflow_cancel" => (vec![("job_id", nullable("string", "A durable job instead of run_id."))], &["run_id"]),
        "mailbox_share" => (vec![], &["topic"]),
        _ => (vec![], &[]),
    }
}

/// Adds to the advertised schema of `name` the arguments of the tools joined into it.
pub fn extend_schema(name: &str, schema: &mut Value) {
    let (added, optional) = additions(name);
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for (key, value) in added {
            properties.insert(key.into(), value);
        }
        if name == "mailbox_share"
            && let Some(topic) = properties.get_mut("topic")
        {
            topic["description"] = json!("Omitted: a link that lets the agent create a new topic.");
        }
    }
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|key| !optional.iter().any(|name| key == name));
    }
}

#[cfg(test)]
#[path = "tests/joins_tests.rs"]
mod tests;
