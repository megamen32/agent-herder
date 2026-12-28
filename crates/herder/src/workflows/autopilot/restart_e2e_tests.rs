//! What a restart of herder does to the job of a chat run.
use super::chat_delivery_e2e_tests::{CHAT, Owner, application, record, reopened};
use super::chat_run;
use crate::application::automation_jobs::JobState;
use std::sync::Arc;

/// Live 26.12.2026 18:28: herder restarted while the jobs of two paused chats were looking at their chat. Each came back as
/// failed, so the tick took the run for lost and told its owner that the work was interrupted. A look only reads the chat
/// record: after a restart it is asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_in_the_middle_of_a_look_does_not_end_the_chat_run() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = application(directory.path(), &Arc::new(Owner::default()));
    let start = record(&app).active.unwrap().start;
    let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = cut.clone();
    app.immediate_test_effect = Some(Arc::new(move || {
        seen.store(true, std::sync::atomic::Ordering::SeqCst);
        panic!("herder stops in the middle of a look");
    }));
    let app = Arc::new(app);
    let run = app
        .start_run_with_request_key(chat_run::CHAT_RUN.into(), chat_run::CHAT_RUN_SOURCE.into(), chat_run::args("maha", CHAT, &start), None, Some(start.manual_key.clone()))
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while !cut.load(std::sync::atomic::Ordering::SeqCst) { tokio::task::yield_now().await; }
    }).await.expect("the job looks at its chat");
    assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().state, JobState::Running);
    drop(app);

    let app = reopened(directory.path(), &Arc::new(Owner::default()), &Arc::default());
    let state = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            app.tick();
            let job = app.jobs.get(&run.id).unwrap().unwrap();
            if job.state.terminal() && job.state != JobState::Interrupted || job.state == JobState::Waiting { return (job.state, job.error); }
            tokio::task::yield_now().await;
        }
    }).await.expect("the job goes on");
    assert_eq!(state, (JobState::Waiting, None), "the job rests again");
}
