//! A chat that herder opened itself leaves the owner's ChatGPT list when it is archived in herder: before 29.12 only
//! herder's own row was hidden, and every short question to the free model stayed in the sidebar for good.
//!
//! `session_archive` only writes the wish down (one empty file per chat, its name is the state). The runner asks the site
//! between two calls, one chat at a time, newest first; a chat that is continued comes back before the message is sent.
//! Chats of the owner that herder did not open are never touched.
use super::{Config, Page, Provider, RpcError, SessionId, Sessions};
use super::super::tab_open;
use crate::adapters::chatgpt::{cooldown_remaining, diag_emit};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::{Path, PathBuf}, sync::Mutex, time::{Duration, SystemTime}};

/// Between two chats: the site answers a burst of our requests with 429.
const EVERY_MS: u64 = 15_000;
/// After a 429, twice as long each time in a row.
const LIMITED_MS: u64 = 600_000;
const MAX_DOUBLINGS: u32 = 4;
/// A chat the site refuses this often is left alone until the runner starts again.
const TRIES: u32 = 3;
const BUDGET: Duration = Duration::from_secs(12);

const SCRIPT: &str = r#"async ({id, scope, archived}) => {
    if (location.origin !== 'https://chatgpt.com') return {state:'refused', status:0};
    const options = {credentials:'same-origin', redirect:'error', cache:'no-store', signal:AbortSignal.timeout(8000)};
    const refused = r => r.status === 429 ? {state:'limited', status:429} : {state:'refused', status:r.status};
    const asked = await fetch('/api/auth/session', options);
    if (!asked.ok) return refused(asked);
    const {accessToken, account, user} = await asked.json();
    if (!accessToken || !account?.id) return {state:'refused', status:0};
    const hash = async value => Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',
        new TextEncoder().encode(value))), b => b.toString(16).padStart(2, '0')).join('');
    if (await hash(account.id) !== scope && await hash(JSON.stringify(
        {provider:'chatgpt', user_id:user?.id, account_id:account.id})) !== scope) return {state:'refused', status:0};
    const response = await fetch('/backend-api/conversation/' + encodeURIComponent(id), {...options, method:'PATCH',
        headers:{authorization:'Bearer ' + accessToken, 'chatgpt-account-id':account.id, 'content-type':'application/json'},
        body:JSON.stringify({is_archived:archived})});
    if (response.status === 404) return {state:'done', status:404};
    if (!response.ok) return refused(response);
    // A page that was loaded while the chat was archived has no message box.
    if (!archived && location.pathname === '/c/' + id && !document.querySelector('#prompt-textarea')) setTimeout(() => location.reload(), 50);
    return {state:'done', status:response.status};
}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State { Wanted, Done, Back }

impl State {
    const ALL: [Self; 3] = [Self::Wanted, Self::Done, Self::Back];
    fn prefix(self) -> &'static str {
        match self { Self::Wanted => "wanted-", Self::Done => "done-", Self::Back => "back-" }
    }
}

/// Pure: what is noted of a chat after herder archived (or unarchived) it.
fn asked(known: Option<State>, archive: bool) -> Option<State> {
    match (archive, known) {
        (true, Some(State::Done | State::Back)) => Some(State::Done),
        (true, _) => Some(State::Wanted),
        (false, Some(State::Done | State::Back)) => Some(State::Back),
        (false, _) => None,
    }
}

struct Note { state: State, chat: String, at: SystemTime }

fn parsed(name: &str) -> Option<(State, &str)> {
    State::ALL.into_iter().find_map(|state| Some((state, name.strip_prefix(state.prefix())?)))
}

/// Pure: the next chat to ask the site for: one that has to come back first, then the newest one to archive.
fn next(notes: Vec<Note>, failed: &HashMap<String, u32>) -> Option<(String, bool)> {
    let due = notes.into_iter().filter(|note| note.state != State::Done && failed.get(&note.chat).is_none_or(|n| *n < TRIES));
    due.max_by_key(|note| (note.state == State::Back, note.at)).map(|note| (note.chat, note.state == State::Wanted))
}

#[derive(Debug, PartialEq, Eq)]
enum Answer { Done, Limited, Refused(u64) }

fn answer(said: &Value) -> Answer {
    match said["state"].as_str() {
        Some("done") => Answer::Done,
        Some("limited") => Answer::Limited,
        _ => Answer::Refused(said["status"].as_u64().unwrap_or(0)),
    }
}

