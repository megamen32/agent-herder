/// Free and unlimited; chats that herder creates should not spend paid limits.
const DEFAULT_MODEL: &str = "6.2 Sol Instant";

/// The model label the composer selects before a send. A per-request model wins;
/// otherwise the owner setting `AGENT_HERDER_CHATGPT_MODEL`; otherwise the free
/// Instant model. Empty or `current` keeps the page choice.
pub(super) fn target_model(request: Option<&str>, owner: Option<&str>) -> Option<String> {
    let pick = request.map(str::trim).filter(|m| !m.is_empty())
        .or_else(|| owner.map(str::trim))
        .unwrap_or(DEFAULT_MODEL);
    (!pick.is_empty() && !pick.eq_ignore_ascii_case("current")).then(|| pick.to_owned())
}

#[test]
fn target_model_prefers_request_then_owner_then_instant() {
    for (request, owner, expected) in [
        (None, None, Some(DEFAULT_MODEL)),
        (Some("6.3 Astra"), None, Some("6.3 Astra")),
        (Some("  "), Some("Thinking"), Some("Thinking")),
        (Some("Pro"), Some("Thinking"), Some("Pro")),
        (None, Some(""), None),
        (None, Some("current"), None),
        (Some("current"), Some("Instant"), None),
    ] {
        assert_eq!(target_model(request, owner).as_deref(), expected, "{request:?} {owner:?}");
    }
}
