//! Public mailbox pages. They sit outside owner authentication: the key in
//! the link is the permission, checked by `mailbox_page`.

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use crate::primary::Primary;
use herder::{
    application::{
        coordination::{
            channel::{OUTCOME_UNKNOWN, Pending, Step, Waits, after_delivery, may_try, tell_unreachable},
            channel_store::ChannelStore,
            mailbox::Context,
            mailbox, mailbox_cold, mailbox_choice,
            mailbox_page::{Page, Params, handle},
            mailbox_session::canonical,
            mailbox_wake::{self, Lookup, TopicWake, Use, next_lookup},
            take,
        },
        fleet::meshd::fanout::unique,
        scoped_stop::mcp_task_server::ScopedTaskServer,
    },
    domain::address::{InstanceRef, NodeRef},
    mcp::catalog,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::task::{self, JoinSet};

pub fn router(store: ChannelStore) -> Router {
    Router::new()
        .route("/mailbox/{*path}", get(open).post(open))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(store)
}

/// Body parameters win over the query; JSON and form bodies are both fine.
fn merge(mut query: Params, form: bool, body: &[u8]) -> Option<Params> {
    if body.is_empty() {
        return Some(query);
    }
    if form {
        let url =
            reqwest::Url::parse(&format!("http://x/?{}", std::str::from_utf8(body).ok()?)).ok()?;
        query.extend(url.query_pairs().into_owned());
        return Some(query);
    }
    let Value::Object(fields) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    for (name, value) in fields {
        let text = match value {
            Value::Null => continue,
            Value::String(text) => text,
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            other => other.to_string(),
        };
        query.insert(name, text);
    }
    Some(query)
}

async fn open(
    State(store): State<ChannelStore>,
    Path(path): Path<String>,
    Query(query): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    let page = match merge(query, form, &body) {
        None => Page {
            status: 400,
            body: "Send a JSON object or a form.\n".into(),
        },
        Some(params) => tokio::task::spawn_blocking(move || {
            Context::now("link".into()).map(|context| handle(&store, &path, &params, &context))
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(Page {
            status: 503,
            body: "The mailbox did not answer. Retry with the same nonce.\n".into(),
        }),
    };
    (
        StatusCode::from_u16(page.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::HeaderName::from_static("x-robots-tag"),
                "noindex, nofollow",
            ),
        ],
        page.body,
    )
        .into_response()
}

/// How often the topic files are checked for letters that should wake someone.
const WAKE_TICK: Duration = Duration::from_secs(15);
/// Every Nth tick reads all topics again, for hourly re-wakes.
const FULL_SCAN_TICKS: u64 = 40;

/// A running delivery: what it carries, the letters it gives in full, and the
/// refusals before it.
struct Sending {
    started_ms: i64,
    due: TopicWake,
    given: Vec<u64>,
    pending: Option<Pending>,
}

/// Whether letters to a session that can wait stay for now.
pub type Holds = Arc<dyn Fn(String, Waits) -> BoxFuture<'static, bool> + Send + Sync>;

/// Whether the owner has taken the chat for themselves (`/take`).
pub type Taken = Arc<dyn Fn(String) -> BoxFuture<'static, bool> + Send + Sync>;

/// Whether the questions of a wake got an answer without waking anyone.
pub type Tries = Arc<dyn Fn(TopicWake) -> BoxFuture<'static, bool> + Send + Sync>;

/// What follows a letter that has gone to its addressee.
pub type Follows = Arc<dyn Fn(TopicWake) -> BoxFuture<'static, ()> + Send + Sync>;
pub type LimitRead = Arc<dyn Fn(String) -> BoxFuture<'static, Option<Value>> + Send + Sync>;
pub type Journal = Arc<dyn Fn(String) + Send + Sync>;

enum Ended {
    Handed(bool),
    Tried(Result<(), String>),
    /// Nothing was sent: this is no moment to wake the chat, and the letters
    /// can wait or their questions are answered.
    Held,
    /// Nothing was sent: the owner talks there.
    Taken,
}

/// The waking state between rounds: seen files, deliveries on their way and
/// failed ones. A delivery may take minutes, so nothing waits for it.
#[derive(Default)]
pub struct Waker {
    scan: mailbox_wake::Scan,
    /// (topic, member) of deliveries to try again.
    pending: BTreeMap<(String, String), Pending>,
    /// Without it every letter goes at once.
    holds: Option<Holds>,
    /// Without it no chat is ever the owner's alone.
    taken: Option<Taken>,
    /// Without it every question goes to its addressee.
    tries: Option<Tries>,
    follows: Option<Follows>,
    observer: Option<(LimitRead, Journal)>,
    trial: Option<experiment::Trial>,
    /// (topic, member) of letters that stay, and when to ask about them again.
    held: BTreeMap<(String, String), i64>,
    /// Sessions the owner has taken, and when to look again: no letter goes there.
    kept: HashMap<String, i64>,
    tasks: JoinSet<Ended>,
    sending: HashMap<task::Id, Sending>,
    /// Something ended, so letters held back by it may go.
    rescan: bool,
}

impl Waker {
    pub fn holding(holds: Holds) -> Self {
        Self { holds: Some(holds), ..Self::default() }
    }

    /// `taken` is asked before every delivery.
    pub fn leaving(self, taken: Taken) -> Self {
        Self { taken: Some(taken), ..self }
    }

    /// `tries` is asked only about chats that `holds` finds cold.
    pub fn trying(self, tries: Tries) -> Self {
        Self { tries: Some(tries), ..self }
    }

    /// `follows` runs beside the waker, which does not wait for it.
    pub fn following(self, follows: Follows) -> Self {
        Self { follows: Some(follows), ..self }
    }

    pub fn observing(self, read: LimitRead, log: Journal) -> Self {
        Self { observer: Some((read, log)), ..self }
    }

    /// One pass: starts the deliveries that are due; `settle` records them.
    /// `deliver` takes the arguments of `deliver_message`.
    pub async fn round<F, R>(
        &mut self,
        store: &ChannelStore,
        full: bool,
        deliver: F,
    ) -> std::io::Result<()>
    where
        F: Fn(Value) -> R,
        R: Future<Output = Result<(), String>> + Send + 'static,
    {
        let context = Context::now("wake".into())?;
        let now_ms = context.now_ms;
        let (kept, held) = (self.kept.len(), self.held.len());
        self.kept.retain(|_, ask_at| *ask_at > now_ms);
        // A wake that was held is asked about again, though its topic is as it was.
        self.held.retain(|_, ask_at| *ask_at > now_ms);
        let full = full || self.rescan || !self.pending.is_empty() || self.kept.len() < kept || self.held.len() < held;
        let due = tokio::task::block_in_place(|| self.scan.due(store, now_ms, full))?;
        self.rescan = false;
        self.pending.retain(|(topic, member), _| {
            due.iter()
                .any(|d| d.topic == *topic && d.wake.member == *member)
        });
        let mut busy: HashSet<String> =
            self.sending.values().map(|sending| sending.due.wake.session.clone()).collect();
        let pending = |due: &TopicWake| self.pending.get(&id(due)).copied();
        let may_go = |due: &TopicWake| {
            !self.kept.contains_key(&due.wake.session) && (due.wake.waits.is_none() || !self.held.contains_key(&id(due)))
        };
        for due in mailbox_wake::startable(due, &busy, |due| may_try(pending(due), now_ms) && may_go(due)) {
            let pending = pending(&due);
            let refusals = pending.map_or(0, |pending| pending.failures);
            if busy.contains(&due.wake.session) {
                continue;
            }
            let Some((args, given)) = mailbox_wake::delivery(store, &due, refusals, &context) else {
                continue;
            };
            busy.insert(due.wake.session.clone());
            let session = args["session_ref"].as_str().unwrap_or_default().to_owned();
            let finished = due.wake.finished.is_some();
            // A question has just come up, whenever it was written. A letter to judge
            // goes at once only into a turn that runs anyway.
            let tries = self.tries.clone().filter(|_| (finished || !due.wake.asks.is_empty()) && refusals == 0);
            let news = !due.wake.to_judge().is_empty();
            let waits = due.wake.waits.or(tries.as_ref().map(|_| Waits { since_ms: now_ms, news, gathered_ms: None }));
            // Of a finished session it does not matter whether it is cold.
            let held = self.holds.as_ref().zip(waits.filter(|_| !finished)).map(|(holds, waits)| holds(session.clone(), waits));
            let taken = self.taken.as_ref().map(|taken| taken(session));
            let tried = tries.map(|tries| tries(due.clone()));
            let trial = self.trial.clone().map(|trial| (trial, store.clone(), due.clone(), args.clone()));
            let sent = deliver(args);
            let task = self.tasks.spawn(async move {
                if let Some(taken) = taken
                    && taken.await
                {
                    return Ended::Taken;
                }
                let may_stay = match held {
                    Some(held) => held.await,
                    None => finished,
                };
                if may_stay {
                    let stays = match tried {
                        Some(tried) => tried.await,
                        None => !finished,
                    };
                    if stays {
                        return Ended::Held;
                    }
                }
                if let Some((trial, store, due, args)) = trial
                    && let Some(created) = trial.run(&store, &due, &args, now_ms, refusals).await {
                    return Ended::Handed(created);
                }
                Ended::Tried(sent.await)
            });
            self.sending.insert(task.id(), Sending { started_ms: now_ms, due, given, pending });
        }
        Ok(())
    }

    /// Waits for the next delivery to end and records it in its topic; `false`
    /// when none is on its way.
    pub async fn settle(&mut self, store: &ChannelStore) -> std::io::Result<bool> {
        let (task, outcome) = match self.tasks.join_next_with_id().await {
            None => return Ok(false),
            Some(Ok(done)) => done,
            // It broke off, perhaps after the letter was sent.
            Some(Err(error)) => (error.id(), Ended::Tried(Err(OUTCOME_UNKNOWN.to_owned()))),
        };
        self.rescan = true;
        let Some(Sending { started_ms, due, given, pending }) = self.sending.remove(&task) else {
            return Ok(true);
        };
        let id = id(&due);
        let now_ms = Context::now("wake".into())?.now_ms;
        if let Ended::Handed(created) = outcome {
            self.pending.remove(&id);
            let failed = (!created).then_some(OUTCOME_UNKNOWN);
            let full: Vec<_> = due.wake.letters.iter().filter(|_| created).map(|p| p.seq).collect();
            return mailbox_wake::record(store, &due, &full, failed, now_ms).map(|_| true);
        }
        if matches!(outcome, Ended::Taken) {
            herder::qlog!("mailbox wake left topic={} member={} up_to={}: the owner has the chat", id.0, id.1, due.wake.up_to);
            self.kept.insert(due.wake.session, now_ms.saturating_add(take::RECHECK_MS));
            return Ok(true);
        }
        let Ended::Tried(outcome) = outcome else {
            herder::qlog!("mailbox wake held topic={} member={} up_to={}", id.0, id.1, due.wake.up_to);
            self.held.insert(id, now_ms.saturating_add(due.wake.waits.as_ref().map_or(mailbox_cold::RECHECK_MS, mailbox_cold::recheck_ms)));
            return Ok(true);
        };
        let outcome = outcome.as_ref().copied().map_err(|reason| reason.as_str());
        let step = after_delivery(pending, outcome, now_ms);
        if tell_unreachable(&step) && due.wake.letters.iter().any(|p| p.via.as_deref() != Some("wake-failure")) {
            tell_coordinator(store, &due, outcome.err().unwrap_or_default(), now_ms);
        }
        if let Err(reason) = &outcome {
            let what = if *reason == OUTCOME_UNKNOWN { "unconfirmed" } else { "failed" };
            herder::qlog!(
                "mailbox wake {what} topic={} member={} up_to={} reason={reason} will_retry={}",
                id.0,
                id.1,
                due.wake.up_to,
                will_retry(&step)
            );
        }
        match step {
            Step::Retry(next) => {
                self.pending.insert(id, next);
            }
            Step::Record(failed) => {
                self.pending.remove(&id);
                mailbox_wake::record(store, &due, &given, failed.as_deref(), now_ms)?;
                if let Some((read, log)) = self.observer.clone() {
                    let first = move |seen: Option<&Value>| {
                        let status = seen.cloned().unwrap_or_default();
                        tokio::task::spawn_blocking(move || {
                            log(mailbox_choice::journal(&id.0, &id.1, &status, started_ms));
                        });
                    };
                    tokio::spawn(crate::mailbox_limit::observed(store.clone(), due.clone(),
                        move |session| read(session), crate::mailbox_limit::AGAIN, first));
                }
                if let Some(follows) = &self.follows {
                    tokio::spawn(follows(due));
                }
            }
        }
        Ok(true)
    }
}

fn will_retry(step: &Step) -> bool {
    matches!(step, Step::Retry(_))
}

/// Several topics wait for one member at once: the nonce keeps it to one letter.
fn tell_coordinator(store: &ChannelStore, due: &TopicWake, reason: &str, now_ms: i64) {
    let member = &due.wake.member;
    let reason: String = reason.chars().take(200).collect();
    let notice = json!({
        "topic": "agent-herder",
        "me": "herder",
        "to": ["coordinator@agent-herder"],
        "tag": "important",
        "nonce": format!("unreachable:{member}:{}", now_ms / 21_600_000),
        "text": format!(
            "Letters to {member} have not arrived for about 20 minutes: {reason}. {} wait in topic {}; herder keeps trying for two hours. If the reason names the browser, see whether the browser of that profile runs at all.",
            due.wake.letters.len(), due.topic,
        ),
    });
    let sent = Context::now("wake-alert".into())
        .map_err(|error| error.to_string())
        .and_then(|ctx| mailbox::call(store, "mailbox_post", notice, &ctx).map(drop).map_err(str::to_owned));
    if let Err(error) = sent {
        herder::qlog!("mailbox unreachable member={member} not told: {error}");
    }
}

fn id(due: &TopicWake) -> (String, String) {
    (due.topic.clone(), due.wake.member.clone())
}

struct Owner {
    instance: InstanceRef,
    harness: String,
    server: Arc<ScopedTaskServer>,
}

/// The owners of this process as they are now: (node, instance, harness, server).
/// Read again on each request or wake-up pass, so an owner added at runtime is seen.
pub type Readers = Arc<
    dyn Fn() -> Vec<(String, String, String, ScopedTaskServer)> + Send + Sync,
>;

fn reader_owner((node, id, harness, server): &(String, String, String, ScopedTaskServer)) -> Owner {
    Owner {
        instance: InstanceRef {
            node: NodeRef(node.clone()),
            instance_id: id.clone(),
        },
        harness: harness.clone(),
        server: Arc::new(server.clone()),
    }
}

impl Owner {
    /// What an address may call it by.
    fn names(&self) -> [&str; 2] {
        [&self.harness, &self.instance.instance_id]
    }

    async fn session_ref(&self, tool: &str, args: Value) -> Result<String, String> {
        let request = catalog::dispatch(tool, args).map_err(|_| "invalid_arguments")?;
        let answer = self.server.panel_call(request).await.ok_or("unsupported")?;
        let value = answer.structured_content.unwrap_or(Value::Null);
        let field = |name: &str| value[name].as_str().map(str::to_owned);
        field("session_ref").ok_or_else(|| field("code").unwrap_or("session_not_found".into()))
    }
}

/// The servers a wake-up can go through: a session answers only to its owner.
#[derive(Clone)]
pub struct Owners {
    primary: Primary,
    /// (node, instance, harness) of this process's own owner.
    own: (String, String, String),
    readers: Readers,
}

impl Owners {
    /// `readers` gives (node, instance, harness, server) of every owner as it is
    /// now; the only owner of a single profile is `primary` alone.
    pub fn new(
        (node, id, harness, primary): (&str, &str, &str, Primary),
        readers: Readers,
    ) -> Self {
        Self {
            primary,
            own: (node.into(), id.into(), harness.into()),
            readers,
        }
    }

    /// The owners as they are at this call.
    fn all(&self) -> Vec<Owner> {
        let mut all: Vec<Owner> = (self.readers)().iter().map(reader_owner).collect();
        if all.is_empty() {
            let (node, id, harness) = &self.own;
            let single = (node.clone(), id.clone(), harness.clone(), (*self.primary.now()).clone());
            all.push(reader_owner(&single));
        }
        all
    }

    /// The one owner that knows the session. Without a clear answer the primary
    /// is asked, and its refusal is retried and recorded like any other.
    fn of(&self, session: &str) -> Arc<ScopedTaskServer> {
        let all = self.all();
        let known = all.iter().map(|o| o.server.knows_session(&o.instance, session));
        unique(known)
            .map_or_else(|| self.primary.now(), |i| all[i].server.clone())
    }

    /// Herder's reference for an address in a topic: asks the owners in the
    /// order `next_lookup` decides. A session that herder has not met yet is
    /// registered, which its harness confirms or refuses.
    async fn resolve(&self, address: &str, needed: Use) -> Result<String, String> {
        let all = self.all();
        let names = all.iter().flat_map(Owner::names);
        let Some((name, native)) = mailbox_wake::native_address(address, needed, names) else {
            return Ok(address.to_owned());
        };
        let owners: Vec<&Owner> =
            all.iter().filter(|owner| owner.names().contains(&name)).collect();
        let mut answers = Vec::new();
        loop {
            let answer = match next_lookup(owners.len(), &answers) {
                Lookup::Done(result) => return result,
                Lookup::Resolve(i) => {
                    let args = json!({"harness": owners[i].harness, "native_session_id": native});
                    owners[i].session_ref("session_resolve", args).await
                }
                Lookup::Register(i) => {
                    let args = json!({
                        "instance_ref": owners[i].instance.instance_id,
                        "native_session_id": native,
                        "request_key": format!("mailbox-{address}"),
                    });
                    owners[i].session_ref("session_register", args).await
                }
            };
            answers.push(answer);
        }
    }
}

/// How long the last activity of a session may take to read.
const OBSERVE: Duration = Duration::from_secs(30);
/// How long the last messages of a chat may take before a letter goes there anyway.
const LOOK: Duration = Duration::from_secs(10);

#[path = "mailbox_delivery.rs"]
mod delivery;
#[path = "mailbox_experiment.rs"]
pub mod experiment;
pub use delivery::spawn_waker;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_final_refusal_wakes_the_writer_once_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let call = |name, args| mailbox::call(&store, name, args, &Context::now("test".into()).unwrap()).unwrap();
        for me in ["writer", "reader"] {
            call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
        }
        call("mailbox_post", json!({"topic":"t","me":"writer","to":["reader"],"tag":"important","text":"broken"}));
        let sent = std::sync::Mutex::new(Vec::new());
        for _ in 0..3 {
            let mut waker = Waker::default();
            waker.round(&store, true, |args| {
                sent.lock().unwrap().push(args);
                std::future::ready(Err("cloud_session_archived".into()))
            }).await.unwrap();
            while waker.settle(&store).await.unwrap() {}
        }
        let sent = sent.into_inner().unwrap();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0]["session_ref"], "session:reader");
        assert_eq!(sent[1]["session_ref"], "session:writer");
        let text = sent[1]["message"].as_str().unwrap();
        assert!(["#1", "reader", "cloud_session_archived"].iter().all(|word| text.contains(*word)), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn account_policy_refusal_is_recorded_once_and_not_retried_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let call = |name, args| mailbox::call(&store, name, args, &Context::now("test".into()).unwrap()).unwrap();
        for me in ["writer", "reader"] {
            call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
        }
        let post = || call("mailbox_post", json!({"topic":"t","me":"writer","to":["reader"],"tag":"important","text":"work"}));
        let refusal = "adapter_refused: account_not_allowed: project fixture restricts accounts; this session's account could not be determined.";
        let sent = std::sync::Mutex::new(Vec::new());
        for expected in [1, 2] {
            post();
            for _ in 0..3 {
                // Fresh wakers simulate a restart, losing any in-memory retry state.
                let mut waker = Waker::default();
                waker.round(&store, true, |args| {
                    let reader = args["session_ref"] == "session:reader";
                    sent.lock().unwrap().push(args);
                    std::future::ready(if reader { Err(refusal.into()) } else { Ok(()) })
                }).await.unwrap();
                while waker.settle(&store).await.unwrap() {}
            }
            let sent = sent.lock().unwrap();
            assert_eq!(sent.iter().filter(|args| args["session_ref"] == "session:reader").count(), expected);
            assert!(sent.iter().any(|args| args["session_ref"] == "session:writer"
                && args["message"].as_str().unwrap_or_default().contains(refusal)));
            let journal = std::fs::read_to_string(store.topic_path("t").unwrap()).unwrap();
            assert_eq!(journal.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|row| row["type"] == "wake" && row["from"] == "reader" && row["failed"] == refusal).count(), expected);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_batched_unconfirmed_wake_is_not_promised_or_retried() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let call = |name, args| {
            mailbox::call(&store, name, args, &Context::now("test".into()).unwrap()).unwrap()
        };
        for me in ["writer", "reader"] {
            call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
        }
        let letter = |tag, text| {
            call("mailbox_post", json!({"topic":"t","me":"writer","to":["reader"],"tag":tag,"text":text}))
        };
        let posted = letter("important", "please resume");
        assert_eq!(posted["wakes"], json!(["reader"]));
        assert_eq!(posted["wakeStatus"], "requested", "{posted}");
        letter("report", "more context");

        let sent = std::sync::Mutex::new(Vec::new());
        for _ in 0..3 {
            let mut waker = Waker::default();
            waker.round(&store, true, |args| {
                let reader = args["session_ref"] == "session:reader";
                sent.lock().unwrap().push(args);
                std::future::ready(if reader { Err(OUTCOME_UNKNOWN.into()) } else { Ok(()) })
            }).await.unwrap();
            while waker.settle(&store).await.unwrap() {}
        }
        let sent = sent.into_inner().unwrap();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0]["session_ref"], "session:reader");
        let batched = sent[0]["message"].as_str().unwrap();
        assert!(batched.contains("please resume") && batched.contains("more context"), "{batched}");
        assert_eq!(sent[1]["session_ref"], "session:writer");
        let notice = sent[1]["message"].as_str().unwrap();
        assert!(notice.contains("Letter #1: could not confirm waking reader"), "{notice}");
        assert!(!notice.contains("Letter #2: could not confirm"), "{notice}");
    }

    #[test]
    fn question_answer_and_report_receipts_are_honest() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let call = |name, args| {
            mailbox::call(&store, name, args, &Context::now("test".into()).unwrap()).unwrap()
        };
        for me in ["writer", "reader"] {
            call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
        }

        let question = call(
            "mailbox_post",
            json!({"topic":"t","me":"writer","to":["reader"],"tag":"question","text":"which port?"}),
        );
        assert_eq!(question["wakes"], json!(["reader"]));
        assert_eq!(question["wakeStatus"], "requested");
        assert!(question["wakesMeaning"].as_str().unwrap().contains("not confirmed"));

        let answer = call(
            "mailbox_post",
            json!({"topic":"t","me":"reader","to":["writer"],"tag":"report","replyTo":1,"text":"8080"}),
        );
        assert_eq!(answer["wakes"], json!(["writer"]));
        assert_eq!(answer["wakeStatus"], "requested");
        assert!(answer["wakesMeaning"].as_str().unwrap().contains("not confirmed"));

        let report = call(
            "mailbox_post",
            json!({"topic":"t","me":"writer","to":["reader"],"tag":"report","text":"rolled out"}),
        );
        // The post response reports the matching address, not a delivery claim;
        // the waker later filters report-only mail without starting a turn.
        assert_eq!(report["wakes"], json!(["reader"]));
        assert_eq!(report["wakeStatus"], "requested");
    }

    #[test]
    fn wake_diagnostic_marks_retry_decision() {
        assert!(will_retry(&Step::Retry(Pending { failures: 1, retry_at_ms: 10 })));
        assert!(!will_retry(&Step::Record(Some("adapter_refused".into()))));
        assert!(!will_retry(&Step::Record(None)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_no_letter_reaches_is_told_to_the_coordinator_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let call = |name, args| mailbox::call(&store, name, args, &Context::now("mcp:test".into()).unwrap()).unwrap();
        let mut waker = Waker::default();
        for topic in ["one", "two"] {
            call("mailbox_join", json!({"topic": topic, "me": "dot", "session": "session:dot"}));
            call("mailbox_post", json!({"topic": topic, "me": "lead", "to": ["dot"], "tag": "important", "text": "do it"}));
        }
        let told = || {
            let file = std::fs::read_to_string(store.topic_path("agent-herder").unwrap()).unwrap_or_default();
            file.matches("have not arrived").count()
        };
        for failures in 0..5 {
            for topic in ["one", "two"] {
                if failures > 0 {
                    waker.pending.insert((topic.into(), "dot".into()), Pending { failures, retry_at_ms: 0 });
                }
            }
            for _ in 0..2 {
                waker.round(&store, true, |_| std::future::ready(Err("browser_before_send".into()))).await.unwrap();
                while waker.settle(&store).await.unwrap() {}
            }
            assert_eq!(told(), usize::from(failures >= 3), "after {} refusals", failures + 1);
        }
    }

    #[test]
    fn body_forms_mean_the_same() {
        let query = Params::from([("from".into(), "a".into())]);
        let json = merge(
            query.clone(),
            false,
            br#"{"text":"x y","to":["b","c"],"replyTo":2}"#,
        )
        .unwrap();
        let form = merge(query.clone(), true, b"text=x+y&to=b%2Cc&replyTo=2").unwrap();
        assert_eq!(json, form);
        assert_eq!(json["to"], "b,c");
        assert_eq!(merge(query.clone(), false, b"").unwrap(), query);
        assert_eq!(merge(query, false, b"[1]"), None);
    }
}