/// Pure: how long the site is left alone after `limits` answers with 429 in a row.
fn pause_ms(limits: u32) -> u64 {
    if limits == 0 { EVERY_MS } else { LIMITED_MS << (limits - 1).min(MAX_DOUBLINGS) }
}

fn dir(config: &Config) -> PathBuf {
    super::super::drafts::root_in(&config.home).join(format!("site-archive-{}", config.scope))
}

fn known(dir: &Path, chat: &str) -> Option<State> {
    State::ALL.into_iter().find(|state| dir.join(format!("{}{chat}", state.prefix())).exists())
}

/// Moves the note of a chat from one state to the next; the file keeps its time only while its state stays.
fn note(dir: &Path, chat: &str, from: Option<State>, to: Option<State>) -> std::io::Result<()> {
    let path = |state: State| dir.join(format!("{}{chat}", state.prefix()));
    match (from, to) {
        (from, to) if from == to => Ok(()),
        (Some(from), Some(to)) => fs::rename(path(from), path(to)),
        (Some(from), None) => fs::remove_file(path(from)),
        (None, Some(to)) => fs::create_dir_all(dir).and_then(|()| fs::File::create(path(to)).map(|_| ())),
        (None, None) => Ok(()),
    }
}

fn notes(dir: &Path) -> Vec<Note> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.filter_map(|entry| {
        let name = entry.file_name();
        let (state, chat) = parsed(name.to_str()?)?;
        if state == State::Done { return None; }
        Some(Note { state, chat: chat.to_owned(), at: entry.metadata().and_then(|meta| meta.modified()).unwrap_or(SystemTime::UNIX_EPOCH) })
    }).collect()
}

/// The chat of a session that herder opened, once it exists on the site. A chat somebody else opened has no draft.
fn opened_here(config: &Config, id: &str) -> Result<Option<String>, RpcError> {
    match config.provider.parse_id(id)? {
        SessionId::Remote(_) => Ok(None),
        SessionId::Draft(_) => match Sessions::cached_route(config, id) {
            Err(RpcError::Missing) => Ok(None),
            route => route.map(Some),
        },
    }
}

/// `archiveSession` and `unarchiveSession`: writes the wish down; needs no tab.
pub(in crate::adapters::browser) fn want(config: &Config, id: &str, archive: bool) -> Result<Value, RpcError> {
    let Some(chat) = opened_here(config, id)? else { return Ok(json!({"ok":true,"sessionId":id,"site":"untouched"})) };
    let dir = dir(config);
    let before = known(&dir, &chat);
    note(&dir, &chat, before, asked(before, archive)).map_err(|_| RpcError::Unavailable)?;
    Ok(json!({"ok":true,"sessionId":id,"site":"noted"}))
}

#[derive(Default)]
struct Pace { due_ms: u64, limits: u32, failed: HashMap<String, u32> }
static PACE: Mutex<Option<Pace>> = Mutex::new(None);

fn paced<T>(work: impl FnOnce(&mut Pace) -> T) -> T {
    work(PACE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default())
}

fn now_ms() -> u64 { chrono::Utc::now().timestamp_millis().max(0) as u64 }

/// Asks the site on the tab the runner has, else on any tab of ours; no tab is opened for it.
async fn ask(config: &Config, sessions: Option<&mut Sessions>, chat: &str, archive: bool) -> Answer {
    let args = json!({"id":chat,"scope":config.scope,"archived":archive});
    let script = format!("/* herder.chatgpt.archive */\n({SCRIPT})({args})");
    let work = async {
        if let Some(sessions) = sessions { return sessions.anchor.connection().evaluate(&script).await.unwrap_or(Value::Null); }
        let page = match super::completed::attach_showing(config, chat).await { Some(page) => Ok(page), None => tab_open::existing_anchor(config).await };
        let Ok(mut page): Result<Page, _> = page else { return Value::Null };
        let said = page.connection().evaluate(&script).await.unwrap_or(Value::Null);
        page.release().await;
        said
    };
    answer(&tokio::time::timeout(BUDGET, work).await.unwrap_or(Value::Null))
}

