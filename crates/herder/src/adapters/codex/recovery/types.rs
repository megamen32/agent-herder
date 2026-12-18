use super::*;
pub(super) struct StaticResponsesRoute {
    pub(super) credential: RecoveryCredential,
    pub(super) bearer: String,
}

impl StaticResponsesRoute {
    pub(super) fn overrides(self, saved_provider: &str) -> Value {
        let prefix = format!("model_providers.{saved_provider}");
        let fields = [
            ("name", json!("Codex recovery route")),
            ("base_url", json!(self.credential.endpoint)),
            ("wire_api", json!("responses")),
            ("experimental_bearer_token", json!(self.bearer)),
            ("requires_openai_auth", json!(false)),
            ("supports_websockets", json!(false)),
            ("request_max_retries", json!(0)),
            ("stream_max_retries", json!(0)),
        ];
        Value::Object(
            fields
                .into_iter()
                .map(|(field, value)| (format!("{prefix}.{field}"), value))
                .collect::<Map<_, _>>(),
        )
    }
}

pub(super) struct RecoveryObservation {
    pub(super) boundary: RecoveryBoundary,
    pub(super) root_turn_id: Option<String>,
    pub(super) unloaded: bool,
    pub(super) effort: Option<String>,
}

impl RecoveryObservation {
    pub(super) fn same_work(&self, other: &Self) -> bool {
        self.boundary == other.boundary && self.root_turn_id == other.root_turn_id
    }

    pub(super) fn matches_thread(&self, thread: &Value, thread_id: &str) -> bool {
        let lineage = thread_lineage(thread, thread_id);
        let ancestors = &self.boundary.ancestors;
        match (lineage, ancestors.first(), ancestors.last()) {
            (Some(ThreadLineage::Root), None, None) => true,
            (
                Some(ThreadLineage::Spawned {
                    parent,
                    session,
                    depth,
                }),
                Some(direct),
                Some(root),
            ) => {
                parent == direct.address.native_session_id
                    && depth == ancestors.len() as u64
                    && (session == thread_id || session == root.address.native_session_id)
            }
            _ => false,
        }
    }
}
