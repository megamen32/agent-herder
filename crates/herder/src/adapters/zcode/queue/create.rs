//! Writer `createSession`: the create options, the native trace and the outcome of one create.
//! The decisions are pure (`options`, `trace`, `verdict`, `refusal_reason`); the Writer method
//! only sequences the RPCs inside the journal fence. A create refused before its write, or
//! refused by the server, is proven not submitted. A lost or malformed reply is UNKNOWN: its
//! journal key is closed so the lease is free again, and the create is never repeated.
use super::delivery::{DENIED, Drafts, Reply, UNKNOWN, Writer, draft, hash};
use crate::adapters::{
    ahap_dispatch::Fault,
    zcode::{
        connection::{ZcodeConnection, ZcodeConnectionError},
        create::ZcodeCreateTransport,
        create_args::{SessionRequest, rename_args, session_args, session_id, validate_request},
        create_flow::{self, CreateRequest},
        create_project::not_open_as_project,
    },
};
use crate::application::adapter_lease::{CREATE_UNKNOWN, Journal, Step};
use serde_json::{Value, json};
use std::{
    io,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::runtime::Runtime;

const INVALID: Fault = Fault {
    code: -32602,
    message: "Invalid params",
    data: None,
};
const NO_PROJECT: &str = "project.remote-project-required";
const SECRET_WORDS: [&str; 5] = ["token", "authorization", "header", "secret", "cookie"];
static CALLS: AtomicU64 = AtomicU64::new(0);

/// A create as the Writer runs it: the directory and the session name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub cwd: String,
    pub name: String,
    /// `provider/model$reasoning` the caller asks for; the owner's pin is the default.
    pub model: Option<String>,
}

/// `createSession` options the TS runner accepted (`isCreateOptions`): a name of 1..256 units,
/// an absolute cwd, no full access and mode `build`. Other keys are tolerated.
pub fn options(o: &Value) -> Option<Options> {
    let name = o["name"].as_str()?;
    let cwd = o["cwd"].as_str()?;
    (!name.trim().is_empty()
        && name.encode_utf16().count() <= 256
        && cwd.starts_with('/')
        && o.get("fullAccess").is_none_or(|v| v != true)
        && o.get("mode").is_none_or(|v| v == "build"))
    .then(|| Options {
        cwd: cwd.to_owned(),
        name: name.to_owned(),
        model: o["model"].as_str().filter(|m| !m.trim().is_empty()).map(str::to_owned),
    })
}

/// A native trace unique to one create call, UUID-shaped, from the call's entropy. Two creates
/// with one name therefore never share a trace, and their journal keys never collide.
pub fn trace(entropy: (u32, u128, u64)) -> String {
    let h = hash(json!([
        "zcode-create-trace",
        entropy.0,
        entropy.1.to_string(),
        entropy.2
    ]));
    format!(
        "{}-{}-4{}-a{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

/// What one native `createSession` reply proves.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The exact session came back with a draft proof.
    Created { session: String, proof: Value },
    /// The server refused the create with its message: nothing was created.
    Refused(String),
    /// The create may have happened: a timeout, a lost socket or a malformed reply.
    Unknown,
}

/// The outcome of one create reply. A reply without a valid draft may still follow a create, so
/// it is `Unknown`, never a refusal.
pub fn verdict(cwd: &str, reply: &Result<Value, ZcodeConnectionError>) -> Outcome {
    match reply {
        Ok(payload) => session_id(payload)
            .and_then(|sid| draft(payload, sid, cwd).map(|proof| (sid, proof)))
            .map_or(Outcome::Unknown, |(sid, proof)| Outcome::Created {
                session: sid.to_owned(),
                proof,
            }),
        Err(ZcodeConnectionError::RemoteRpcError(message)) => Outcome::Refused(message.clone()),
        Err(_) => Outcome::Unknown,
    }
}

/// A pending send in the journal refuses the create before any native write.
pub fn before_send(pending: bool) -> Option<&'static str> {
    pending.then_some("ZCode журнал ждёт исхода прошлой отправки.")
}