/// Asks for one chat and notes what came of it.
async fn settle(config: &Config, sessions: Option<&mut Sessions>, chat: &str, archive: bool) {
    let said = ask(config, sessions, chat, archive).await;
    diag_emit(&format!("chatgpt archive chat={} archived={archive} answer={said:?}", chat.chars().take(8).collect::<String>()));
    if said == Answer::Done {
        let (from, to) = if archive { (State::Wanted, Some(State::Done)) } else { (State::Back, None) };
        let _ = note(&dir(config), chat, Some(from), to);
    }
    paced(|pace| {
        pace.limits = if said == Answer::Limited { pace.limits + 1 } else { 0 };
        if matches!(said, Answer::Refused(_)) { *pace.failed.entry(chat.to_owned()).or_default() += 1; }
        pace.due_ms = now_ms() + pause_ms(pace.limits);
    });
}

/// One chat, when its time has come: called after the reads of the runner.
pub(in crate::adapters::browser) async fn sweep_if_due(config: &Config, sessions: Option<&mut Sessions>) {
    if cfg!(test) || config.provider != Provider::ChatGpt || config.bezbrowser.is_none() || now_ms() < paced(|pace| pace.due_ms) { return; }
    if config.browser_id.as_deref().and_then(cooldown_remaining).is_some() { return; }
    let Some((chat, archive)) = paced(|pace| next(notes(&dir(config)), &pace.failed)) else {
        return paced(|pace| pace.due_ms = now_ms() + EVERY_MS / 5);
    };
    settle(config, sessions, &chat, archive).await;
}

/// Before a message goes into a chat: it is no longer to be archived, and one that already is comes back first.
/// The message is sent whatever the site says.
pub(in crate::adapters::browser) async fn before_send(config: &Config, sessions: Option<&mut Sessions>, id: &str) {
    if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() { return; }
    let Ok(Some(chat)) = opened_here(config, id) else { return };
    let dir = dir(config);
    let before = known(&dir, &chat);
    let after = asked(before, false);
    if note(&dir, &chat, before, after).is_ok() && after == Some(State::Back) { settle(config, sessions, &chat, false).await; }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_what_is_noted_when_a_chat_is_archived_or_taken_back() {
        use State::*;
        for (before, archive, after) in [
            (None, true, Some(Wanted)), (Some(Wanted), true, Some(Wanted)), (Some(Done), true, Some(Done)), (Some(Back), true, Some(Done)),
            (None, false, None), (Some(Wanted), false, None), (Some(Done), false, Some(Back)), (Some(Back), false, Some(Back)),
        ] {
            assert_eq!(asked(before, archive), after, "{before:?} {archive}");
        }
    }

    #[test]
    fn a_chat_that_comes_back_goes_first_and_then_the_newest() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let notes = || vec![
            Note { state: State::Wanted, chat: "old".into(), at: at(1) }, Note { state: State::Wanted, chat: "new".into(), at: at(9) },
            Note { state: State::Back, chat: "back".into(), at: at(0) }, Note { state: State::Done, chat: "done".into(), at: at(10) },
        ];
        let failed = |chats: &[&str]| chats.iter().map(|chat| ((*chat).to_owned(), TRIES)).collect::<HashMap<_, _>>();
        for (refused, expected) in [
            (vec![], Some(("back", false))), (vec!["back"], Some(("new", true))), (vec!["back", "new"], Some(("old", true))),
            (vec!["back", "new", "old"], None),
        ] {
            assert_eq!(next(notes(), &failed(&refused)), expected.map(|(chat, archive)| (chat.to_owned(), archive)));
        }
    }

    #[test]
    fn table_answers_of_the_site_and_the_pause_after_them() {
        for (said, expected) in [
            (json!({"state":"done","status":200}), Answer::Done), (json!({"state":"limited","status":429}), Answer::Limited),
            (json!({"state":"refused","status":500}), Answer::Refused(500)), (Value::Null, Answer::Refused(0)),
        ] {
            assert_eq!(answer(&said), expected);
        }
        assert_eq!([0, 1, 2, 5, 9].map(pause_ms), [15_000, 600_000, 1_200_000, 9_600_000, 9_600_000]);
    }

    #[test]
    fn the_note_of_a_chat_moves_through_its_states() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("notes");
        let step = |archive| { let before = known(&dir, "c1"); note(&dir, "c1", before, asked(before, archive)).unwrap(); known(&dir, "c1") };
        assert_eq!(step(true), Some(State::Wanted));
        assert_eq!(notes(&dir).len(), 1);
        note(&dir, "c1", Some(State::Wanted), Some(State::Done)).unwrap();
        assert!(notes(&dir).is_empty(), "a chat that is archived is not asked for again");
        assert_eq!(step(false), Some(State::Back));
        assert_eq!(notes(&dir).len(), 1);
    }
}
