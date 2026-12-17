//! Deferred inbox policy. All timestamps and durations are milliseconds.
use crate::domain::adapter::{RequestKey, SessionActivity};
use std::collections::HashMap;
mod active;
pub use active::*;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeferredMessage {
    pub id: String,
    pub session_id: String,
    pub harness: Option<String>,
    pub message: String,
    pub created_at: u64,
    pub task_options: Option<serde_json::Map<String, serde_json::Value>>,
    pub state: State,
}

impl DeferredMessage {
    pub fn input_id(&self) -> RequestKey {
        RequestKey(format!("deferred-{}", self.id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum State {
    Pending,
    RetryAt(u64),
    Sending,
    Unknown,
    Admitted,
}

pub struct SessionState<'a> {
    pub session_id: &'a str,
    pub harness: &'a str,
    pub enabled: bool,
    pub activity: SessionActivity,
    pub needs_input: bool,
    pub needs_permission: bool,
    pub held: bool,
    pub last_activity: Option<u64>,
    pub idle_grace: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Deliver,
    Wait,
    RetryAt(u64),
    Drop,
    Unknown,
}

pub fn decide(now: u64, m: &DeferredMessage, s: &SessionState<'_>) -> Decision {
    match m.state {
        State::Sending | State::Unknown => return Decision::Unknown,
        State::Admitted => return Decision::Drop,
        State::RetryAt(at) if now < at => return Decision::RetryAt(at),
        _ => {}
    }
    if !s.enabled
        || m.harness.as_deref() != Some(s.harness)
        || m.session_id != s.session_id
        || s.activity != SessionActivity::Idle
        || s.needs_input
        || s.needs_permission
        || s.held
        || s.last_activity
            .is_some_and(|last| now.checked_sub(last).is_none_or(|age| age < s.idle_grace))
    {
        Decision::Wait
    } else {
        Decision::Deliver
    }
}

pub enum Receipt {
    /// ok or admitted; not necessarily observed in a native turn yet.
    Admitted,
    /// Positive proof of non-admission, never just a missing receipt.
    Refused {
        retry_at: u64,
    },
    Unknown,
}

pub enum Event {
    Claim,
    Receipt(Receipt),
}

/// Claim only after Deliver. Receipts must match the persisted attempt revision.
pub fn transition(state: State, event: Event) -> Option<State> {
    match (state, event) {
        (State::Pending | State::RetryAt(_), Event::Claim) => Some(State::Sending),
        (State::Sending | State::Unknown, Event::Receipt(receipt)) => Some(match receipt {
            Receipt::Admitted => State::Admitted,
            Receipt::Unknown => State::Unknown,
            Receipt::Refused { retry_at } => State::RetryAt(retry_at),
        }),
        _ => None,
    }
}

#[derive(Default, Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Inbox {
    pub messages: Vec<DeferredMessage>,
    pub active: Vec<ActiveTurn>,
}

impl Inbox {
    /// TS add compares session and exact text only, even across harness tags.
    pub fn add(&mut self, m: DeferredMessage) -> String {
        if let Some(old) = self.messages.iter().find(|old| {
            old.session_id == m.session_id
                && old.message == m.message
                && old.state != State::Admitted
        }) {
            return old.id.clone();
        }
        let id = m.id.clone();
        self.messages.push(m);
        id
    }

    pub fn take(&mut self, session: &str, now: u64) -> Vec<DeferredMessage> {
        self.messages
            .extract_if(.., |m| m.session_id == session && available(m.state, now))
            .collect()
    }

    /// Pass only configured adapters with session lookup. Group before observing sessions.
    pub fn groups(&self, now: u64, enabled: &[&str], budget: usize) -> Vec<Vec<&DeferredMessage>> {
        let mut indices = HashMap::new();
        let mut groups: Vec<Vec<&DeferredMessage>> = Vec::new();
        for m in &self.messages {
            let Some(h) = m.harness.as_deref().filter(|h| enabled.contains(h)) else {
                continue;
            };
            if !available(m.state, now) {
                continue;
            }
            let key = (h, &m.session_id);
            if groups.len() == budget && !indices.contains_key(&key) {
                continue;
            }
            let i = *indices.entry(key).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[i].push(m);
        }
        for group in &mut groups {
            group.sort_by_key(|m| m.created_at);
        }
        groups
    }

    /// Preview only. Revalidate the revision before claiming the returned IDs.
    pub fn with_deferred(&self, session: &str, now: u64, text: &str) -> (String, Vec<String>) {
        let mut ids = Vec::new();
        let mut prefix = String::from("<agent-herder-deferred>");
        for m in &self.messages {
            if m.session_id == session && available(m.state, now) {
                prefix.push_str(&format!("\n- id={} :: {}", m.id, m.message));
                ids.push(m.id.clone());
            }
        }
        if ids.is_empty() {
            (text.into(), ids)
        } else {
            (format!("{prefix}\n</agent-herder-deferred>\n\n{text}"), ids)
        }
    }
}

fn available(state: State, now: u64) -> bool {
    state == State::Pending || matches!(state,State::RetryAt(at) if at <= now)
}

pub fn busy_writer(harness: &str, error: &str) -> bool {
    crate::adapters::ahap_dispatch::manifest::caps(harness).exclusive_writer
        && error
            .to_ascii_lowercase()
            .contains("already has an active writer")
}

pub fn render(messages: &[DeferredMessage]) -> Option<String> {
    if messages.is_empty() {
        return None;
    }
    let mut text = String::from(
        "<agent-herder-inbox>\nНовые сообщения от агентов. Учти стабильный ID: повтор уже обработанного ID не запускает действие снова. Ответ только для решения, ошибки или результата; без ACK.",
    );
    for m in messages {
        text.push_str(&format!("\n- id={} :: {}", m.id, m.message));
    }
    Some(text + "\n</agent-herder-inbox>")
}

/// One ordered snapshot per authority, including all harnesses (global active budget).
pub trait Storage {
    type Error;
    fn load(&self) -> Result<(u64, Inbox), Self::Error>;
    /// Atomically persist the entire change and bump revision. False means reload.
    fn compare_exchange(&self, revision: u64, next: &Inbox) -> Result<bool, Self::Error>;
}

/// Bind to the existing scoped intent journal. Transport uncertainty is Unknown.
pub trait Delivery {
    /// Queue with automation origin, preserving options and overriding inputId with input_id().
    fn send(&self, claimed: &DeferredMessage) -> impl Future<Output = Receipt> + Send;
    /// Read only: never prepare, resume or resubmit.
    fn reconcile(&self, claimed: &DeferredMessage) -> impl Future<Output = Receipt> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parked(id: &str, text: &str) -> DeferredMessage {
        DeferredMessage {
            id: id.into(),
            session_id: "a".into(),
            harness: Some("codex".into()),
            message: text.into(),
            created_at: 0,
            task_options: None,
            state: State::Pending,
        }
    }

    fn idle() -> SessionState<'static> {
        SessionState {
            session_id: "a",
            harness: "codex",
            enabled: true,
            activity: SessionActivity::Idle,
            needs_input: false,
            needs_permission: false,
            held: false,
            last_activity: Some(0),
            idle_grace: 60_000,
        }
    }

    // tests/deferred-delivery-sweeper.test.ts: idle, busy, permission, fresh and legacy parks.
    #[test]
    fn only_matching_idle_sessions_are_swept() {
        let mut m = parked("1", "report");
        for s in [
            SessionState {
                activity: SessionActivity::Busy {
                    turn_id: "t".into(),
                },
                ..idle()
            },
            SessionState {
                activity: SessionActivity::Unknown,
                ..idle()
            },
            SessionState {
                needs_input: true,
                ..idle()
            },
            SessionState {
                needs_permission: true,
                ..idle()
            },
            SessionState {
                held: true,
                ..idle()
            },
            SessionState {
                enabled: false,
                ..idle()
            },
            SessionState {
                session_id: "b",
                ..idle()
            },
            SessionState {
                harness: "opencode",
                ..idle()
            },
            SessionState {
                last_activity: Some(1),
                ..idle()
            },
        ] {
            assert_eq!(decide(60_000, &m, &s), Decision::Wait);
        }
        assert_eq!(
            decide(
                0,
                &m,
                &SessionState {
                    last_activity: None,
                    ..idle()
                }
            ),
            Decision::Deliver
        );
        m.harness = None;
        assert_eq!(decide(60_000, &m, &idle()), Decision::Wait);
    }

    #[test]
    fn restart_cannot_replay_an_unknown_or_admitted_mutation() {
        let mut m = parked("1", "report");
        m.state = transition(State::Sending, Event::Receipt(Receipt::Unknown)).unwrap();
        assert_eq!(decide(u64::MAX, &m, &idle()), Decision::Unknown);
        assert_eq!(transition(m.state, Event::Claim), None);
        m.state = transition(m.state, Event::Receipt(Receipt::Admitted)).unwrap();
        assert_eq!(decide(u64::MAX, &m, &idle()), Decision::Drop);
        assert_eq!(transition(m.state, Event::Claim), None);
        assert_eq!(
            transition(m.state, Event::Receipt(Receipt::Refused { retry_at: 0 })),
            None
        );
    }

    // tests/deferred-messages.test.ts: consume only the target, in insertion order.
    #[test]
    fn duplicates_keep_the_first_id_and_take_is_scoped() {
        let mut q = Inbox::default();
        assert_eq!(q.add(parked("1", "one")), "1");
        let mut duplicate = parked("2", "one");
        duplicate.harness = Some("opencode".into());
        assert_eq!(q.add(duplicate), "1");
        q.add(parked("3", "two"));
        q.add(DeferredMessage {
            session_id: "b".into(),
            ..parked("4", "one")
        });
        let taken = q.take("a", 0);
        assert_eq!(taken, vec![parked("1", "one"), parked("3", "two")]);
        assert!(q.take("a", 0).is_empty());
        assert_eq!(q.messages[0].id, "4");
        assert!(render(&taken).unwrap().contains("<agent-herder-inbox>\n"));
        assert_eq!(render(&[]), None);
    }

    #[test]
    fn only_native_codex_writer_collisions_park() {
        assert!(busy_writer("codex", "Thread already has an ACTIVE writer"));
        assert!(!busy_writer("zcode", "already has an active writer"));
        assert!(!busy_writer("codex", "network failed"));
    }

    #[test]
    fn eligible_groups_spend_budget_in_first_seen_order_then_sort_by_creation() {
        let q = Inbox {
            messages: vec![
                DeferredMessage {
                    harness: None,
                    ..parked("legacy", "l")
                },
                DeferredMessage {
                    harness: Some("zcode".into()),
                    ..parked("unsupported", "u")
                },
                DeferredMessage {
                    created_at: 10,
                    ..parked("later", "x")
                },
                DeferredMessage {
                    harness: Some("opencode".into()),
                    ..parked("other", "y")
                },
                parked("first", "z"),
            ],
            ..Inbox::default()
        };
        let enabled = &["codex", "opencode"];
        assert!(q.groups(10, enabled, 0).is_empty());
        assert_eq!(
            q.groups(10, enabled, 1),
            vec![vec![&q.messages[4], &q.messages[2]]]
        );
        assert_eq!(q.groups(10, enabled, 2)[1][0].id, "other");
    }

    #[test]
    fn all_consumers_skip_unresolved_and_not_yet_due_messages() {
        let mut q = Inbox::default();
        for (id, state) in [
            ("a", State::Sending),
            ("b", State::Unknown),
            ("c", State::RetryAt(10)),
            ("d", State::Admitted),
        ] {
            q.add(DeferredMessage {
                state,
                ..parked(id, id)
            });
        }
        assert_eq!(q.with_deferred("a", 9, "next"), ("next".into(), vec![]));
        assert!(q.groups(9, &["codex"], 1).is_empty());
        assert_eq!(
            q.with_deferred("a", 10, "next"),
            (
                "<agent-herder-deferred>\n- id=c :: c\n</agent-herder-deferred>\n\nnext".into(),
                vec!["c".into()]
            )
        );
        assert_eq!(q.take("a", 10).len(), 1);
        assert_eq!(q.add(parked("new", "b")), "b");
        assert_eq!(
            transition(State::RetryAt(10), Event::Claim),
            Some(State::Sending)
        );
    }

    #[test]
    fn refused_retries_at_boundary_but_interrupted_send_needs_readback() {
        let mut m = parked("1", "hello");
        let s = idle();
        assert_eq!(decide(60_000, &m, &s), Decision::Deliver);
        m.state = transition(m.state, Event::Claim).unwrap();
        assert_eq!(decide(90_000, &m, &s), Decision::Unknown);
        m.state = transition(
            m.state,
            Event::Receipt(Receipt::Refused { retry_at: 90_000 }),
        )
        .unwrap();
        assert_eq!(decide(89_999, &m, &s), Decision::RetryAt(90_000));
        assert_eq!(decide(90_000, &m, &s), Decision::Deliver);
        assert_eq!(m.input_id().0, "deferred-1");
    }
}
