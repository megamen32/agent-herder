//! Imperative shell of the chat tick. The cron body calls the native `autopilot.tick` kind,
//! which lands in `run_native`: it reads the autopilot settings (`settings`), runs one discovery
//! sweep through `cron::tick`, then settles each discovered chat with `run_once`. Every decision
//! is in `settings`, `tick_loop`, `cron` and `live`; this file only loads, calls and saves.
use super::{
    ChatRecord, DiscoveryEdge,
    ask_run::RunView,
    cron,
    cron_state::WorkflowBackoff,
    edge::{self, WorkflowEdge},
    live,
    live_run::{self, Settled},
    production_ask,
    production_edges::{Chat, Production},
    roles::{self, Reservation},
    settings,
    tick_loop::{self, Account},
};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use crate::workflows::{WorkflowApplication, WorkflowDefinition, WorkflowRepository};
use serde_json::{Value, json};
use std::{io, path::Path, sync::Arc};

/// Saved workflow that owns the minute cron and the chat state records.
pub const WORKFLOW: &str = "autopilot-discovery";
/// Bezbrowser binding; the same variable the browser adapter reads.
pub const BEZBROWSER_ENV: &str = "AHAP_BEZBROWSER_CONFIG";
/// Cron body: one native call into the tick. The trigger is read from `export const on`.
pub const CRON_SOURCE: &str = "export const on = { cron: \"* * * * *\" };\nexport default async function main() {\n  return await autopilot();\n}\n";

/// Pure registration decision with its one write. Autopilot off: returns before touching the
/// store, so no automation exists and no job is admitted every minute.
pub(super) fn register(repository: &WorkflowRepository, enabled: bool) -> io::Result<bool> {
    if !enabled {
        return Ok(false);
    }
    repository.save_source(WORKFLOW, CRON_SOURCE, None)?;
    Ok(true)
}

/// Pure: the startup message for a failed registration. An unreadable settings document keeps
/// autopilot off and must not stop the owner from starting, so the failure is only reported.
pub(super) fn startup_warning(result: &io::Result<bool>) -> Option<String> {
    result.as_ref().err().map(|error| format!("autopilot discovery not registered: {error}"))
}

impl WorkflowApplication {
    /// Registers the minute cron only when the `autopilot.enabled` setting is on.
    pub fn register_autopilot_discovery(&self) -> io::Result<bool> {
        let settings = settings::load().map_err(io::Error::other)?;
        register(&self.workflows, settings.enabled)
    }

