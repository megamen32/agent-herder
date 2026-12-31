//! Shell of the session transport: one account whose chats are herder sessions. Each minute tick lists
//! the instance's sessions, reads the active ones and at most `READ_LIMIT` listed ones
//! (`session_source::read_plan`), and settles each read chat with `run_once_with` (redelivery on).
//! Decisions are in `session_source`, `live`, `tick_loop`; the port calls are in `session_edge`.
use super::{
    ChatRecord, baseline,
    ask_delivery,
    ask_run::RunView,
    chat_run,
    edge::{self, WorkflowEdge}, first_turn,
    DiscoveryEdge,
    declared::{self, Brief, Declared}, facts,
    live, live_run,
    production_ask,
    session_edge::{self, SessionChat},
    session_pages, session_source,
    tick_edge,
    tick_loop::{self, Account},
    visibility,
};
use crate::auth::identity::ConnectionIdentity;
use crate::application::coordination::channel_store::ChannelStore;
use crate::mcp::transport::ApplicationPort;
use crate::workflows::{WorkflowApplication, WorkflowDefinition, WorkflowRepository};
use std::{collections::BTreeMap, sync::Arc};

/// Effect: the port the session reads and deliveries go through: the fleet port when the owner has one,
/// else the host's read port, else its deliver port.
pub fn port_of(host: &crate::workflows::WorkflowHost) -> Arc<dyn ApplicationPort> {
    crate::workflows::callbacks::FLEET.get().cloned().or_else(|| host.reads.get().cloned()).unwrap_or_else(|| host.deliver.clone())
}

/// Pure: the key of an account's session baseline in the workflow state (not a browser profile key).
pub fn baseline_key(profile: &str) -> String {
    format!("session-transport/{profile}")
}

/// Pure: the last read activity of each chat of `profile`, from the stored chat records.
pub fn seen_of(profile: &str, records: &[serde_json::Value]) -> BTreeMap<String, u64> {
    records
        .iter()
        .filter_map(|value| serde_json::from_value::<ChatRecord>(value.clone()).ok())
        .filter(|record| record.profile == profile)
        .filter_map(|record| record.read_activity_ms.map(|activity| (record.chat, activity)))
        .collect()
}

/// Effect: the chat records of one profile, as stored.
pub(super) fn chat_records(repository: &WorkflowRepository, profile: &str) -> std::io::Result<Vec<ChatRecord>> {
    let file = repository.read()?;
    Ok(file
        .state
        .iter()
        .filter(|state| state.workflow == tick_edge::WORKFLOW && state.key.starts_with("autopilot/chat/"))
        .filter_map(|state| serde_json::from_value::<ChatRecord>(state.value.clone()).ok())
        .filter(|record| record.profile == profile)
        .collect())
}

/// Pure: the stored values of chat records, for `seen_of`.
fn records_as_values(records: &[ChatRecord]) -> Vec<serde_json::Value> {
    records.iter().filter_map(|record| serde_json::to_value(record).ok()).collect()
}

