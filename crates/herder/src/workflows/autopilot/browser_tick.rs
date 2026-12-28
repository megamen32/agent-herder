//! One ChatGPT account's minute: the sweep over its open tabs, then the settle of its chats. The decisions are in
//! `cron`, `work_tabs`, `role_chats` and `session_source`; this file loads, calls and saves, and is driven in the
//! tests with a fake browser (`chat_delivery_e2e_tests.rs`).
use super::{
    baseline, bezbrowser, cron, cron_state::WorkflowPace, pace, production_ask, role_chats, role_guard, session_source,
    session_tick,
    tick_edge::{WORKFLOW, listed_chats, protected_chats, selected, settle},
    tick_loop::Account,
    visibility, work_tabs,
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use crate::workflows::WorkflowApplication;
use std::sync::Arc;

/// Effect: one account's tick over its browser. Returns the number of chats settled, whether the account was swept,
/// and the warnings.
pub async fn run_account(
    app: &WorkflowApplication,
    account: &Account,
    browser_id: &str,
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    sources: &[bezbrowser::InstanceSource],
    now_ms: u64,
) -> Result<(usize, bool, Vec<String>), String> {
    let host = app.host.as_ref().ok_or("workflow host is unavailable")?;
    let store = WorkflowPace { repository: &app.workflows, workflow: WORKFLOW };
    let baselines = baseline::WorkflowBaseline { repository: &app.workflows, workflow: WORKFLOW };
    let mut settled = 0usize;
    let mut warnings = Vec::new();
    let identity = CdpTargetIdentity {
        node_id: host.instance_ref.clone(),
        instance_id: browser_id.to_owned(),
        // Claiming a tab fills the per-tab fields; this value only names the browser.
        browser_context_id: browser_id.to_owned(),
        target_id: "bezbrowser".into(),
    };
    // Each account has its own pace: its pause and its per-chat read times are stored under its profile.
    // `active` is read before the sweep turn is waited for, so it can be a little stale: a run that starts
    // while this tick waits is seen by the next sweep. It only picks the per-chat interval of this sweep
    // (the shorter one for an open run), so a stale list delays or shortens one read at most.
    // The chats this account still works through, queued starts included: they are read first, and their
    // tabs are not closed to make room for another tab.
    let working = protected_chats(&app.workflows, &account.profile).map_err(|error| error.to_string())?;
    let records = session_tick::chat_records(&app.workflows, &account.profile).map_err(|error| error.to_string())?;
    let stored = baselines.load(&account.profile).map_err(|error| error.to_string())?;
    // A new chat has no run on its record until its first read, so its tab is held, and opened again, on its own account.
    let new = work_tabs::awaiting_first_read(&records, &[], stored.as_ref(), now_ms);
    crate::adapters::browser::tab_pins::publish(browser_id, &work_tabs::held(&working, &new), crate::workflows::util::unix_ms());
    let outcome = cron::tick(true, &store, crate::workflows::util::unix_ms, &cron::SWEEP_TURN, mcp, identity, &account.profile, &account.account, &working)
        .await
        .map_err(|error| error.to_string())?;
    let sweep = match outcome {
        cron::Outcome::Off => return Ok((0, false, warnings)),
        cron::Outcome::Paused { until_ms, last_failure } => {
            warnings.push(pace::paused_warning(&account.profile, until_ms, last_failure.as_ref()));
            return Ok((0, false, warnings));
        }
        cron::Outcome::Swept(sweep) => sweep,
    };
    // A paused account keeps its pause, but the chats read successfully in this sweep are still settled
    // (`cron::settles`); the failed reads send nothing and write nothing.
    let paused = cron::paused_after_sweep(&sweep);
    // The first listed sweep of an account stores its chats as the baseline. Those chats keep the
    // first-observation exemption; a chat first seen later is new and its history is read.
    // The baseline holds every listed chat, the ones waiting for their turn included.
    let listed = baseline::listed_chats(&listed_chats(&sweep));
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
            drafts: role_chats::draft_routes(&account.profile, sources),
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
    let new = work_tabs::awaiting_first_read(&records, &to_settle, known.as_ref(), now_ms);
    let needed = work_tabs::held(&working, &new);
    // The chats settled now are held before the settle: the question it hands out must not take their tabs.
    let read: Vec<String> = sweep.found.iter().filter_map(|found| found.chat.clone()).filter(|chat| to_settle.contains(chat)).collect();
    crate::adapters::browser::tab_pins::publish(browser_id, &work_tabs::held(&needed, &read), crate::workflows::util::unix_ms());
    if let Some(chat) = work_tabs::lost(&needed, &discovered, now_ms).filter(|_| !paused) {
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
    // A chat that was not read settles from its stored record alone: one left for a later tick, and a work chat
    // whose tab is closed. No observation, so its run keeps the time limits it already has and a correction
    // that is already decided is sent. A role's answer waits for a read: a person may have written in the chat.
    let unobserved: Result<Option<ConversationSnapshot>, PassiveError> = Ok(None);
    let unread = if paused { Vec::new() } else { work_tabs::unread(&sweep.waiting, &working, &done) };
    for chat in unread.iter().filter(|chat| !role_ids.contains(chat)) {
        let (_, chat_warnings) = settle(app, &definition, account, chat, &unobserved, &runs, now_ms, known.as_ref()).await?;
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
    Ok((settled, true, warnings))
}
