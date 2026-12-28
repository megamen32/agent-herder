//! Codex Cloud tests.

use super::decide::*;
use super::types::*;
use crate::{application::codex_cloud::Status, mcp::catalog::DeliveryPeer};
use serde_json::json;

#[test]
fn generic_prompt_preserves_the_target_and_original_request() {
    let launch: Launch = serde_json::from_value(json!({
        "mode":"generic", "repo":"owner/project", "host":"server-a", "path":"/srv/project",
        "name":"fixture", "prompt":"Check a file",
        "sender":{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_fixture"}
    }))
    .unwrap();
    let prompt = generic_prompt(&launch);
    assert!(prompt.contains("Repository: owner/project. Checkout: /srv/project. Host: server-a."));
    assert!(prompt.contains("deploy, live-check the result, then push to main"));
    assert!(prompt.contains("cat > /tmp/herder-gptadmin/client.py <<'HERDER_GPTADMIN_CLIENT'"));
    assert!(prompt.contains("HERDER_GPTADMIN_AUTHORIZATION"));
    assert!(prompt.ends_with("Check a file"));
}

#[test]
fn failed_callback_uses_terminal_outcome_and_available_urls() {
    let job = Job {
        url: "https://chatgpt.com/codex/tasks/task_fixture".into(),
        mode: Mode::Repo,
        account: "fixture-account".into(),
        codex_home: None,
        name: "fixture".into(),
        sender: DeliveryPeer {
            host_id: "claude-web".into(),
            harness: "claude".into(),
            native_session_id: "session_fixture".into(),
        },
        status: Status::Failed,
        poll_at: 0,
        delay: 0,
        message: None,
        delivered: false,
    };
    let reply = callback_message(
        &job,
        "task_fixture",
        "[ERROR] Task failed\nhttps://github.com/owner/repo/pull/42",
        None,
    );
    assert!(reply.contains("Codex fixture (task_fixture) outcome=failed: finished: Task failed"));
    assert!(reply.contains(&job.url));
    assert!(reply.contains("Account: fixture-account"));
    assert!(reply.contains("PR: https://github.com/owner/repo/pull/42"));
}
