//! Owner notices in herder-http: the channel-agnostic core of
//! `herder::application::owner_notices` fed with what the panel already reads
//! (the question inbox and the session listing), kept on disk, read by the
//! page «Вопросы» and rung by the channels (Web Push first). See
//! docs/owner-notices.md.
use super::{actions::labels, Panel};
use herder::application::{
    owner_notices::{
        finished::{owner_session_finished, notice_id, Extra, Finished, SessionView},
        model::{Kind, Notice, Settings, State},
        ring::{question_ring, Ring},
        store::Store,
    },
    started_by::chosen,
};
use futures_util::{StreamExt, stream};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

mod continuation;
mod guard;
pub(crate) mod routes;
pub(crate) mod views;

pub(crate) const SETTINGS_FILE: &str = "owner-notices-settings.json";
pub(crate) const NOTICES_FILE: &str = "owner-notices.json";

pub(crate) struct Notices {
    pub store: Mutex<Store>,
    dir: PathBuf,
    /// Turns that ended before this never give a notice.
    pub started_at: i64,
    /// Summary and options from the thread «Подсказывать, как продолжить
    /// сессию», by session token, until its notice goes out.
    extras: Mutex<BTreeMap<String, Extra>>,
    /// Question id -> its source, from the last looks: a question gone from a
    /// source that answered is answered; one of a failed source is not.
    origins: Mutex<BTreeMap<String, String>>,
    /// The session rows of the last listing and when it was read.
    rows: Mutex<Option<(i64, std::sync::Arc<Vec<Value>>)>>,
}

/// The listing asks every harness for its sessions, so a look reuses rows
/// younger than this; only a question not seen before asks at once.
const ROWS_SECONDS: i64 = 60;
pub(crate) const ENDED: &str = "Сессия закончила работу.";

fn rows_young(read_at: Option<i64>, now: i64, new_question: bool) -> bool {
    !new_question && read_at.is_some_and(|at| (0..ROWS_SECONDS).contains(&(now - at)))
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where notices live: `AGENT_HERDER_OWNER_NOTICES_DIR`, else beside the
/// Web Push keys.
pub(crate) fn configured_dir() -> Option<PathBuf> {
    std::env::var_os("AGENT_HERDER_OWNER_NOTICES_DIR")
        .or_else(|| std::env::var_os("AGENT_HERDER_WEB_PUSH_DIR"))
        .map(PathBuf::from)
}

fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(tmp, path)
}