/// Drafts kept open in one process, each with its own connection.
const OPEN_DRAFTS: usize = 32;

/// Pure: the oldest drafts that give their place to one new draft; the session id breaks a tie.
fn oldest<'a>(entries: impl Iterator<Item = (&'a str, u64)>) -> Vec<String> {
    let mut entries: Vec<_> = entries.collect();
    let surplus = (entries.len() + 1).saturating_sub(OPEN_DRAFTS);
    entries.sort_unstable_by_key(|&(id, age)| (age, id));
    entries.into_iter().take(surplus).map(|(id, _)| id.to_owned()).collect()
}

/// What the journal settlement of one create means: bind it, prove it absent, or leave it unknown.
#[derive(Debug, Clone, PartialEq)]
pub enum Settlement {
    Bound { session: String, proof: Value },
    Absent(String),
    Unknown,
}

/// `sent` is whether the fenced send was recorded. A create the fence did not run for is absent.
pub fn settle_create(sent: bool, outcome: Option<Outcome>, cwd: &str) -> Settlement {
    match (sent, outcome) {
        (true, Some(Outcome::Created { session, proof })) => Settlement::Bound { session, proof },
        (_, Some(Outcome::Refused(message))) => Settlement::Absent(refusal_reason(cwd, &message)),
        (_, None) => Settlement::Absent("ZCode журнал изменился во время проверки.".into()),
        _ => Settlement::Unknown,
    }
}

/// The reason a create refused by the server carries. It names the directory; the server text is
/// shown only when it holds no credential or header, and it is cut to 200 characters.
pub fn refusal_reason(cwd: &str, message: &str) -> String {
    if message == NO_PROJECT {
        return not_open_as_project(cwd, "сервер ZCode требует проект");
    }
    let lower = message.to_ascii_lowercase();
    let shown: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    if shown.trim().is_empty() || SECRET_WORDS.iter().any(|word| lower.contains(word)) {
        format!("ZCode отклонил createSession для {cwd}.")
    } else {
        format!("ZCode отклонил createSession для {cwd}: {shown}.")
    }
}

/// The user-facing text of a create that was not made.
pub fn not_created(reason: &str) -> String {
    format!("{reason} Сессия не создана.")
}

/// A proven refusal: the create was not sent, and the reply says so.
pub fn not_submitted(reason: &str) -> Fault {
    Fault {
        code: DENIED.code,
        message: DENIED.message,
        data: Some(json!({
            "outcome": "not_submitted",
            "admitted": false,
            "notSubmitted": true,
            "retryable": false,
            "reason": reason,
        })),
    }
}

/// UNKNOWN create: the journal key is closed, and the caller must not repeat the create.
fn unknown(reason: &str) -> Fault {
    Fault {
        data: Some(json!({"outcome": "unknown", "retryable": false, "reason": reason})),
        ..UNKNOWN
    }
}

fn entropy() -> (u32, u128, u64) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    (
        std::process::id(),
        nanos,
        CALLS.fetch_add(1, Ordering::Relaxed),
    )
}

