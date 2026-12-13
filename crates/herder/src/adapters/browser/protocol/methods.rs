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