impl Notices {
    pub fn open(dir: PathBuf, started_at: i64) -> io::Result<Self> {
        let store = Store::open(dir.join(NOTICES_FILE))?;
        Ok(Self {
            store: Mutex::new(store),
            dir,
            started_at,
            extras: Mutex::default(),
            origins: Mutex::default(),
            rows: Mutex::default(),
        })
    }
    /// Read on every look: a change needs no restart.
    pub fn settings(&self) -> Settings {
        fs::read_to_string(self.dir.join(SETTINGS_FILE))
            .map(|t| Settings::parse(&t))
            .unwrap_or_default()
    }
    pub fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(settings).map_err(io::Error::other)?;
        write_whole(&self.dir.join(SETTINGS_FILE), &bytes)
    }
    fn has_new_question(&self, inbox: &Value) -> bool {
        let store = lock(&self.store);
        inbox["questions"].as_array().into_iter().flatten().any(|q| {
            q["status"] == "pending"
                && !store.data().silenced.contains(&views::question_token(q))
                && q["id"].as_str().is_some_and(|id| store.notice(id).is_none())
        })
    }
    pub async fn rows(&self, panel: &Panel, inbox: &Value, now: i64) -> std::sync::Arc<Vec<Value>> {
        let new_question = self.has_new_question(inbox);
        let kept = lock(&self.rows).clone();
        if let Some((_, rows)) = kept.filter(|(at, _)| rows_young(Some(*at), now, new_question)) {
            return rows;
        }
        let rows = std::sync::Arc::new(sessions(panel).await);
        *lock(&self.rows) = Some((now, rows.clone()));
        rows
    }
    /// Most listings carry no last answer: ask the session itself, once, for
    /// a new end (including one that only appears on the page).
    pub async fn complete_texts(&self, panel: &Panel) {
        let bare: Vec<(String, String)> = lock(&self.store)
            .data()
            .notices
            .iter()
            .filter(|n| n.kind == Kind::Finished && n.state == State::Open && n.text.is_empty())
            .map(|n| (n.id.clone(), n.session.clone()))
            .collect();
        for (id, session) in bare {
            let read = tokio::time::timeout(std::time::Duration::from_secs(10), last_answer(panel, &session));
            let text = read.await.ok().flatten().unwrap_or_else(|| ENDED.to_owned());
            let _ = lock(&self.store).set_text(&id, text);
        }
    }
    pub fn set_extra(&self, session: String, extra: Extra) {
        lock(&self.extras).insert(session, extra);
    }

    pub async fn look_live(&self, panel: &Panel, inbox: &Value, now: i64) {
        let rows = self.rows(panel, inbox, now).await;
        self.look_observed(panel, inbox, &rows, &|_| Some(now), now).await;
    }

    pub(super) async fn look_observed(
        &self,
        panel: &Panel,
        inbox: &Value,
        rows: &[Value],
        first_seen: &(dyn Fn(&str) -> Option<i64> + Sync),
        now: i64,
    ) {
        self.look_questions(inbox, rows, first_seen, now);
        let candidates = self.finish_candidates(inbox, rows, now);
        if candidates.is_empty() {
            let _ = lock(&self.store).prune(now);
            return;
        }
        let activity: BTreeMap<_, _> = rows.iter().filter_map(|row| {
            Some((views::row_token(row)?, views::seconds(&row["lastActivity"])))
        }).collect();
        let activity = &activity;
        let mut verified = stream::iter(candidates).map(|notice| async move {
            let at = activity.get(&notice.session).copied().flatten();
            (!guard::blocks(panel, &notice.session, at).await).then_some(notice)
        }).buffer_unordered(8);
        while let Some(notice) = verified.next().await {
            if let Some(notice) = notice {
                self.publish_finish(notice);
            }
        }
        let _ = lock(&self.store).prune(now);
    }

    fn finish_candidates(&self, inbox: &Value, rows: &[Value], now: i64) -> Vec<Notice> {
        let settings = self.settings();
        let asking: Vec<String> = pending_rows(inbox).map(views::question_token).collect();
        let store = lock(&self.store);
        let extras = lock(&self.extras);
        views::session_views(rows, &asking).iter().filter_map(|view| {
            if store.data().silenced.contains(&view.session) { return None; }
            let Finished::Notice(notice) = owner_session_finished(
                view, &settings, self.started_at, extras.get(&view.session), now,
            ) else { return None };
            (!known_finish(&store, view, &notice)).then_some(notice)
        }).collect()
    }

    fn publish_finish(&self, notice: Notice) {
        let mut store = lock(&self.store);
        // «Не моя» may have been pressed while the checks were in flight.
        if !store.data().silenced.contains(&notice.session) && store.publish(notice.clone()).unwrap_or(false) {
            lock(&self.extras).remove(&notice.session);
        }
    }

    #[cfg(test)]
    pub fn look(&self, inbox: &Value, sessions: &[Value], first_seen: &(dyn Fn(&str) -> Option<i64> + Sync), now: i64) {
        self.look_questions(inbox, sessions, first_seen, now);
        for notice in self.finish_candidates(inbox, sessions, now) {
            self.publish_finish(notice);
        }
        let _ = lock(&self.store).prune(now);
    }

    /// One look. `inbox` is the question snapshot, `sessions` the listing
    /// rows (with the owner's choices applied), `first_seen` the first sighting
    /// of a question id (`Some(0)`: it waited before anyone listened, it only
    /// stands on the page; `None`: not decided yet, look again).
    fn look_questions(
        &self,
        inbox: &Value,
        sessions: &[Value],
        first_seen: &(dyn Fn(&str) -> Option<i64> + Sync),
        now: i64,
    ) {
        let settings = self.settings();
        let failed: BTreeSet<String> = inbox["failed_sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let pending: Vec<&Value> = pending_rows(inbox).collect();
        let mut store = lock(&self.store);
        let silenced = store.data().silenced.clone();
        let mut present = BTreeSet::new();
        let mut origins = lock(&self.origins);
        for q in &pending {
            let Some(id) = q["id"].as_str() else { continue };
            present.insert(id.to_owned());
            if let Some(origin) = q["origin"].as_str() {
                origins.insert(id.to_owned(), origin.to_owned());
            }
            if store.notice(id).is_some() {
                continue;
            }
            let Some(seen) = first_seen(id) else { continue };
            let token = views::question_token(q);
            let asked_at = views::seconds(&q["asked_at"]).unwrap_or(if seen > 0 { seen } else { now });
            let facts = views::question_facts(q, sessions, silenced.contains(&token), asked_at);
            let ring = if seen == 0 { Ring::Never } else { question_ring(&facts, &settings) };
            if let Some(notice) = views::question_notice(q, sessions, &facts, ring) {
                let _ = store.publish(notice);
            }
        }
        let gone: Vec<String> = store
            .data()
            .notices
            .iter()
            .filter(|n| n.kind == Kind::Question && n.state == State::Open && !present.contains(&n.id))
            .filter(|n| failed.is_empty() || origins.get(&n.id).is_some_and(|o| !failed.contains(o)))
            .map(|n| n.id.clone())
            .collect();
        for id in gone {
            let _ = store.settle(&id, State::Answered);
            origins.remove(&id);
        }
    }
}