/// Effect: one account's tick over its sessions. Returns the number of chats settled and the warnings.
/// A failed list only loses the listed chats of this tick; the active ones are still read.
pub async fn run_account(
    app: &WorkflowApplication,
    port: Arc<dyn ApplicationPort>,
    identity: &ConnectionIdentity,
    definition: &WorkflowDefinition,
    account: &Account,
    channels: Option<&ChannelStore>,
    now_ms: u64,
) -> Result<(usize, Vec<String>), String> {
    let Some(instance) = account.instance.as_deref() else {
        return Ok((0, vec![]));
    };
    let baselines = baseline::WorkflowBaseline { repository: &app.workflows, workflow: tick_edge::WORKFLOW };
    let key = baseline_key(&account.profile);
    let stored = baselines.load(&key).map_err(|error| error.to_string())?;
    let at_ms = session_source::baseline_at(stored.as_ref().map(|saved| saved.at_ms), now_ms);
    if stored.is_none() {
        let first = baseline::Baseline { at_ms, chats: Vec::new() };
        baselines.save(&key, &first).map_err(|error| error.to_string())?;
    }
    let mut warnings = Vec::new();
    let list = session_edge::list_sessions(port.as_ref(), identity, instance).await;
    warnings.extend(session_source::read_error(&list).map(|reason| format!("autopilot account {}: session list: {reason}", account.profile)));
    let listed = session_source::listed_of(&list);
    let active = tick_edge::active_chats(&app.workflows, &account.profile).map_err(|error| error.to_string())?;
    let excluded = [account.summarizer.clone(), account.leader.clone()];
    let records = chat_records(&app.workflows, &account.profile).map_err(|error| error.to_string())?;
    let seen = seen_of(&account.profile, &records_as_values(&records));
    let plan = session_source::read_plan(&active, &listed, at_ms, &seen, &excluded);
    // A chat that owes a callback or an unconfirmed delivery but was not read is settled from its record alone.
    let owed: Vec<String> = session_source::owed_chats(&account.profile, &records).into_iter().filter(|chat| !plan.contains(chat)).collect();
    let runs = production_ask::run_views(app)?;
    let (goals, goal_warnings) = channels.filter(|_| !plan.is_empty()).map(declared::load).unwrap_or_default();
    warnings.extend(goal_warnings);
    let mut settled = 0usize;
    for chat in session_source::stopped_chats(&active, &listed) {
        halt(app, definition, &account.profile, &chat)?;
    }
    for chat in &owed {
        let (ran, chat_warnings) = settle(app, definition, account, &port, identity, chat, &Ok(None), Brief::default(), &runs, at_ms, now_ms).await?;
        warnings.extend(chat_warnings);
        settled += usize::from(ran);
    }
    for chat in &plan {
        let row = listed.iter().find(|row| &row.session_ref == chat);
        let activity = row.map(|row| row.last_activity_ms);
        let known = records.iter().find(|record| &record.chat == chat);
        let needed = known.map_or_else(Vec::new, |record| {
            session_pages::needed_cursors(record.cursor.as_deref(), record.runtime.run.as_ref().map(|run| run.cursor.as_str()))
        });
        let (status, messages) = session_edge::read_session(port.as_ref(), identity, chat, &session_pages::wanted_ids(&needed, known.map_or(&[], |record| &record.queue)), at_ms).await;
        let page = if messages["page"].is_object() { &messages["page"] } else { &messages };
        let reading: Result<Option<crate::adapters::chatgpt::passive::ConversationSnapshot>, crate::adapters::chatgpt::passive::PassiveError> = match session_source::read_error(&status).or_else(|| session_source::read_error(&messages)) {
            Some(reason) => {
                warnings.push(format!("autopilot account {}: chat {chat}: {reason}", account.profile));
                Ok(None)
            }
            None => {
                let translation = session_source::translate(chat, page, &status);
                warnings.extend(translation.warnings);
                let mut snapshot = translation.snapshot;
                snapshot.contiguous_tail_start = session_pages::contiguous_tail(&needed, page, &snapshot);
                Ok(Some(snapshot))
            }
        };
        let run = known.and_then(|record| record.runtime.run.as_ref());
        let goal = goals.get(chat).and_then(|goals| declared::for_run(goals, run));
        let seen = match &reading {
            Ok(Some(snapshot)) if facts::due(known, snapshot) => {
                facts::collect(row.and_then(|row| row.cwd.as_deref()), &facts::claimed_text(snapshot, goal.map(|declared| &declared.goal))).await
            }
            _ => None,
        };
        let read_ok = matches!(reading, Ok(Some(_)));
        let (ran, chat_warnings) = settle(app, definition, account, &port, identity, chat, &reading, Brief { goal: goal.map(|declared| &declared.goal), topic: goal.map(|declared| declared.topic.as_str()), facts: seen.as_ref() }, &runs, at_ms, now_ms).await?;
        warnings.extend(chat_warnings);
        if ran && read_ok && !row.is_some_and(|row| row.stopped) && report_first_turn(app, definition, account, chat, page, &status)? {
            // The report is owed by the record now: this settle sends it without waiting for the next minute.
            let (_, sent) = settle(app, definition, account, &port, identity, chat, &Ok(None), Brief::default(), &runs, at_ms, now_ms).await?;
            warnings.extend(sent);
        }
        if let (Some(channels), Some(declared)) = (channels, goal) {
            warnings.extend(goal_verdict(app, channels, account, chat, declared, records.iter().find(|record| &record.chat == chat), now_ms));
        }
        if ran && read_ok && let Some(activity) = activity {
            mark_read(app, definition, &account.profile, chat, activity)?;
        }
        settled += usize::from(ran);
    }
    Ok((settled, warnings))
}