impl Writer<'_> {
    /// One create, fenced in the journal under its own `create:` key.
    pub(super) fn create(
        &self,
        rt: &Runtime,
        drafts: &mut Drafts,
        j: &Journal,
        o: &Value,
    ) -> Reply {
        let opts = options(o).ok_or(INVALID)?;
        if let Some(reason) = before_send(j.pending.is_some()) {
            return Err(not_submitted(&not_created(reason)));
        }
        let creation = entropy();
        let trace = trace(creation);
        let key = format!("create:{trace}");
        let refusal = |reason: &str| not_submitted(&not_created(reason));
        validate_request(&opts.cwd, &trace, &opts.name, "")
            .map_err(|reason| refusal(&format!("Запрос создания некорректен ({reason}).")))?;
        let mut conn = rt
            .block_on(ZcodeConnection::open(self.instance.clone()))
            .map_err(|_| refusal(&format!("ZCode instance недоступен для {}.", opts.cwd)))?;
        rt.block_on(conn.initialize(&opts.cwd))
            .map_err(|_| refusal(&format!("ZCode не инициализировал {}.", opts.cwd)))?;
        let request = CreateRequest {
            workspace_path: &opts.cwd,
            request_key: &trace,
            title: &opts.name,
            specification: "",
            pin: opts.model.as_deref().or(self.pin),
        };
        let prepared = rt
            .block_on(create_flow::prepare(&request, &mut conn))
            .map_err(|reason| refusal(&reason))?;
        let args = session_args(&SessionRequest {
            workspace: &opts.cwd,
            request_key: &trace,
            title: &opts.name,
            project_root: &prepared.project.root,
            project_id: &prepared.project.id,
            mcp_servers: &prepared.mcp_servers,
            model: prepared.model.as_ref(),
        });
        let mut settled = None;
        let fenced = self.lease.send(j, &trace, &key, || {
            let outcome = verdict(&opts.cwd, &rt.block_on(conn.create_session(args.clone())));
            let receipt = match &outcome {
                Outcome::Created { session, .. } => Ok(session.clone()),
                _ => Err(io::Error::other("create")),
            };
            settled = Some(outcome);
            receipt
        });
        match (settle_create(fenced.is_ok(), settled, &opts.cwd), fenced) {
            (Settlement::Bound { session, proof }, Ok(journal)) => {
                self.bind(rt, &mut conn, &journal, &session, &trace, &opts)?;
                // Only a session that exists takes a place: a create that failed drops no draft.
                for id in oldest(drafts.iter().map(|(id, (_, _, _, age))| (id.as_str(), *age))) {
                    drafts.remove(&id);
                }
                drafts.insert(session.clone(), (conn, proof, opts.cwd.clone(), creation.2));
                Ok(
                    json!({"id": session, "harness": "zcode", "hostId": self.instance.reference.node.0,
                    "cwd": opts.cwd, "status": "idle", "needsPermission": false, "title": opts.name,
                    "lastActivity": chrono::Utc::now().to_rfc3339()}),
                )
            }
            (Settlement::Absent(reason), _) => {
                self.settle(&key, |input| Step::ConfirmedAbsent { input });
                Err(not_submitted(&not_created(&reason)))
            }
            _ => {
                let closed = self.settle(&key, |input| Step::Closed {
                    input,
                    receipt: CREATE_UNKNOWN.into(),
                });
                Err(unknown(&if closed {
                    format!(
                        "ZCode не подтвердил создание в {}: повтор запрещён.",
                        opts.cwd
                    )
                } else {
                    format!(
                        "ZCode не подтвердил создание в {}, отметку снять не удалось: повтор запрещён.",
                        opts.cwd
                    )
                }))
            }
        }
    }

    /// Binds the confirmed native session to its trace, then renames it (best effort: a failed
    /// rename keeps the confirmed create, and the create is never repeated).
    fn bind(
        &self,
        rt: &Runtime,
        conn: &mut ZcodeConnection,
        journal: &Journal,
        session: &str,
        trace: &str,
        opts: &Options,
    ) -> Result<(), Fault> {
        self.lease
            .lifecycle(journal, || {
                Ok(Step::Bind {
                    native: session.to_owned(),
                    aliases: vec![trace.to_owned()],
                })
            })
            .map_err(|_| {
                unknown("ZCode создал сессию, но привязка не записана: повтор запрещён.")
            })?;
        let _ = rt.block_on(conn.call(
            "zcode-task",
            "renameTask",
            json!([rename_args(&opts.cwd, session, &opts.name)]),
        ));
        Ok(())
    }

    /// Settles this create's own key, when the journal still holds it. Returns whether the
    /// journal no longer holds the key as pending.
    fn settle(&self, key: &str, step: impl FnOnce(String) -> Step) -> bool {
        let Ok(journal) = self.lease.load() else {
            return false;
        };
        if journal.pending.as_deref() != Some(key) {
            return true;
        }
        self.lease
            .reconcile(&journal, || Ok(step(key.to_owned())))
            .is_ok()
    }
}

#[cfg(test)]
#[path = "create_tests.rs"]
mod tests;
