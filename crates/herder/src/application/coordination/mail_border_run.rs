//! The recorded worker behind a one-time mailbox address. A letter gives a
//! lookup hint, not evidence: only the canonical job and exact question or
//! assignment can bind it to a native session.
use super::{Facts, WorkerModels, allowed, hand_out};
use crate::application::{
    automation_jobs::{JobRecord, JobRegistry, JobState},
    coordination::channel::{Channel, GoalState, Post, Tag},
};
use serde_json::Value;

const QUESTION: &str = "herder-question-";
const HANDS: &str = "herder-hands-";

pub(super) fn ephemeral(member: &str) -> bool {
    member.starts_with(QUESTION) || hand_out::is_hands(member)
}

fn run_id(id: &str) -> bool {
    id.strip_prefix("job-").is_some_and(|id| {
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn unique<T>(mut candidates: impl Iterator<Item = T>) -> Option<T> {
    let found = candidates.next()?;
    candidates.next().is_none().then_some(found)
}

#[derive(Debug, PartialEq, Eq)]
struct Worker {
    harness: String,
    native: String,
    instance: String,
    remote: bool,
    observed_model: Option<String>,
}

fn worker(dispatch: &Value) -> Option<Worker> {
    let harness = dispatch["harness"].as_str()?;
    let native = dispatch["native_session_id"].as_str()?;
    let session = dispatch["session_ref"].as_str()?;
    let remote = dispatch["remote"].as_bool()?;
    let instance = dispatch[if remote { "instance" } else { "child_instance" }].as_str()?;
    if [harness, native, session, instance].iter().any(|part| part.is_empty()) || native == session {
        return None;
    }
    Some(Worker { harness: harness.into(), native: native.into(), instance: instance.into(), remote, observed_model: None })
}

fn question_hint(post: &Post) -> Option<(&str, &str)> {
    let nonce = post.from.strip_prefix(QUESTION)?;
    if post.tag != Some(Tag::Question) || post.nonce.as_deref() != Some(nonce)
        || post.to.len() != 1 || post.to.first().map(String::as_str) != Some("coordinator")
    {
        return None;
    }
    let id = post.text.lines().next()?.strip_prefix("A worker in workflow run ")?
        .strip_suffix(" needs your decision.")?;
    (run_id(id) && nonce.len() == 64).then_some((id, nonce))
}

fn active_dispatches(job: &JobRecord) -> Option<&serde_json::Map<String, Value>> {
    (job.kind == "workflow" && job.state == JobState::Waiting)
        .then_some(())?;
    job.result.as_ref()?.get("dispatch")?.as_object()
}

fn question_worker(job: &JobRecord, post: &Post, topic: &str) -> Option<Worker> {
    let (id, nonce) = question_hint(post)?;
    if job.id != id {
        return None;
    }
    let (key, dispatch) = unique(active_dispatches(job)?.iter().filter_map(|(key, dispatch)| {
        let question = &dispatch["question"];
        if dispatch["coordinator_topic"].as_str() != Some(topic)
            || question["mail_seq"].as_u64() != Some(post.seq)
            || question["id"].is_null()
        {
            return None;
        }
        let actual_nonce = workflows_core::digest::digest(
            format!("{id}:{key}:{}", question["id"]).as_bytes()
        );
        (actual_nonce == nonce).then_some((key, dispatch))
    }))?;
    if let Some((harness, model)) = question_model(job, key, dispatch) {
        let mut observed = dispatch.clone();
        observed["harness"] = Value::String(harness.to_owned());
        let mut worker = worker(&observed)?;
        worker.observed_model = Some(model.to_owned());
        return Some(worker);
    }
    worker(dispatch)
}

/// Only a successful answer observation for this exact pending ask is evidence.
/// The requested model and old observations from a reused session are not.
fn question_model<'a>(job: &JobRecord, key: &str, dispatch: &'a Value) -> Option<(&'a str, &'a str)> {
    let result = job.result.as_ref()?;
    unique(result["pending"].as_array()?.iter().filter(|entry| entry["key"] == key))?;
    if result["journal"].get(key).is_some()
        || dispatch["dispatched"] != true
        || dispatch["remote"] != true
        || dispatch["question"]["state"] != "coordinator"
        || dispatch["instance"] != dispatch["child_instance"]
    {
        return None;
    }
    let receipt = &dispatch["actual_model_receipt"];
    let harness = receipt["harness"].as_str()?;
    match (dispatch["harness"].as_str()?, harness) {
        ("opencode", "opencode") | ("" | "fast-agent", "fast-agent") => {}
        _ => return None,
    }
    let model = dispatch["actual_model"].as_str()?;
    let (provider, id) = model.split_once('/')?;
    if provider.is_empty() || id.is_empty()
        || model.chars().any(|c| c.is_whitespace() || c.is_control())
        || receipt["model"] != model
        || receipt["remote"] != true
    {
        return None;
    }
    let message = dispatch["question"]["message_id"].as_str()?;
    if message.is_empty() || receipt["message_id"] != message {
        return None;
    }
    for field in ["turn_id", "delivery_key", "native_session_id",
        "session_ref", "child_instance", "instance"]
    {
        let observed = receipt[field].as_str()?;
        if observed.is_empty() || dispatch[field] != observed {
            return None;
        }
    }
    Some((harness, model))
}

/// A run can distribute several items, even in one topic. Only the unique
/// dispatch of an active item assigned to this exact address is evidence.
fn hands_worker(job: &JobRecord, channel: &Channel, topic: &str, member: &str) -> Option<Worker> {
    if member.strip_prefix(HANDS) != Some(job.id.as_str()) {
        return None;
    }
    let dispatch = unique(active_dispatches(job)?.values().filter(|dispatch| {
        let item = &dispatch["hand_out_item"];
        item[0].as_str() == Some(topic)
            && item[1].as_str().is_some_and(|id| {
                channel.tasks.values().any(|task| task.id == id
                    && task.goal.state == GoalState::Active
                    && task.assignee.as_deref() == Some(member))
            })
    }))?;
    worker(dispatch)
}

fn lookup(channel: &Channel, topic: &str, member: &str, jobs: &JobRegistry) -> Option<Worker> {
    if member.starts_with(QUESTION) {
        let post = unique(channel.posts.iter().filter(|post| post.from == member))?;
        let (id, _) = question_hint(post)?;
        return question_worker(&jobs.get(id).ok()??, post, topic);
    }
    let id = member.strip_prefix(HANDS)?;
    if !run_id(id) {
        return None;
    }
    hands_worker(&jobs.get(id).ok()??, channel, topic, member)
}

impl Worker {
    fn session(&self) -> String {
        format!("{}:{}", self.harness, self.native)
    }

    fn can_read_model(&self) -> bool {
        // A remote model cannot be read from a local session store. Claude-web
        // is the recorded harness's model family (the existing record adapter).
        !self.remote || self.harness == "claude-web"
    }
}

fn worker_facts(
    models: &WorkerModels,
    member: &str,
    worker: Option<&Worker>,
    model: Option<String>,
) -> Facts {
    let mut facts = Facts {
        member: member.into(), account: None, model: None, service: None, session: None,
    };
    let Some(worker) = worker else {
        return facts;
    };
    facts.session = Some(worker.session());
    if let Some(model) = &worker.observed_model {
        facts.account = if worker.harness == "fast-agent" {
            allowed::observed_backend_account(models, &worker.instance, model)
        } else {
            allowed::unambiguous_account(models, &worker.instance, model)
        };
        facts.model = Some(model.clone());
        return facts;
    }
    let Some(model) = model.filter(|_| worker.can_read_model()) else {
        return facts;
    };
    let (account, service) = allowed::account(models, &worker.instance, Some(&model))
        .map_or_else(|| allowed::recorded(models, &model), |account| (Some(account), None));
    facts.account = account;
    facts.model = Some(model);
    facts.service = service;
    facts
}

pub(super) fn known(models: &WorkerModels, channel: &Channel, topic: &str, member: &str, jobs: Option<&JobRegistry>) -> Facts {
    let worker = jobs.and_then(|jobs| lookup(channel, topic, member, jobs));
    let model = worker.as_ref().filter(|worker| worker.can_read_model())
        .and_then(|worker| crate::adapters::session_record::read(&worker.session()));
    worker_facts(models, member, worker.as_ref(), model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job(id: &str, dispatch: Value) -> JobRecord {
        JobRecord {
            id: id.into(), kind: "workflow".into(), request_key: "fixture".into(),
            state: JobState::Waiting, created_at_ms: 0, updated_at_ms: 0,
            owner_session_id: None, progress: 0, status_message: None,
            result: Some(json!({"dispatch":dispatch})), metadata: None, error: None,
        }
    }

    fn local() -> Value {
        json!({"harness":"claude-web","native_session_id":"native","session_ref":"session:owner",
            "child_instance":"fixture-instance","remote":false})
    }

    #[test]
    fn facts_respect_record_provenance_and_keep_the_canonical_session() {
        let models = serde_json::from_value(json!({
            "accountPlaces": {"gpt/pro100": ["fixture-instance"]}
        })).unwrap();
        let local = Worker {
            harness: "opencode".into(), native: "native".into(),
            instance: "fixture-instance".into(), remote: false, observed_model: None,
        };
        let remote = Worker {
            harness: local.harness.clone(), native: local.native.clone(),
            instance: local.instance.clone(), remote: true, observed_model: None,
        };
        let web = Worker {
            harness: "claude-web".into(), native: "chat".into(),
            instance: "unknown-instance".into(), remote: true, observed_model: None,
        };
        for (worker, observed, session, model, account, service) in [
            (None, Some("claude-web"), None, None, None, None),
            (Some(&local), None, Some("opencode:native"), None, None, None),
            (Some(&local), Some("opencodex/gpt-6"), Some("opencode:native"),
                Some("opencodex/gpt-6"), Some("gpt/pro100"), None),
            (Some(&remote), Some("opencodex/gpt-6"), Some("opencode:native"), None, None, None),
            (Some(&web), Some("claude-web"), Some("claude-web:chat"),
                Some("claude-web"), None, Some("claude-web")),
        ] {
            let facts = worker_facts(&models, "recipient", worker, observed.map(str::to_owned));
            assert_eq!(facts, Facts {
                member: "recipient".into(),
                session: session.map(str::to_owned),
                model: model.map(str::to_owned),
                account: account.map(str::to_owned),
                service: service.map(str::to_owned),
            });
        }
    }

    #[test]
    fn exact_question_is_not_a_model_claim_in_the_letter() {
        let id = format!("job-{}", "a".repeat(64));
        let nonce = workflows_core::digest::digest(format!("{id}:ask:{}", json!("question")).as_bytes());
        let mut dispatch = local();
        dispatch["coordinator_topic"] = json!("p");
        dispatch["question"] = json!({"id":"question","mail_seq":7});
        let job = job(&id, json!({"ask":dispatch}));
        let post = Post {
            from: format!("{QUESTION}{nonce}"), nonce: Some(nonce), tag: Some(Tag::Question),
            to: vec!["coordinator".into()], seq: 7,
            text: format!("A worker in workflow run {id} needs your decision.\nModel: not authority"),
            ..Post::default()
        };
        let expected = worker(&dispatch).expect("the fixture names a native worker");
        assert_eq!(question_worker(&job, &post, "p"), Some(expected));
        assert!(question_worker(&job, &post, "other").is_none());
        let wrong_seq = Post { seq: 8, ..post.clone() };
        assert!(question_worker(&job, &wrong_seq, "p").is_none());
        let wrong_nonce = Post { nonce: Some("forged".into()), ..post };
        assert!(question_worker(&job, &wrong_nonce, "p").is_none());
    }

    #[test]
    fn a_hands_address_with_two_active_dispatches_is_ambiguous() {
        let id = format!("job-{}", "b".repeat(64));
        let member = format!("{HANDS}{id}");
        let task = |id: &str| json!({"type":"task","id":id,"from":"planner","text":"do",
            "state":"active","assignee":member}).to_string();
        let one = crate::application::coordination::channel::fold(&task("a"));
        let both = crate::application::coordination::channel::fold(&format!("{}\n{}", task("a"), task("b")));
        let mut a = local();
        a["hand_out_item"] = json!(["p","a"]);
        let mut b = local();
        b["hand_out_item"] = json!(["p","b"]);
        let job = job(&id, json!({"one":a,"two":b}));
        let expected = worker(&a).expect("the fixture names a native worker");
        assert_eq!(hands_worker(&job, &one, "p", &member), Some(expected));
        assert!(hands_worker(&job, &both, "p", &member).is_none());
        assert!(hands_worker(&job, &one, "other", &member).is_none());
    }
}