/// Effect: one chat of the session transport. Mirrors the browser settle with the session edges; the
/// roles are the chat itself (worker) and the configured session roles.
#[allow(clippy::too_many_arguments)]
async fn settle(
    app: &WorkflowApplication,
    definition: &WorkflowDefinition,
    account: &Account,
    port: &Arc<dyn ApplicationPort>,
    identity: &ConnectionIdentity,
    chat: &str,
    reading: &Result<Option<crate::adapters::chatgpt::passive::ConversationSnapshot>, crate::adapters::chatgpt::passive::PassiveError>,
    brief: Brief<'_>,
    runs: &[RunView],
    baseline_ms: u64,
    now_ms: u64,
) -> Result<(bool, Vec<String>), String> {
    let edge = WorkflowEdge { application: app, selected: definition.clone(), profile: &account.profile, chat };
    let edges = SessionChat { app, edge: &edge, port: port.clone(), identity: identity.clone(), session_ref: chat.to_owned(), workflow: chat_run::CHAT_RUN };
    let (record, _): (ChatRecord, _) = edge.load(&account.profile, chat).map_err(|error| error.to_string())?;
    // A message is history when it is not later than the baseline: the entry cursor is the boundary of
    // those, so only a command created after the baseline starts a run (`baseline::boundary_before`
    // keeps a message at the exact millisecond as history by adding one millisecond here).
    // An established chat is known: its entry is not computed from the window, which may start after the
    // baseline now that a history is read page by page (`session_pages::next_read`).
    let established_chat = record.cursor.as_deref().is_some_and(|cursor| !cursor.is_empty());
    let known_chats = if established_chat { vec![chat.to_owned()] } else { Vec::new() };
    let known = baseline::Baseline { at_ms: baseline_ms.saturating_add(1), chats: known_chats };
    let entry = baseline::entry_for(Some(&known), chat, record.cursor.as_deref(), reading);
    let mut warnings: Vec<String> = live::exhausted_keys(&record.runtime.callbacks)
        .into_iter()
        .map(|key| format!("autopilot chat {chat}: callback {key} not confirmed after its attempts; dropped"))
        .collect();
    let redriven = live::execute_at(&edges, &tick_loop::redrive(&record, runs, now_ms), now_ms).await;
    warnings.extend(redriven.into_iter().filter_map(Result::err).map(|reason| format!("chat {chat}: {reason}")));
    let roles = account.chat_reservation(chat);
    let others = tick_edge::other_reservations(&app.workflows, &edge::key(&account.profile, chat)).map_err(|error| error.to_string())?;
    let callback = account.callback.as_deref();
    let settled = live_run::run_once_with(true, &edge, &edges, &account.profile, chat, now_ms, true, live::Voice { model: None, ..account.voice() }, |record| {
        tick_loop::observe(record, reading, &roles, &others, callback, runs, 0, entry.clone(), Some(brief), now_ms)
    })
    .await
    .map_err(|error| error.to_string())?;
    let ran = matches!(settled, live_run::Settled::Ran(_));
    if let Ok((after, _)) = edge.load(&account.profile, chat) {
        let now_s = now_ms / 1000;
        warnings.extend(visibility::blocked_warning(chat, &after));
        warnings.extend(first_turn::warning(&after));
        if tick_loop::role_review(&after, runs).0 == super::unknown_ask::Review::Normal {
            warnings.extend(visibility::phase_warning(chat, &after, now_s, visibility::ask_open(&after)));
        }
        warnings.extend(visibility::last_stop_warning(chat, &after, now_s));
        warnings.extend(ask_delivery::warnings(chat, &after.runtime.pending, runs, now_ms));
    }
    warnings.extend(visibility::step_warnings(chat, &settled));
    Ok((ran, warnings))
}

