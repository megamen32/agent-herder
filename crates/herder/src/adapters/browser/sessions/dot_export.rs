use super::{Config, Page, Provider, RpcError, SessionId, Sessions};
use crate::adapters::chatgpt::dots;
use serde_json::Value;

/// Avoid opening a tab for a regular conversation, child task, or draft.
pub(in crate::adapters::browser) fn dot_room_id(provider: Provider, id: &str) -> Result<&str, RpcError> {
    match provider.parse_id(id)? {
        SessionId::Remote(remote) if provider == Provider::ChatGpt && dots::is_session(remote) => {
            Ok(remote)
        }
        _ => Err(RpcError::Unsupported),
    }
}

impl Sessions {
    pub(in crate::adapters::browser) async fn export_dot(
        &mut self,
        config: &Config,
        id: &str,
    ) -> Result<Value, RpcError> {
        let remote = dot_room_id(config.provider, id)?;
        let Page::ChatGpt(reader) = &mut self.anchor else {
            return Err(RpcError::Unsupported);
        };
        // The native read uses the anchor's account pin and re-verifies the Dot
        // document and room binding, without navigating or sending in that chat.
        reader.dot_archive(remote).await.map_err(RpcError::from)
    }
}

#[test]
fn export_addresses_only_a_dot_room() {
    let dot = format!("dot_{}_{}", "a".repeat(64), "b".repeat(32));
    let routed = format!("chatgpt::{dot}");
    assert_eq!(dot_room_id(Provider::ChatGpt, &routed), Ok(dot.as_str()));
    assert_eq!(dot_room_id(Provider::Zai, &routed), Err(RpcError::Identity));
    for id in ["some-chat", "draft:waiting", "dottask_c"] {
        assert_eq!(dot_room_id(Provider::ChatGpt, id), Err(RpcError::Unsupported));
    }
}
