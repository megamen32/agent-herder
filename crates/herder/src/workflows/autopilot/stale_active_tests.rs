//! The stale-start clear on a real store: one tempdir, one profile, two chats with no open tab.
//! The dead run is cleared; the live run keeps its roles. The decisions are table-tested in
//! `stale_active`; this file checks only that the shell applies them to the stored records.
use crate::application::automation_jobs::JobState;
use crate::workflows::WorkflowApplication;
use crate::workflows::autopilot::{
    Active, ChatRecord, Start, edge,
    roles::Reservation,
    tick_edge::{WORKFLOW, clear_stale_active},
};

const PROFILE: &str = "maha";

fn start(key: &str) -> Start {
    Start {
        command_id: format!("cmd-{key}"),
        manual_key: key.into(),
        hint: None,
        goal: None,
        preceding: vec![],
        previous_answer: None,
        blocked_reason: None,
        moves: 0,
    }
}

fn reservation(chat: &str) -> Reservation {
    Reservation {
        worker: format!("{chat}-worker"),
        summarizer: format!("{chat}-summarizer"),
        leader: format!("{chat}-leader"),
    }
}

/// Stores the record of `chat` as admission leaves it: an active start with its run and roles.
fn save_active(app: &WorkflowApplication, revision: u64, chat: &str, run_id: &str) {
    let (record, token) =
        edge::load_chat(&app.workflows, WORKFLOW, PROFILE, chat, Some(revision)).unwrap();
    let next = ChatRecord {
        version: record.version + 1,
        active: Some(Active {
            start: start(chat),
            off_requested: false,
            run_id: Some(run_id.into()),
        }),
        roles: Some(reservation(chat)),
        ..record
    };
    assert!(edge::save_chat(&app.workflows, WORKFLOW, &next, token, Some(revision)).unwrap());
}

fn stored(app: &WorkflowApplication, revision: u64, chat: &str) -> ChatRecord {
    edge::load_chat(&app.workflows, WORKFLOW, PROFILE, chat, Some(revision))
        .unwrap()
        .0
}

#[test]
fn autopilot_stale_active_clear_releases_a_dead_run_and_keeps_a_live_one() {
    let tmp = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&tmp.path().join("owner.db")).unwrap();
    let selected = app
        .workflows
        .save_source(WORKFLOW, "async function main() { return 1; }", Some(0))
        .unwrap();
    let dead = app.jobs.start("workflow", "dead-run", None).unwrap();
    app.jobs
        .update(&dead.id, |job| job.state = JobState::Failed)
        .unwrap();
    let live = app.jobs.start("workflow", "live-run", None).unwrap();
    app.jobs
        .update(&live.id, |job| job.state = JobState::Running)
        .unwrap();
    save_active(&app, selected.revision, "dead-chat", &dead.id);
    save_active(&app, selected.revision, "live-chat", &live.id);

    let cleared = clear_stale_active(&app, PROFILE, 10_000_000).unwrap();
    assert_eq!(cleared, vec!["dead-chat".to_owned()]);

    let released = stored(&app, selected.revision, "dead-chat");
    assert!(released.active.is_none());
    assert!(released.roles.is_none());
    let kept = stored(&app, selected.revision, "live-chat");
    assert_eq!(
        kept.active
            .as_ref()
            .and_then(|active| active.run_id.as_deref()),
        Some(live.id.as_str())
    );
    assert_eq!(kept.roles, Some(reservation("live-chat")));

    // A second sweep finds nothing left to clear: the live run is still alive.
    assert!(
        clear_stale_active(&app, PROFILE, 10_000_000)
            .unwrap()
            .is_empty()
    );
}
