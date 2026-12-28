//! Where a chat is read, and the failure of one step of a read, named in the log.
use super::RpcError;

/// A read of a chat that no tab is bound to ended on the anchor, which shows another page: it cannot be answered from
/// here (live 24.12: 244 lines in six minutes, with no cause).
pub(super) fn anchor_failed(error: RpcError) -> RpcError {
    if error == RpcError::Unavailable {
        super::super::cause::note("chat_not_on_the_anchor");
    }
    crate::adapters::chatgpt::diag_emit(&format!("chatgpt read step=anchor_messages error={error:?}"));
    error
}

/// Pure: whether a chat is read through a tab of its own. A chat without a tab on record (known only from the account's
/// lists, or bound under another identity of this browser) is opened too where tabs can be opened: the anchor shows another
/// page, and four tries on it held the serial runner for 9-21 s per chat and never read one (live 25.12, 39 chats).
pub(super) fn own_tab(saved: Option<&str>, anchor: &str, can_open: bool) -> bool {
    saved.map_or(can_open, |target| target != anchor)
}

#[test]
fn table_a_chat_is_read_on_the_anchor_only_when_that_is_its_tab_or_no_tab_can_be_opened() {
    for (saved, can_open, own) in [(Some("a"), true, false), (Some("b"), true, true), (Some("b"), false, true), (None, true, true), (None, false, false)] {
        assert_eq!(own_tab(saved, "a", can_open), own, "{saved:?} {can_open}");
    }
}
