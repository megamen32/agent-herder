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