    /// Owner startup entry point: runs the registration and returns the warning to print, if any.
    /// Called once per owner start; a change to `autopilot.enabled` takes effect on restart.
    pub fn register_autopilot_discovery_at_startup(&self) -> Option<String> {
        startup_warning(&self.register_autopilot_discovery())
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn startup_registration_table() {
        // (result, expected warning present)
        let cases: Vec<(io::Result<bool>, bool)> = vec![
            (Ok(true), false),
            (Ok(false), false),
            (Err(io::Error::other("corrupt document")), true),
        ];
        for (result, warns) in cases {
            assert_eq!(startup_warning(&result).is_some(), warns, "{result:?}");
        }
        let message = startup_warning(&Err(io::Error::other("corrupt document"))).unwrap();
        assert!(message.contains("corrupt document"));
    }
}

/// Effect: the native `autopilot.tick` call. Returns before any read or write when autopilot is off.
pub async fn run_native(app: &WorkflowApplication, now_ms: u64) -> Result<Value, String> {
    let settings = settings::load()?;
    if !settings.enabled {
        return Ok(Value::Null);
    }
    let accounts = settings.accounts;
    if accounts.is_empty() {
        return Ok(json!({"chats": 0, "warnings": settings.warnings}));
    }
    let path = std::env::var(BEZBROWSER_ENV).map_err(|_| format!("{BEZBROWSER_ENV} is not set"))?;
    let binding = crate::application::browser_mcp::load(Path::new(&path))?;
    let host = app.host.as_ref().ok_or("workflow host is unavailable")?;
    let identity = CdpTargetIdentity {
        node_id: host.instance_ref.clone(),
        instance_id: binding.browser_id.clone(),
        // Claiming a tab fills the per-tab fields; this value only names the browser.
        browser_context_id: binding.browser_id.clone(),
        target_id: "bezbrowser".into(),
    };
    let pairs: Vec<(String, String)> =
        accounts.iter().map(|account| (account.profile.clone(), account.account.clone())).collect();
    let store = WorkflowBackoff { repository: &app.workflows, workflow: WORKFLOW };
    // Jitter is zero: the sweep runs at most once per cron minute anyway.
    let Some(sweep) =
        cron::tick(true, &store, now_ms, 0, binding.mcp.clone(), identity.clone(), &pairs)
            .await
            .map_err(|error| error.to_string())?
    else {
        return Ok(json!({"chats": 0, "sweep": false, "warnings": settings.warnings}));
    };
    let definition = selected(&app.workflows)?;
    let runs = production_ask::run_views(app)?;
    let mut settled = 0usize;
    for found in &sweep.found {
        let (Some(chat), Some(account)) =
            (&found.chat, accounts.iter().find(|account| account.profile == found.profile))
        else {
            continue;
        };
        settle(app, &definition, account, &binding.mcp, &identity, chat, &found.result, &runs, now_ms)
            .await?;
        settled += 1;
    }
    Ok(json!({"chats": settled, "sweep": true, "warnings": settings.warnings}))
}

fn selected(repository: &WorkflowRepository) -> Result<WorkflowDefinition, String> {
    let file = repository.read().map_err(|error| error.to_string())?;
    file.workflows
        .into_iter()
        .find(|item| item.name == WORKFLOW)
        .ok_or_else(|| format!("{WORKFLOW} is not registered"))
}

/// Effect: the reservations of every other chat record, as the CAS save sees them.
fn other_reservations(repository: &WorkflowRepository, own_key: &str) -> io::Result<Vec<Reservation>> {
    let file = repository.read()?;
    Ok(file
        .state
        .iter()
        .filter(|state| !(state.workflow == WORKFLOW && state.key == own_key))
        .filter_map(|state| roles::reservation_entry(&state.key, &state.value, state.secret))
        .collect())
}

/// Effect: one chat. Re-drives asks that never got a run, then runs one CAS step over the
/// observation of the chat's already-open tab.
#[allow(clippy::too_many_arguments)]
async fn settle(
    app: &WorkflowApplication,
    definition: &WorkflowDefinition,
    account: &Account,
    mcp: &Arc<dyn BrowserMcp + Send + Sync>,
    identity: &CdpTargetIdentity,
    chat: &str,
    reading: &Result<Option<ConversationSnapshot>, PassiveError>,
    runs: &[RunView],
    now_ms: u64,
) -> Result<Settled, String> {
    let edge = WorkflowEdge {
        application: app,
        selected: definition.clone(),
        profile: &account.profile,
        chat,
    };
    let production = Production {
        chat: Chat {
            mcp: mcp.clone(),
            identity: identity.clone(),
            profile: account.profile.clone(),
            account: account.account.clone(),
            chat: chat.to_owned(),
        },
        app,
        workflow: WORKFLOW,
    };
    let (record, _): (ChatRecord, _) = edge
        .load(&account.profile, chat)
        .map_err(|error| error.to_string())?;
    // A failed admission leaves the intent pending; the next tick tries it again.
    let _ = live::execute(&production, &tick_loop::redrive_asks(&record.runtime.pending, runs)).await;
    let others = other_reservations(&app.workflows, &edge::key(&account.profile, chat))
        .map_err(|error| error.to_string())?;
    let candidate = account.reservation();
    let callback = account.callback.as_deref();
    live_run::run_once(true, &edge, &production, &account.profile, chat, now_ms, |record| {
        tick_loop::observe(record, reading, &candidate, &others, callback, runs, 0)
    })
    .await
    .map_err(|error| error.to_string())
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
}
