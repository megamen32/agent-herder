use super::Provider;

pub(super) fn available(provider: Provider, bezbrowser: bool) -> &'static [&'static str] {
    const METHODS: &[&str] = &[
        "init",
        "listSessions",
        "getSession",
        "getSessionMessages",
        "getRecoveryBoundary",
        "createSession",
        "sendMessage",
        "cancelTurn",
        "getMessageAttachment",
        "archiveSession",
    ];
    if bezbrowser && matches!(provider, Provider::ChatGpt | Provider::Zai) {
        METHODS
    } else {
        &METHODS[..METHODS.len() - 1]
    }
}

#[test]
fn archive_only_on_verified_transport_and_provider() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        for bez in [false, true] {
            let methods = available(provider, bez);
            assert_eq!(
                methods.contains(&"archiveSession"),
                bez && provider != Provider::DeepSeek
            );
            assert!(methods.contains(&"cancelTurn"));
        }
    }
}
pub(in crate::adapters::browser) fn stored_error(error: std::io::Error) -> super::RpcError {
    match error.kind() {
        std::io::ErrorKind::NotFound => super::RpcError::Missing,
        _ => super::RpcError::Unavailable,
    }
}

pub(super) fn limit(
    value: Option<&serde_json::Value>,
    default: usize,
    cap: usize,
) -> Result<usize, super::RpcError> {
    match value {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| *n > 0)
            .map(|n| n.min(cap as u64) as usize)
            .ok_or(super::RpcError::Invalid),
    }
}