fn pending_rows(inbox: &Value) -> impl Iterator<Item = &Value> {
    inbox["questions"].as_array().into_iter().flatten().filter(|q| q["status"] == "pending")
}

fn known_finish(store: &Store, view: &SessionView, notice: &Notice) -> bool {
    // Older releases used epoch seconds as the turn key even when the
    // listing already carried a native turn ID.
    store.notice(&notice.id).is_some()
        || view.last_end.as_ref().is_some_and(|end|
            store.notice(&notice_id(&view.session, &end.ended_at.to_string())).is_some())
}

async fn last_answer(panel: &Panel, session: &str) -> Option<String> {
    let (host, harness, id) = views::session_target(session)?;
    let (panel, target) = panel.target(&harness, Some(host.as_str()), &id).await.ok()?;
    let reply = panel.call("session_last_assistant", json!({"session_ref":target["session_ref"]})).await.ok()?;
    views::answer_line(&reply)
}

/// The listing rows with the owner's «Моя» / «Не моя» applied, as the
/// session list shows them.
pub(crate) async fn sessions(panel: &Panel) -> Vec<Value> {
    let mut rows = panel.listing().await.rows.clone();
    let key = |r: &Value| {
        labels::address_key(
            r["hostId"].as_str().unwrap_or(""),
            r["harness"].as_str().unwrap_or(""),
            r["id"].as_str().unwrap_or(""),
        )
    };
    let keys: Vec<String> = rows.iter().map(key).collect();
    let choices = match labels::default_directory() {
        Some(dir) => tokio::task::spawn_blocking(move || labels::choices(&dir, &keys))
            .await
            .unwrap_or_default(),
        None => Default::default(),
    };
    for row in &mut rows {
        if let Some(answer) = choices.get(&key(row)).copied().and_then(chosen) {
            row["startedBy"] = json!(answer);
        }
    }
    rows
}

