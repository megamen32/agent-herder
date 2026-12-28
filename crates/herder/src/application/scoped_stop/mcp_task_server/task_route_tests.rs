//! Task routing tests.

use super::task_eligible;

#[test]
fn legacy_and_flat_mutations_share_task_handling() {
    for tool in ["create", "session_create", "deliver", "deliver_message"] {
        assert!(task_eligible(tool), "{tool}");
    }
    assert!(!task_eligible("session_list"));
}
