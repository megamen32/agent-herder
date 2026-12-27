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
            channel::{OUTCOME_UNKNOWN, Pending, Step, Waits, after_delivery, may_try},
            channel_store::ChannelStore,
            mailbox::Context,
            mailbox_cold,
            mailbox_page::{Page, Params, handle},
            mailbox_session::canonical,
            mailbox_wake::{self, Lookup, TopicWake, Use, next_lookup},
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
    due: TopicWake,
    given: Vec<u64>,
    pending: Option<Pending>,
}

/// Whether letters to a session that can wait stay for now.
pub type Holds = Arc<dyn Fn(String, Waits) -> BoxFuture<'static, bool> + Send + Sync>;

/// Whether the questions of a wake got an answer without waking anyone.
pub type Tries = Arc<dyn Fn(TopicWake) -> BoxFuture<'static, bool> + Send + Sync>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    Confirmed,
    Missing,
}

pub type Receipts = Arc<
    dyn Fn(String, String) -> BoxFuture<'static, Result<Receipt, String>> + Send + Sync,
>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiptAction {
    Wait,
    Check,
    Resend,
}

fn receipt_action(age_ms: i64, checks: u8, errors: u8) -> ReceiptAction {
    if errors >= 3 {
        return ReceiptAction::Wait;
    }
    match checks {
        0 if age_ms >= 120_000 => ReceiptAction::Check,
        1 if age_ms >= 900_000 => ReceiptAction::Check,
        2 if age_ms >= 960_000 => ReceiptAction::Resend,
        _ => ReceiptAction::Wait,
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ReconcileState {
    checks: u8,
    errors: u8,
    next_at_ms: i64,
}


/// What follows a letter that has gone to its addressee.
pub type Follows = Arc<dyn Fn(TopicWake) -> BoxFuture<'static, ()> + Send + Sync>;

enum Ended {
    Tried(Result<(), String>),
    /// Nothing was sent: this is no moment to wake the chat, and the letters
    /// can wait or their questions are answered.
    Held,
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
    /// Without it every question goes to its addressee.
    tries: Option<Tries>,
    receipts: Option<Receipts>,
    follows: Option<Follows>,
    /// (topic, member) of letters that stay, and when to ask about them again.
    held: BTreeMap<(String, String), i64>,
    tasks: JoinSet<Ended>,
    sending: HashMap<task::Id, Sending>,
    /// Something ended, so letters held back by it may go.
    rescan: bool,
    reconcile: BTreeMap<(String, String), ReconcileState>,
}

impl Waker {
    pub fn holding(holds: Holds) -> Self {
        Self { holds: Some(holds), ..Self::default() }
    }

    /// `tries` is asked only about chats that `holds` finds cold.
    pub fn trying(self, tries: Tries) -> Self {
        Self { tries: Some(tries), ..self }
    }

    pub fn receipting(self, receipts: Receipts) -> Self {
        Self { receipts: Some(receipts), ..self }
    }

    /// `follows` runs beside the waker, which does not wait for it.
    pub fn following(self, follows: Follows) -> Self {
        Self { follows: Some(follows), ..self }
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
        let full = full || self.rescan || !self.pending.is_empty();
        let mut due = tokio::task::block_in_place(|| self.scan.due(store, now_ms, full))?;
        self.rescan = false;
        if let Some(receipts) = &self.receipts {
            let mut normal = Vec::with_capacity(due.len());
            for item in due {
                let Some(started) = item.wake.unconfirmed_at_ms else {
                    normal.push(item);
                    continue;
                };
                let Some(key) = item.wake.request_key.clone() else {
                    normal.push(item);
                    continue;
                };
                let ident = id(&item);
                let mut state = self.reconcile.get(&ident).copied().unwrap_or(ReconcileState {
                    next_at_ms: started.saturating_add(120_000),
                    ..ReconcileState::default()
                });
                if now_ms < state.next_at_ms {
                    self.reconcile.insert(ident, state);
                    continue;
                }
                match receipt_action(now_ms.saturating_sub(started), state.checks, state.errors) {
                    ReceiptAction::Wait => {
                        state.next_at_ms = started.saturating_add(120_000);
                        self.reconcile.insert(ident, state);
                    }
                    ReceiptAction::Check => match receipts(item.wake.session.clone(), key).await {
                        Ok(Receipt::Confirmed) => {
                            self.reconcile.remove(&ident);
                            mailbox_wake::record(store, &item, &item.wake.given, None, now_ms)?;
                            self.rescan = true;
                        }
                        Ok(Receipt::Missing) => {
                            state.checks = state.checks.saturating_add(1);
                            state.next_at_ms = if state.checks == 1 {
                                started.saturating_add(900_000)
                            } else {
                                started.saturating_add(960_000)
                            };
                            self.reconcile.insert(ident, state);
                        }
                        Err(_) if state.errors < 2 => {
                            state.errors += 1;
                            state.next_at_ms = now_ms.saturating_add(30_000);
                            self.reconcile.insert(ident, state);
                        }
                        Err(_) => {
                            state.errors = 3;
                            state.next_at_ms = i64::MAX;
                            self.reconcile.insert(ident, state);
                        }
                    },
                    ReceiptAction::Resend => {
                        self.reconcile.remove(&ident);
                        mailbox_wake::record(store, &item, &item.wake.given, Some("missing_after_turn"), now_ms)?;
                        self.rescan = true;
                    }
                }
            }
            due = normal;
        }
        self.pending.retain(|(topic, member), _| {
            due.iter()
                .any(|d| d.topic == *topic && d.wake.member == *member)
        });
        self.held.retain(|_, ask_at| *ask_at > now_ms);
        let mut busy: HashSet<String> =
            self.sending.values().map(|sending| sending.due.wake.session.clone()).collect();
        let pending = |due: &TopicWake| self.pending.get(&id(due)).copied();
        let may_go = |due: &TopicWake| due.wake.waits.is_none() || !self.held.contains_key(&id(due));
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
            // A question has just come up, whenever it was written.
            let tries = self.tries.clone().filter(|_| !due.wake.asks.is_empty() && refusals == 0);
            let waits = due.wake.waits.or(tries.as_ref().map(|_| Waits { since_ms: now_ms, news: false }));
            let held = self.holds.as_ref().zip(waits).map(|(holds, waits)| holds(session, waits));
            let tried = tries.map(|tries| tries(due.clone()));
            let sent = deliver(args);
            let task = self.tasks.spawn(async move {
                if let Some(held) = held && held.await {
                    let stays = match tried {
                        Some(tried) => tried.await,
                        None => true,
                    };
                    if stays {
                        return Ended::Held;
                    }
                }
                Ended::Tried(sent.await)
            });
            self.sending.insert(task.id(), Sending { due, given, pending });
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
        let Some(Sending { due, given, pending }) = self.sending.remove(&task) else {
            return Ok(true);
        };
        let id = id(&due);
        let Ended::Tried(outcome) = outcome else {
            let now_ms = Context::now("wake".into())?.now_ms;
            herder::qlog!("mailbox wake held topic={} member={} up_to={}", id.0, id.1, due.wake.up_to);
            self.held.insert(id, now_ms.saturating_add(mailbox_cold::RECHECK_MS));
            return Ok(true);
        };
        if let Err(reason) = &outcome {
            let what = if reason == OUTCOME_UNKNOWN { "unconfirmed" } else { "failed" };
            herder::qlog!("mailbox wake {what} topic={} member={} reason={reason}", id.0, id.1);
        }
        let now_ms = Context::now("wake".into())?.now_ms;
        let outcome = outcome.as_ref().copied().map_err(|reason| reason.as_str());
        match after_delivery(pending, outcome, now_ms) {
            Step::Retry(next) => {
                self.pending.insert(id, next);
            }
            Step::Record(failed) => {
                self.pending.remove(&id);
                mailbox_wake::record(store, &due, &given, failed.as_deref(), now_ms)?;
                if let Some(follows) = &self.follows {
                    tokio::spawn(follows(due));
                }
            }
        }
        Ok(true)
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

impl Owners {
    /// The server that a session answers to, and herder's reference for it.
    async fn owner(self: Arc<Self>, address: &str, needed: Use) -> Result<(Arc<ScopedTaskServer>, String), String> {
        let session = self.resolve(address, needed).await?;
        let known = session.clone();
        let server = tokio::task::spawn_blocking(move || self.of(&known))
            .await
            .map_err(|_| "owner_lookup_failed".to_owned())?;
        Ok((server, session))
    }

    /// `session_status` of a session; nothing when it gave no answer in time.
    async fn status(self: Arc<Self>, address: String, args: Value) -> Option<Value> {
        tokio::time::timeout(OBSERVE, self.read("session_status", &address, args)).await.ok().flatten()
    }

    /// What `tool` says about a session or a workflow run, whoever knows it.
    pub async fn ask(self: Arc<Self>, tool: &'static str, about: String) -> Option<Value> {
        if tool != "workflow_status" {
            return tokio::time::timeout(OBSERVE, self.read(tool, &about, json!({}))).await.ok().flatten();
        }
        for owner in self.all() {
            let args = crate::lease_hold::run_args(&owner.instance.instance_id, &about);
            let answer = owner.server.panel_call(catalog::dispatch(tool, args).ok()?).await;
            if let Some(answer) = answer.filter(|answer| answer.is_error != Some(true)) {
                return answer.structured_content;
            }
        }
        None
    }

    /// What a reading tool says about one session.
    pub async fn read(self: Arc<Self>, tool: &str, address: &str, mut args: Value) -> Option<Value> {
        let (server, session) = self.owner(&canonical(address), Use::Read).await.ok()?;
        args["session_ref"] = json!(session);
        let request = catalog::dispatch(tool, args).ok()?;
        let answer = server.panel_call(request).await?;
        answer.structured_content.filter(|_| answer.is_error != Some(true))
    }
}

/// Starts waking through `deliver_message` of each session's owner.
pub fn spawn_waker(store: ChannelStore, owners: Owners) {
    let owners = Arc::new(owners);
    crate::lease_hold::spawn(store.clone(), owners.clone());
    crate::mailbox_said::spawn(store.clone(), owners.clone());
    let observed = owners.clone();
    let holds: Holds = Arc::new(move |session, waits| {
        let owners = observed.clone();
        Box::pin(async move {
            let status = owners.status(session, json!({})).await;
            let Ok(now) = Context::now("wake".into()) else { return false };
            let cooling = tokio::task::spawn_blocking(mailbox_cold::load).await.ok().flatten();
            mailbox_cold::stays(cooling, status.as_ref(), waits, now.now_ms)
        })
    });
    let (asked, mail) = (owners.clone(), store.clone());
    let follows: Follows = Arc::new(move |due| {
        let owners = asked.clone();
        let status = move |session: String| owners.clone().status(session, json!({"include_limit": true}));
        Box::pin(crate::mailbox_limit::relay(mail.clone(), due, status, crate::mailbox_limit::AGAIN))
    });
    let deliver = move |mut args: Value| {
        let owners = owners.clone();
        async move {
            let address = args["session_ref"].as_str().unwrap_or_default();
            let (server, session) = owners.owner(address, Use::Deliver).await?;
            args["session_ref"] = json!(session);
            let request = catalog::dispatch("deliver_message", args)
                .map_err(|_| "invalid_arguments".to_owned())?;
            let result = server
                .panel_call(request)
                .await
                .ok_or_else(|| "unsupported".to_owned())?;
            if result.is_error != Some(true) {
                return Ok(());
            }
            let value = result.structured_content.unwrap_or(Value::Null);
            let code = value["code"].as_str().unwrap_or("operation_failed");
            let why = value["reason"].as_str().map(|why| format!(": {why}")).unwrap_or_default();
            // Only a sure "nothing was sent" may be tried again with a new key.
            let unknown = value["effect"] != "none";
            Err(if unknown { OUTCOME_UNKNOWN.to_owned() } else { format!("{code}{why}") })
        }
    };
    let receipt_owners = owners.clone();
    let receipts: Receipts = Arc::new(move |address, key| {
        let owners = receipt_owners.clone();
        Box::pin(async move {
            let (server, session) = owners.owner(&address, Use::Deliver).await?;
            let request = catalog::dispatch(
                "deliver_receipt",
                json!({"session_ref": session, "request_key": key}),
            )
            .map_err(|_| "invalid_arguments".to_owned())?;
            let result = server
                .panel_call(request)
                .await
                .ok_or_else(|| "unsupported".to_owned())?;
            if result.is_error == Some(true) {
                return Err("receipt_lookup_failed".to_owned());
            }
            let value = result.structured_content.unwrap_or(Value::Null);
            match value["state"].as_str() {
                Some("confirmed") => Ok(Receipt::Confirmed),
                Some("not_found" | "absent") => Ok(Receipt::Missing),
                _ => Err("receipt_unclear".to_owned()),
            }
        })
    });
    let mail = store.clone();
    let tries: Tries = Arc::new(move |due| Box::pin(crate::mailbox_first::answered(mail.clone(), due)));
    tokio::spawn(async move {
        let mut waker = Waker::holding(holds).trying(tries).receipting(receipts).following(follows);
        for round in 0u64.. {
            let full = round.is_multiple_of(FULL_SCAN_TICKS);
            let mut outcome = waker.round(&store, full, &deliver).await;
            let tick = tokio::time::sleep(WAKE_TICK);
            tokio::pin!(tick);
            loop {
                if let Err(error) = &outcome {
                    herder::qlog!("mailbox wake round failed: {error}");
                    waker.rescan = true;
                }
                outcome = tokio::select! {
                    () = &mut tick => break,
                    settled = waker.settle(&store), if !waker.tasks.is_empty() => settled.map(drop),
                };
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_receipt_schedule_never_resends_on_one_missing_read() {
        use ReceiptAction::*;
        assert_eq!(receipt_action(119_999, 0, 0), Wait);
        assert_eq!(receipt_action(120_000, 0, 0), Check);
        assert_eq!(receipt_action(900_000, 1, 0), Check);
        assert_eq!(receipt_action(960_000, 2, 0), Resend);
        assert_eq!(receipt_action(960_000, 1, 0), Wait);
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
