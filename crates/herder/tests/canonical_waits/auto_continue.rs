// Auto-continue rides the stall watchdog tick: a finished turn that did not
// report completion is continued at once, without an interrupt.
use super::*;
use herder::{
    application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt},
    mcp::transport::ApplicationFuture,
};

#[path = "auto_continue/case.rs"]
mod case;
#[path = "auto_continue/doubles.rs"]
mod doubles;
#[path = "auto_continue/run.rs"]
mod run;
use case::Case;
use doubles::{Browser, Page, Recording};
use run::run;

#[tokio::test]
async fn auto_continue_sends_continue_until_the_turn_reports_completion() {
    run(Case::Continue).await;
    run(Case::Stalled).await;
}

#[tokio::test]
async fn auto_continue_completes_with_the_real_answer_when_asked_what_to_continue() {
    run(Case::Unclear).await;
}

#[tokio::test]
async fn auto_continue_ends_a_chatgpt_turn_that_answered_without_continuing_it() {
    run(Case::ChatGptAnswered).await;
}

#[tokio::test]
async fn auto_continue_reports_a_finished_opencode_answer_at_once() {
    run(Case::LoopFinished).await;
}

#[tokio::test]
async fn auto_continue_leaves_a_chat_sent_to_a_week_ago_alone_and_reports_its_answer() {
    run(Case::Old).await;
}

#[tokio::test]
async fn auto_continue_queues_behind_a_busy_gate_instead_of_missing_every_check() {
    run(Case::Starved).await;
}

#[tokio::test]
async fn auto_continue_continues_a_turn_that_finished_between_two_checks() {
    run(Case::Missed).await;
}

#[tokio::test]
async fn auto_continue_continues_once_after_a_long_run_without_a_snapshot() {
    run(Case::Blind).await;
}

#[tokio::test]
async fn auto_continue_goes_on_after_an_unproven_continuation_when_the_page_moves() {
    run(Case::Unproven).await;
}

#[tokio::test]
async fn auto_continue_leaves_a_session_the_autopilot_holds_alone() {
    run(Case::AutopilotHeld).await;
}

/// The holds live in the process, so a restart is a new process: the test runs itself again with the
/// runtime settings the operator saved.
#[tokio::test]
async fn auto_continue_leaves_an_autopilot_role_alone_right_after_a_restart() {
    const CHILD: &str = "HERDER_TEST_AUTOPILOT_RESTART";
    if std::env::var_os(CHILD).is_some() {
        return run(Case::AutopilotRestarted).await;
    }
    let role = Owner::new("auto").session.clone();
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("harness-runtime-settings.json");
    let account = serde_json::json!({"profile": "p", "account": "a", "worker": "w", "summarizer": role, "leader": "l"});
    let document = serde_json::json!({"autopilot": {"enabled": true, "accounts": [account]}});
    std::fs::write(&settings, document.to_string()).unwrap();
    let restarted = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["auto_continue_leaves_an_autopilot_role_alone_right_after_a_restart", "--nocapture"])
        .env(CHILD, "1")
        .env("AGENT_HERDER_RUNTIME_SETTINGS_PATH", &settings)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&restarted.stdout) + String::from_utf8_lossy(&restarted.stderr);
    assert!(restarted.status.success() && output.contains("1 passed"), "{output}");
}

#[tokio::test]
async fn auto_continue_continues_a_claude_ai_parents_run() {
    run(Case::CloudParent).await;
}

#[tokio::test]
async fn auto_continue_settles_a_flapping_page_probe_from_history() {
    run(Case::Flaps).await;
}

#[tokio::test]
async fn auto_continue_repeated_markdown_failure_does_not_complete() {
    run(Case::RepeatedFailure).await;
}

#[tokio::test]
async fn auto_continue_reports_to_parent_without_owner_gate() {
    run(Case::Limit).await;
    run(Case::Question).await;
}

#[tokio::test]
async fn auto_continue_stays_out_without_notify_parent_or_when_stopped() {
    run(Case::Unattributed).await;
    run(Case::Off).await;
    run(Case::Held).await;
    run(Case::Resting).await;
    run(Case::Retry).await;
    run(Case::OffAfterRefusal).await;
    run(Case::LostAck).await;
}

#[tokio::test]
async fn auto_continue_keeps_going_on_new_answers_and_gives_up_after_eight_attempts() {
    run(Case::Progress).await;
    run(Case::GivesUp).await;
}
