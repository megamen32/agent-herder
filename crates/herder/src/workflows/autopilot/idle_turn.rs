//! A turn that ended without a single tool call, in an account whose executor works through an app. ChatGPT may see the app
//! and still call nothing, chat after chat (live 26.12.2026). A short word to call now, in the same chat, helps more often than
//! the leader's long correction, and once one call has gone through, the next turns call too.
pub use crate::adapters::chatgpt::autopilot_loop::CALL_NOW;

/// Pure: whether a known no-call turn should be told to call its tool. `tools`: whether the turn called anything,
/// when the read knows. `claimed`: the executor called its goal done or blocked.
pub(super) fn repeats(tools: Option<bool>, claimed: bool, _idle_turns: usize) -> bool {
    tools == Some(false) && !claimed
}

#[test]
fn table_only_a_turn_known_to_have_called_nothing_is_repeated() {
    for (name, tools, claimed, idle_turns, expected) in [
        ("nothing called", Some(false), false, 0, true),
        ("many repeats remain retries", Some(false), false, usize::MAX, true),
        ("a tool was called", Some(true), false, 0, false),
        ("unknown", None, false, 0, false),
        ("the end of the work needs no call", Some(false), true, 0, false),
    ] {
        assert_eq!(repeats(tools, claimed, idle_turns), expected, "{name}");
    }
}
