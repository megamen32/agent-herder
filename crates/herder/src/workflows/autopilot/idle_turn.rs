//! A turn that ended without a single tool call, in an account whose executor works through an app. ChatGPT may see the app
//! and still call nothing, chat after chat (live 26.12.2026). A short word to call now, in the same chat, helps more often than
//! the leader's long correction, and once one call has gone through, the next turns call too.
pub use crate::adapters::chatgpt::autopilot_loop::{CALL_NOW, MAX_IDLE_TURNS};

/// Pure: whether the finished turn is only told to call its tool. `app`: the settings name the app the executor works
/// through. `tools`: whether the turn called anything, when the read knows. `claimed`: the executor called its goal done or blocked.
pub(super) fn repeats(app: bool, tools: Option<bool>, claimed: bool, idle_turns: usize) -> bool {
    app && tools == Some(false) && !claimed && idle_turns < MAX_IDLE_TURNS
}

#[test]
fn table_only_a_turn_known_to_have_called_nothing_is_repeated() {
    for (name, app, tools, claimed, idle_turns, expected) in [
        ("nothing called", true, Some(false), false, 0, true),
        ("the last repeat", true, Some(false), false, MAX_IDLE_TURNS - 1, true),
        ("repeats spent", true, Some(false), false, MAX_IDLE_TURNS, false),
        ("a tool was called", true, Some(true), false, 0, false),
        ("unknown", true, None, false, 0, false),
        ("no app in the settings", false, Some(false), false, 0, false),
        ("the end of the work needs no call", true, Some(false), true, 0, false),
    ] {
        assert_eq!(repeats(app, tools, claimed, idle_turns), expected, "{name}");
    }
}
