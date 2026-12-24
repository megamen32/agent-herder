//! Imperative shell of the chat tick. The cron body calls the native `autopilot.tick` kind,
//! which lands in `run_native`: it reads the autopilot settings (`settings`), runs one discovery
//! sweep through `cron::tick`, then settles each discovered chat with `run_once`. Every decision
//! is in `settings`, `tick_loop`, `cron` and `live`; this file only loads, calls and saves.
use super::{
    ChatRecord, DiscoveryEdge, ask_delivery, baseline, bezbrowser,
    ask_run::RunView,
    chat_run, cron,
    cron_state::WorkflowPace,
    pace,
    edge::{self, WorkflowEdge},
    live,
    live_run::{self, Settled},
    production_ask,
    production_edges::Production,
    role_chats,
    role_guard,
    roles::{self, Reservation},
    session_source, session_tick,
    settings,
    stale_active::{self, RunLookup},
    tick_loop::{self, Account},
    visibility, work_tabs,
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::{coordination::channel_store::ChannelStore, autopilot_hold};
use crate::workflows::{WorkflowApplication, WorkflowDefinition, WorkflowRepository};
use serde_json::{Value, json};
use std::io;

/// Saved workflow that owns the minute cron and the chat state records.
pub const WORKFLOW: &str = "autopilot-discovery";
/// Cron body: one native call into the tick. The trigger is read from `export const on`.
pub const CRON_SOURCE: &str = "export const on = { cron: \"* * * * *\" };\nexport default async function main() {\n  return await autopilot();\n}\n";

/// Pure: the `autopilot-discovery` automations that must change state to match `enabled`, as
/// (automation ref, revision, new state). An empty list means nothing is written.
pub(super) fn automation_changes(enabled: bool, automations: &[(&str, u64, bool)]) -> Vec<(String, u64)> {
    automations
        .iter()
        .filter(|(_, _, current)| *current != enabled)
        .map(|(automation_ref, revision, _)| ((*automation_ref).to_owned(), *revision))
        .collect()
}

/// Effect: brings the cron in line with `enabled`. Enabled: saves the one-minute body and enables
/// its automation. Disabled: writes nothing new and only disables the existing automations, so a
/// repository without any automation is left untouched.
pub(super) fn register(repository: &WorkflowRepository, enabled: bool) -> io::Result<bool> {
    if enabled {
        repository.save_source(WORKFLOW, CRON_SOURCE, None)?;
    }
    let automations = repository.list_automations(Some(WORKFLOW))?;
    let rows: Vec<(&str, u64, bool)> = automations
        .iter()
        .map(|automation| (automation.automation_ref.as_str(), automation.revision, automation.enabled))
        .collect();
    for (automation_ref, revision) in automation_changes(enabled, &rows) {
        repository.set_automation(&automation_ref, revision, enabled)?;
    }
    Ok(enabled)
}

/// Pure: the startup lines for the registration result. Settings warnings are printed whether or
/// not the registration worked; a failed registration never stops the owner from starting.
pub(super) fn startup_lines(result: io::Result<Vec<String>>) -> Vec<String> {
    match result {
        Ok(warnings) => warnings,
        Err(error) => vec![format!("autopilot discovery not registered: {error}")],
    }
}

impl WorkflowApplication {
    /// Registers the minute cron according to `autopilot.enabled`, and returns the settings
    /// warnings. A settings document that cannot be read disables the cron and is reported.
    pub fn register_autopilot_discovery(&self) -> io::Result<Vec<String>> {
        match settings::load() {
            Ok(loaded) => {
                register(&self.workflows, loaded.enabled)?;
                Ok(loaded.warnings)
            }
            Err(error) => {
                register(&self.workflows, false)?;
                Err(io::Error::other(error))
            }
        }
    }

    /// Owner startup entry point: the lines to print. Called once per owner start; a change to
    /// `autopilot.enabled` takes effect on restart.
    pub fn register_autopilot_discovery_at_startup(&self) -> Vec<String> {
        startup_lines(self.register_autopilot_discovery())
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn startup_lines_table() {
        let cases: Vec<(io::Result<Vec<String>>, usize)> = vec![
            (Ok(vec![]), 0),
            (Ok(vec!["autopilot: unknown field x ignored".into()]), 1),
            (Err(io::Error::other("corrupt document")), 1),
        ];
        for (result, lines) in cases {
            assert_eq!(startup_lines(result).len(), lines);
        }
        let message = startup_lines(Err(io::Error::other("corrupt document")));
        assert!(message[0].contains("corrupt document"));
    }

    #[test]
    fn disabled_answer_keeps_the_settings_warnings() {
        assert_eq!(disabled_answer(&[]), json!({"chats": 0, "sweep": false, "warnings": []}));
        let warnings = vec!["autopilot.accounts must be an array".to_owned()];
        assert_eq!(disabled_answer(&warnings)["warnings"], json!(warnings));
    }

    #[test]
    fn automation_changes_table() {
        let cases: Vec<(bool, Vec<(&str, u64, bool)>, Vec<&str>)> = vec![
            (false, vec![], vec![]),
            (false, vec![("a", 1, false)], vec![]),
            (false, vec![("a", 1, true)], vec!["a"]),
            (true, vec![("a", 2, true)], vec![]),
            (true, vec![("a", 2, false)], vec!["a"]),
        ];
        for (enabled, rows, expected) in cases {
            let names: Vec<String> = automation_changes(enabled, &rows).into_iter().map(|(name, _)| name).collect();
            assert_eq!(names, expected, "enabled={enabled} rows={rows:?}");
        }
    }
}

/// Pure: every chat the sweep listed, in sweep order: the read ones first, then the waiting ones.
fn listed_chats(sweep: &cron::Sweep) -> Vec<Option<String>> {
    sweep
        .found
        .iter()
        .map(|found| found.chat.clone())
        .chain(sweep.waiting.iter().map(|chat| Some(chat.clone())))
        .collect()
}

/// Pure: the answer of a tick while autopilot is off. Nothing was read or written; the warnings of
/// the settings document are still reported.
pub(super) fn disabled_answer(warnings: &[String]) -> Value {
    json!({"chats": 0, "sweep": false, "warnings": warnings})
}

/// Effect: one poll of an admitted chat-run job. Reads the chat record only; it never observes a
/// tab or writes, the minute tick does that.
pub fn run_chat(app: &WorkflowApplication, args: &Value) -> Result<Value, String> {
    let run_key = chat_run::run_key_of(args).ok_or("autopilot.run start key is required")?;
    let profile = args["profile"].as_str().ok_or("autopilot.run profile is required")?;
    let chat = args["chat"].as_str().ok_or("autopilot.run chat is required")?;
    let (record, _) = edge::load_chat(&app.workflows, WORKFLOW, profile, chat, None).map_err(|error| error.to_string())?;
    Ok(chat_run::poll(Some(&record), run_key))
}

/// Effect: the native `autopilot.tick` call. Returns before any read or write when autopilot is off.
/// The settings warnings come back in every answer, so a disabled run still reports them.
pub async fn run_native(app: &WorkflowApplication, now_ms: u64) -> Result<Value, String> {
    // The holds are published before anything is read: a set that cannot be read holds nothing.
    let settings = settings::load().inspect_err(|_| autopilot_hold::publish(vec![]))?;
    if !settings.enabled {
        autopilot_hold::publish(vec![]);
        return Ok(disabled_answer(&settings.warnings));
    }
    let accounts = settings.accounts;
    let sources = bezbrowser::sources_from_process();
    publish_holds(app, &accounts, &sources);
    if accounts.is_empty() {
        return Ok(json!({"chats": 0, "warnings": settings.warnings}));
    }
    // Each account's bezbrowser binding comes from its own instance profile. An account whose
    // binding is missing or unreadable is skipped with a warning; the others still run.
    // Session accounts (`instance`) have no browser binding: only the browser accounts are planned.
    let browser: Vec<Account> = accounts.iter().filter(|account| account.instance.is_none()).cloned().collect();
    let (bound, skipped) = bezbrowser::plan(&browser, &sources, crate::application::browser_mcp::load);
    let mut warnings = settings.warnings;
    warnings.extend(skipped);
    // Stale starts are cleared before the sweep: a chat whose tab is closed is never settled, so this is
    // the only place where its dead run releases its roles. A failed check only warns (fail open).
    for account in &accounts {
        match clear_stale_active(app, &account.profile, now_ms) {
            Ok(chats) => warnings.extend(chats.iter().map(|chat| {
                format!("autopilot account {}: chat {chat} had a stale run; its active start and roles were released", account.profile)
            })),
            Err(error) => warnings.push(format!("autopilot account {}: stale run check failed: {error}", account.profile)),
        }
    }
    let host = app.host.as_ref().ok_or("workflow host is unavailable")?;
    let store = WorkflowPace { repository: &app.workflows, workflow: WORKFLOW };
    let baselines = baseline::WorkflowBaseline { repository: &app.workflows, workflow: WORKFLOW };
    let mut settled = 0usize;
    let mut swept = false;
    // Session accounts: their chats are herder sessions, read through the session port. A failure of one
    // account is a warning; the next minute reads it again. They go first: a browser account that fails below
    // ends the whole tick, and that must not stop the sessions.
    let session_accounts: Vec<&Account> = accounts.iter().filter(|account| account.instance.is_some()).collect();
    if !session_accounts.is_empty() {
        let definition = selected(&app.workflows)?;
        let port = session_tick::port_of(host);
        let channels = ChannelStore::from_env();
        for account in session_accounts {
            match session_tick::run_account(app, port.clone(), &host.identity, &definition, account, channels.as_ref(), now_ms).await {
                Ok((count, chat_warnings)) => {
                    settled += count;
                    swept = true;
                    warnings.extend(chat_warnings);
                }
                Err(error) => warnings.push(format!("autopilot account {}: session transport failed: {error}", account.profile)),
            }
        }
    }
    for (account, binding) in &bound {
        let identity = CdpTargetIdentity {
            node_id: host.instance_ref.clone(),
            instance_id: binding.browser_id.clone(),
            // Claiming a tab fills the per-tab fields; this value only names the browser.
            browser_context_id: binding.browser_id.clone(),
            target_id: "bezbrowser".into(),
        };
        // Each account has its own pace: its pause and its per-chat read times are stored under its profile.
        // `active` is read before the sweep turn is waited for, so it can be a little stale: a run that starts
        // while this tick waits is seen by the next sweep. It only picks the per-chat interval of this sweep
        // (the shorter one for an open run), so a stale list delays or shortens one read at most.
        // The chats this account still works through, queued starts included: they are read first, and their
        // tabs are not closed to make room for another tab.
        let working = protected_chats(&app.workflows, &account.profile).map_err(|error| error.to_string())?;
        crate::adapters::browser::tab_pins::publish(&binding.browser_id, &working, crate::workflows::util::unix_ms());
        let outcome = cron::tick(true, &store, crate::workflows::util::unix_ms, &cron::SWEEP_TURN, binding.mcp.clone(), identity.clone(), &account.profile, &account.account, &working)
            .await
            .map_err(|error| error.to_string())?;
        let sweep = match outcome {
            cron::Outcome::Off => continue,
            cron::Outcome::Paused { until_ms, last_failure } => {
                warnings.push(pace::paused_warning(&account.profile, until_ms, last_failure.as_ref()));
                continue;
            }
            cron::Outcome::Swept(sweep) => sweep,
        };
        swept = true;
        // A paused account keeps its pause, but the chats read successfully in this sweep are still settled
        // (`cron::settles`); the failed reads send nothing and write nothing.
        let paused = cron::paused_after_sweep(&sweep);
        // The first listed sweep of an account stores its chats as the baseline. Those chats keep the
        // first-observation exemption; a chat first seen later is new and its history is read.
        // The baseline holds every listed chat, the ones waiting for their turn included.
        let listed = baseline::listed_chats(&listed_chats(&sweep));
        let stored = baselines.load(&account.profile).map_err(|error| error.to_string())?;
        let fresh = baseline::first_sweep(stored.as_ref(), now_ms, listed.as_deref());
        // A paused account saves no baseline; the unsaved one still judges the settles of this sweep.
        if let Some(created) = cron::baseline_to_save(paused, fresh.clone())
            && let Err(error) = baselines.save(&account.profile, &created)
        {
            warnings.push(format!("autopilot account {}: baseline not saved: {error}", account.profile));
        }
        let known = fresh.or(stored);
        let definition = selected(&app.workflows)?;
        // The roles and the ask runs are read only when a chat is settled: a paused sweep settles its successful
        // reads alone, and that settle needs them to skip role chats and to redrive asks. The configured summarizer
        // and leader are resolved through the owner's session registry. The draft root comes from the instance
        // profile, as its runner derives it, not from this process's HOME. An unresolved reference only warns,
        // with the reason (fail open).
        let (runs, role_ids) = if cron::needs_settle_context(paused, &sweep.found) {
            let runs = production_ask::run_views(app)?;
            let resolver = role_chats::RegistryRoleChats {
                db: app.session_db.clone(),
                drafts: role_chats::draft_routes(&account.profile, &sources),
            };
            let roles = role_chats::inspect_roles(&resolver, account);
            warnings.extend(role_guard::unresolved_warning(&account.profile, &role_chats::unresolved_reasons(&roles)));
            (runs, role_guard::role_chats(&role_chats::chats_of(&roles)))
        } else {
            (Vec::new(), Vec::new())
        };
        if paused {
            warnings.extend(cron::paused_sweep_warnings(&account.profile, &sweep));
        } else {
            warnings.extend(visibility::sweep_warning(&account.profile, sweep.listed));
            warnings.extend(visibility::waiting_warning(&account.profile, sweep.waiting.len()));
            warnings.extend(cron::found_warnings(&account.profile, &sweep.found));
        }
        let discovered = listed_chats(&sweep);
        let (to_settle, guard_warnings) = role_chats::settle_chats(&discovered, &role_ids);
        warnings.extend(guard_warnings);
        // The chats settled now are held before the settle: the question it hands out must not take their tabs.
        let read: Vec<String> = sweep.found.iter().filter_map(|found| found.chat.clone()).filter(|chat| to_settle.contains(chat)).collect();
        crate::adapters::browser::tab_pins::publish(&binding.browser_id, &work_tabs::held(&working, &read), crate::workflows::util::unix_ms());
        if let Some(chat) = work_tabs::lost(&working, &discovered, now_ms).filter(|_| !paused) {
            let instance = bezbrowser::instance_name(&account.profile);
            warnings.push(work_tabs::open_again(session_tick::port_of(host).as_ref(), &host.identity, &instance, &chat).await);
        }
        let mut done: Vec<String> = Vec::new();
        for found in &sweep.found {
            let Some(chat) = &found.chat else { continue };
            if !to_settle.contains(chat) || !cron::settles(paused, &found.result) {
                continue;
            }
            let (_, chat_warnings) =
                settle(app, &definition, account, chat, &found.result, &runs, now_ms, known.as_ref()).await?;
            warnings.extend(chat_warnings);
            done.push(chat.clone());
            settled += 1;
        }
        // A chat left for a later tick settles from its stored record alone: no observation, so its run
        // keeps the pending steps and the time limits it already has.
        let unobserved: Result<Option<ConversationSnapshot>, PassiveError> = Ok(None);
        for chat in &sweep.waiting {
            if paused || !to_settle.contains(chat) {
                continue;
            }
            let (_, chat_warnings) =
                settle(app, &definition, account, chat, &unobserved, &runs, now_ms, known.as_ref()).await?;
            warnings.extend(chat_warnings);
            done.push(chat.clone());
            settled += 1;
        }
        // A chat that owes a callback and was not settled above (its tab may be closed) gets the callback from
        // its record alone, without a read, as the session transport does (`session_tick::run_account`).
        let records = session_tick::chat_records(&app.workflows, &account.profile).map_err(|error| error.to_string())?;
        for chat in session_source::owed_callback_chats(&account.profile, &records, &done) {
            let (_, chat_warnings) =
                settle(app, &definition, account, &chat, &unobserved, &runs, now_ms, known.as_ref()).await?;
            warnings.extend(chat_warnings);
            settled += 1;
        }
    }
    Ok(json!({"chats": settled, "sweep": swept, "warnings": warnings}))
}

pub(super) fn selected(repository: &WorkflowRepository) -> Result<WorkflowDefinition, String> {
    let file = repository.read().map_err(|error| error.to_string())?;
    file.workflows
        .into_iter()
        .find(|item| item.name == WORKFLOW)
        .ok_or_else(|| format!("{WORKFLOW} is not registered"))
}

/// Effect: the chats of one profile that hold an open autopilot run, from the stored chat records.
pub(super) fn active_chats(repository: &WorkflowRepository, profile: &str) -> io::Result<Vec<String>> {
    let file = repository.read()?;
    let records: Vec<serde_json::Value> = file
        .state
        .iter()
        .filter(|state| state.workflow == WORKFLOW && state.key.starts_with("autopilot/chat/"))
        .map(|state| state.value.clone())
        .collect();
    Ok(cron::active_chats(profile, &records))
}

/// Effect: publishes what this tick holds for the stall watchdog of the process: the role sessions of each
/// account and the chats with a run (a paused run included). The watchdog never continues them.
fn publish_holds(app: &WorkflowApplication, accounts: &[Account], sources: &[bezbrowser::InstanceSource]) {
    let roots = accounts.iter().filter_map(|account| role_chats::draft_routes(&account.profile, sources)).collect();
    autopilot_hold::publish_routes(roots);
    let holds = accounts
        .iter()
        .map(|account| {
            let roles = [account.summarizer.clone(), account.leader.clone()];
            let runs = protected_chats(&app.workflows, &account.profile).unwrap_or_default();
            (account.profile.clone(), autopilot_hold::profile_holds(&roles, &runs))
        })
        .collect();
    autopilot_hold::publish(holds);
}

/// Effect: the chats of one profile the autopilot still needs open, from the stored chat records.
fn protected_chats(repository: &WorkflowRepository, profile: &str) -> io::Result<Vec<String>> {
    let file = repository.read()?;
    let records: Vec<serde_json::Value> = file
        .state
        .iter()
        .filter(|state| state.workflow == WORKFLOW && state.key.starts_with("autopilot/chat/"))
        .map(|state| state.value.clone())
        .collect();
    Ok(cron::protected_chats(profile, &records))
}

/// Effect: the state of the job that runs the record's active start.
fn run_lookup(app: &WorkflowApplication, record: &ChatRecord) -> RunLookup {
    match record.active.as_ref().and_then(|active| active.run_id.as_deref()) {
        None => RunLookup::NoRunId,
        Some(id) => match app.jobs.get(id) {
            Ok(Some(job)) => RunLookup::Job(job.state),
            Ok(None) => RunLookup::NotFound,
            Err(_) => RunLookup::Unread,
        },
    }
}

/// Effect: clears the stale active starts of one profile. Every record of the profile is checked, not
/// only the chats with an open tab. Each clear is a CAS save of the record as it is loaded again, so a
/// record that changed meanwhile is left to the next minute. Returns the chats that were cleared.
pub(super) fn clear_stale_active(app: &WorkflowApplication, profile: &str, now_ms: u64) -> Result<Vec<String>, String> {
    let file = app.workflows.read().map_err(|error| error.to_string())?;
    let chats: Vec<String> = file
        .state
        .iter()
        .filter(|state| state.workflow == WORKFLOW && state.key.starts_with("autopilot/chat/"))
        .filter_map(|state| serde_json::from_value::<ChatRecord>(state.value.clone()).ok())
        .filter(|record| record.profile == profile && record.active.is_some())
        .map(|record| record.chat)
        .collect();
    if chats.is_empty() {
        return Ok(Vec::new());
    }
    let definition = selected(&app.workflows)?;
    let now_s = now_ms / 1000;
    let mut cleared = Vec::new();
    for chat in chats {
        let edge = WorkflowEdge { application: app, selected: definition.clone(), profile, chat: &chat };
        let (record, token) = edge.load(profile, &chat).map_err(|error| error.to_string())?;
        let lookup = run_lookup(app, &record);
        if !stale_active::is_stale(&lookup, stale_active::idle_seconds(&record, now_s)) {
            continue;
        }
        if edge.compare_and_set(&stale_active::cleared(&record), token).map_err(|error| error.to_string())? {
            cleared.push(chat);
        }
    }
    Ok(cleared)
}

/// Effect: the reservations of every other chat record, as the CAS save sees them.
pub(super) fn other_reservations(repository: &WorkflowRepository, own_key: &str) -> io::Result<Vec<Reservation>> {
    let file = repository.read()?;
    Ok(file
        .state
        .iter()
        .filter(|state| !(state.workflow == WORKFLOW && state.key == own_key))
        .filter_map(|state| roles::reservation_entry(&state.key, &state.value, state.secret))
        .collect())
}

/// Effect: one chat. Re-drives asks that never got a run, then runs one CAS step over the
/// observation of the chat's already-open tab. Returns the outcome and the warnings that explain
/// anything the sweep could not start or had to leave untouched.
#[allow(clippy::too_many_arguments)]
pub(super) async fn settle(
    app: &WorkflowApplication,
    definition: &WorkflowDefinition,
    account: &Account,
    chat: &str,
    reading: &Result<Option<ConversationSnapshot>, PassiveError>,
    runs: &[RunView],
    now_ms: u64,
    known: Option<&baseline::Baseline>,
) -> Result<(Settled, Vec<String>), String> {
    let edge = WorkflowEdge {
        application: app,
        selected: definition.clone(),
        profile: &account.profile,
        chat,
    };
    let host = app.host.as_ref().ok_or("workflow host is unavailable")?;
    let production = Production {
        app,
        port: session_tick::port_of(host),
        identity: host.identity.clone(),
        instance: bezbrowser::instance_name(&account.profile),
        chat,
        workflow: chat_run::CHAT_RUN,
    };
    let (record, _): (ChatRecord, _) = edge
        .load(&account.profile, chat)
        .map_err(|error| error.to_string())?;
    let entry = baseline::entry_for(known, chat, record.cursor.as_deref(), reading);
    let effective = baseline::with_entry(&record, entry.clone());
    let mut warnings: Vec<String> = live::exhausted_keys(&record.runtime.callbacks)
        .into_iter()
        .map(|key| format!("autopilot chat {chat}: callback {key} not confirmed after its attempts; dropped"))
        .collect();
    warnings.extend(match reading {
        Ok(Some(snapshot)) => {
            visibility::first_sweep_warning(chat, effective.cursor.as_deref(), &snapshot.messages, &record.runtime.own_ids)
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    });
    // A failed admission leaves the intent pending; the next tick tries it again.
    let redriven = live::execute(&production, &tick_loop::redrive(&record, runs, now_ms)).await;
    warnings.extend(redriven.into_iter().filter_map(Result::err).map(|reason| format!("chat {chat}: {reason}")));
    let others = other_reservations(&app.workflows, &edge::key(&account.profile, chat))
        .map_err(|error| error.to_string())?;
    let candidate = account.chat_reservation(chat);
    let callback = account.callback.as_deref();
    let settled = live_run::run_once_with(true, &edge, &production, &account.profile, chat, now_ms, true, account.mention.as_deref(), |record| {
        tick_loop::observe(record, reading, &candidate, &others, callback, runs, 0, entry.clone(), None)
    })
    .await
    .map_err(|error| error.to_string())?;
    let fresh = baseline::fresh_read(record.cursor.as_deref(), entry.as_deref());
    warnings.extend(visibility::incomplete_warning(chat, reading, effective.cursor.as_deref(), fresh, &record.runtime.own_ids));
    if settled == Settled::Conflict {
        warnings.push(format!("chat {chat}: state changed during the sweep; retried on the next minute"));
    }
    if let Ok((after, _)) = edge.load(&account.profile, chat) {
        let now_s = now_ms / 1000;
        warnings.extend(visibility::blocked_warning(chat, &after));
        warnings.extend(visibility::phase_warning(chat, &after, now_s, visibility::ask_open(&after)));
        warnings.extend(visibility::last_stop_warning(chat, &after, now_s));
        warnings.extend(ask_delivery::warnings(chat, &after.runtime.pending, runs, now_ms));
    }
    warnings.extend(visibility::step_warnings(chat, &settled));
    Ok((settled, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autopilot_tick_edge_flag_off_registers_nothing_and_writes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        assert!(!register(&repository, false).unwrap());
        assert!(repository.list_automations(None).unwrap().is_empty());
        assert!(!directory.path().join("workflows.json").exists());
    }

    #[test]
    fn autopilot_tick_edge_flag_on_registers_one_minute_cron_once() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        assert!(register(&repository, true).unwrap());
        assert!(register(&repository, true).unwrap());
        let automations = repository.list_automations(Some(WORKFLOW)).unwrap();
        assert_eq!(automations.len(), 1);
        assert_eq!(automations[0].trigger.cron.as_deref(), Some("* * * * *"));
        assert!(automations[0].enabled);
    }
    #[test]
    fn autopilot_tick_edge_role_chat_in_the_sweep_is_skipped_and_not_counted() {
        let account = Account {
            profile: "maha".into(),
            account: "a".into(),
            worker: "w".into(),
            summarizer: "session:sum".into(),
            leader: "session:lead".into(),
            callback: None,
            instance: None, mention: None,
        };
        let resolver = role_chats::FixedRoles(vec![
            ("session:sum", "summarizer-chat"),
            ("session:lead", "leader-chat"),
        ]);
        let roles = role_chats::inspect_roles(&resolver, &account);
        let role_ids = role_guard::role_chats(&role_chats::chats_of(&roles));
        // The owner typed /autopilot in the leader chat: the sweep discovers it next to a work chat.
        let discovered = vec![Some("leader-chat".to_owned()), Some("work-chat".to_owned())];
        let (settle, warnings) = role_chats::settle_chats(&discovered, &role_ids);
        assert_eq!(settle, vec!["work-chat".to_owned()]);
        assert_eq!(settle.len(), 1, "only the work chat is counted as settled");
        assert_eq!(warnings, vec!["chat leader-chat is a configured autopilot role; not started".to_owned()]);
        assert_eq!(role_guard::unresolved_warning(&account.profile, &role_chats::unresolved_reasons(&roles)), None);
    }

    #[test]
    fn autopilot_tick_edge_listed_chats_keep_the_waiting_ones_for_the_baseline() {
        let found = |chat: Option<&str>| cron::Found { profile: "maha".into(), chat: chat.map(str::to_owned), result: Err(PassiveError::Duplicate), detail: None };
        let sweep = cron::Sweep {
            backoff: crate::workflows::autopilot::backoff::Backoff::default(),
            found: vec![found(Some("read")), found(None)],
            listed: 3,
            last_failure: None,
            waiting: vec!["waiting-a".to_owned(), "waiting-b".to_owned()],
            at_ms: 0,
        };
        assert_eq!(
            listed_chats(&sweep),
            vec![Some("read".to_owned()), None, Some("waiting-a".to_owned()), Some("waiting-b".to_owned())]
        );
        let idle = cron::Sweep { found: Vec::new(), waiting: Vec::new(), ..sweep };
        assert_eq!(listed_chats(&idle), Vec::<Option<String>>::new());
    }

    #[test]
    fn autopilot_tick_edge_disabling_disables_the_existing_cron_once() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        register(&repository, true).unwrap();
        let before = repository.list_automations(Some(WORKFLOW)).unwrap();
        assert!(!register(&repository, false).unwrap());
        let disabled = repository.list_automations(Some(WORKFLOW)).unwrap();
        assert_eq!(disabled.len(), 1);
        assert!(!disabled[0].enabled);
        assert_eq!(disabled[0].revision, before[0].revision + 1);
        assert!(!register(&repository, false).unwrap());
        assert_eq!(repository.list_automations(Some(WORKFLOW)).unwrap()[0].revision, disabled[0].revision);
    }
}