/// Effect: writes the leader's decision about the executor's declared goal to its topic. A lost line only
/// leaves the agent's own state there, so a failure is a warning.
fn goal_verdict(app: &WorkflowApplication, channels: &ChannelStore, account: &Account, chat: &str, declared: &Declared, before: Option<&ChatRecord>, now_ms: u64) -> Option<String> {
    let edge = WorkflowEdge { application: app, selected: tick_edge::selected(&app.workflows).ok()?, profile: &account.profile, chat };
    let (after, _) = edge.load(&account.profile, chat).ok()?;
    let line = declared::verdict_line(before?, &after, &declared.goal)?;
    let at = chrono::DateTime::from_timestamp_millis(now_ms as i64)?.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    declared::record(channels, declared, line, &at).err().map(|error| format!("autopilot chat {chat}: goal state not recorded: {error}"))
}

/// Effect: asks the run of a session a human stopped to end; the settle of this tick ends it. A save that
/// loses its CAS is made again on the next tick.
fn halt(app: &WorkflowApplication, definition: &WorkflowDefinition, profile: &str, chat: &str) -> Result<(), String> {
    let edge = WorkflowEdge { application: app, selected: definition.clone(), profile, chat };
    let (record, token) = edge.load(profile, chat).map_err(|error| error.to_string())?;
    session_source::halted(&record).map_or(Ok(()), |next| edge.compare_and_set(&next, token).map(|_| ()).map_err(|error| error.to_string()))
}

/// Effect: makes the record owe the report of a failed first turn. A lost save is tried again; losing them all
/// fails the tick before the chat is marked read, so the next tick reads it again.
fn report_first_turn(app: &WorkflowApplication, definition: &WorkflowDefinition, account: &Account, chat: &str, page: &serde_json::Value, status: &serde_json::Value) -> Result<bool, String> {
    let edge = WorkflowEdge { application: app, selected: definition.clone(), profile: &account.profile, chat };
    for _ in 0..live_run::ATTEMPTS {
        let (record, token) = edge.load(&account.profile, chat).map_err(|error| error.to_string())?;
        let Some(next) = first_turn::reported(&record, page, status, account.callback.as_deref()) else { return Ok(false) };
        if edge.compare_and_set(&next, token).map_err(|error| error.to_string())? {
            return Ok(true);
        }
    }
    Err(format!("chat {chat}: the report of a failed first turn lost every save"))
}

/// Effect: records the activity the chat was read at, so the next sweep reads it only after it moves.
/// A save that loses its CAS leaves the mark unset: the chat is read again on the next tick.
fn mark_read(app: &WorkflowApplication, definition: &WorkflowDefinition, profile: &str, chat: &str, activity_ms: u64) -> Result<(), String> {
    let edge = WorkflowEdge { application: app, selected: definition.clone(), profile, chat };
    let (record, token) = edge.load(profile, chat).map_err(|error| error.to_string())?;
    let next = session_source::with_read_activity(&record, activity_ms);
    if !live_run::changed(&record, &next) {
        return Ok(());
    }
    edge.compare_and_set(&next, token).map(|_| ()).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_tick_seen_table() {
        let record = |profile: &str, chat: &str, seen: Option<u64>| {
            let mut value = ChatRecord::new(profile, chat);
            value.read_activity_ms = seen;
            serde_json::to_value(value).unwrap()
        };
        let rows = vec![record("oc", "session:a", Some(7)), record("oc", "session:b", None), record("other", "session:c", Some(9))];
        let seen = seen_of("oc", &rows);
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), vec![("session:a".to_owned(), 7)]);
        assert!(seen_of("oc", &[json!({"broken": true})]).is_empty());
    }

    #[test]
    fn session_tick_baseline_key_is_per_profile() {
        assert_eq!(baseline_key("oc"), "session-transport/oc");
        assert_ne!(baseline_key("oc"), baseline::key("oc"));
    }
}
