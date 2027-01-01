//! `session_archive` and `session_unarchive` of an OpenCode session.
use super::*;
use rmcp::model::CallToolResult;

impl OwnerApp {
    /// The authority gate and the reply of OpenCode are waited for off the
    /// runtime: the core may have a single runtime thread.
    pub(super) async fn set_archived(
        &self,
        identity: &ConnectionIdentity,
        grants: Vec<Grant>,
        session_ref: &str,
        request_key: &str,
        archived: bool,
    ) -> CallToolResult {
        let authority = self.authority.clone();
        let connection = self.interrupt.control.connection().clone();
        let (identity, instance) = (identity.clone(), self.instance.clone());
        let (session, key) = (SessionRef(session_ref.to_owned()), request_key.to_owned());
        let admission = herder::mcp::transport::retain_admission();
        let result = tokio::task::spawn_blocking(move || {
            let _admission = admission;
            authority.set_session_visibility(&identity, &grants, &session, &instance, &key, archived, |id| {
                let target = SessionAddress {
                    instance: instance.clone(),
                    native_session_id: id.to_owned(),
                };
                block_on(herder::adapters::opencode::archive::set_archived(&connection, &target, archived))
            })
        })
        .await;
        match result {
            Ok(Ok(value)) if value["effect"] == "confirmed" => CallToolResult::structured(value),
            Ok(Ok(value)) => CallToolResult::structured_error(value),
            _ => CallToolResult::structured_error(
                json!({"code":"archive_unavailable","effect":"unknown"}),
            ),
        }
    }
}
