//! `session_archive` and `session_unarchive` of an OpenCode session.
use super::*;
use rmcp::model::CallToolResult;

impl OwnerApp {
    pub(super) fn set_archived(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session_ref: &str,
        request_key: &str,
        archived: bool,
    ) -> CallToolResult {
        let result = self.authority.set_archived(
            identity,
            grants,
            &SessionRef(session_ref.to_owned()),
            &self.instance,
            request_key,
            archived,
            |id| {
                let target = SessionAddress {
                    instance: self.instance.clone(),
                    native_session_id: id.to_owned(),
                };
                thread_block_on(herder::adapters::opencode::archive::set_archived(
                    self.interrupt.control.connection(),
                    &target,
                    archived,
                ))
            },
        );
        match result {
            Ok(value) if value["effect"] == "confirmed" => CallToolResult::structured(value),
            Ok(value) => CallToolResult::structured_error(value),
            Err(_) => CallToolResult::structured_error(
                json!({"code":"archive_unavailable","effect":"unknown"}),
            ),
        }
    }
}