/// A look without a channel (no device yet, or no Web Push): the page still
/// gets both kinds. A question first seen now is new.
pub(crate) async fn look_only(panel: &Panel, notices: &Notices) {
    let Ok(Ok(inbox)) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::human_questions::pending(panel),
    )
    .await
    else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    notices.look_live(panel, &inbox, now).await;
    notices.complete_texts(panel).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, status: &str, by: &str, at: &str) -> Value {
        json!({"id":id,"hostId":"h","harness":"codex","status":status,"title":"Release review",
            "cwd":"/w/agent-herder","lastActivity":at,"lastMessage":"Merged the PR.","startedBy":{"by":by,"reason":"x"}})
    }
    fn question(id: &str, native: &str) -> Value {
        json!({"id":id,"origin":"codex:h:i","source":"codex","status":"pending","title":"Release?",
            "asked_at":"2026-12-29T07:00:00Z","session":{"hostId":"h","harness":"codex","nativeSessionId":native}})
    }
    fn inbox(rows: &[Value]) -> Value {
        json!({"questions":rows,"failed_sources":[],"sources":["codex:h:i"]})
    }
    const T: i64 = 1_798_527_600; // 2026-12-29T07:00:00Z

    #[test]
    fn a_look_publishes_once_settles_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Notices::open(dir.path().to_path_buf(), T - 3600).unwrap();
        let notices = open();
        let sessions = vec![session("p", "idle", "owner", "2026-12-29T07:00:00Z"), session("a", "idle", "agent", "2026-12-29T07:00:00Z")];
        let seen = |_: &str| Some(T);
        // The owner's question rings at once; the session's end waits for quiet.
        notices.look(&inbox(&[question("q-owner", "p")]), &sessions, &seen, T + 10);
        let data = lock(&notices.store).data().clone();
        assert_eq!(data.notices.len(), 1);
        assert_eq!(data.notices[0].ring_at, Some(T));
        // Answered: gone from a source that answered. Then quiet for 3 minutes.
        notices.look(&inbox(&[]), &sessions, &seen, T + 200);
        let data = lock(&notices.store).data().clone();
        assert_eq!(data.notices[0].state, State::Answered);
        let ends: Vec<_> = data.notices.iter().filter(|n| n.kind == Kind::Finished).collect();
        assert_eq!(ends.len(), 1, "one end for the owner's session, none for the agent's");
        assert_eq!(ends[0].text, "Merged the PR.");
        drop(notices);
        // A restart repeats nothing.
        let notices = open();
        let mut with_native_turn = sessions.clone();
        with_native_turn[0]["meta"]["nativeLastTurn"] = json!({"turnId":"same-turn","status":"completed"});
        notices.look(&inbox(&[]), &with_native_turn, &seen, T + 400);
        assert_eq!(lock(&notices.store).data().notices.len(), 2,
            "a newly available native turn ID does not repeat the timestamp-keyed notice");
    }

    #[test]
    fn rows_young_table() {
        for (read_at, now, new_question, want) in [
            (None, T, false, false),
            (Some(T), T + 20, false, true),
            (Some(T), T + 20, true, false),
            (Some(T), T + ROWS_SECONDS, false, false),
            (Some(T), T - 5, false, false),
        ] {
            assert_eq!(rows_young(read_at, now, new_question), want, "{read_at:?} {now} {new_question}");
        }
    }

    #[test]
    fn settings_are_read_on_every_look_and_a_failed_source_keeps_its_question() {
        let dir = tempfile::tempdir().unwrap();
        let notices = Notices::open(dir.path().to_path_buf(), 0).unwrap();
        notices.save_settings(&Settings { questions: false, ..Settings::default() }).unwrap();
        notices.look(&inbox(&[question("q1", "zz")]), &[], &|_| Some(T), T);
        assert_eq!(lock(&notices.store).data().notices[0].ring_at, None, "questions off: stands on the page");
        let failed = json!({"questions":[],"failed_sources":["codex:h:i"]});
        notices.look(&failed, &[], &|_| Some(T), T + 20);
        assert_eq!(lock(&notices.store).data().notices[0].state, State::Open);
        fs::write(dir.path().join(SETTINGS_FILE), "{broken").unwrap();
        assert_eq!(notices.settings(), Settings::default());
    }
}
