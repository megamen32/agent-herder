pub(super) fn attachment_capability_reason(
    harness: &str,
    transport: Option<&str>,
    methods: [bool; 4],
    advertised: bool,
) -> Option<&'static str> {
    if !matches!(harness, "chatgpt" | "deepseek" | "zai") {
        return Some("unsupported_harness");
    }
    if !matches!(
        transport,
        Some("direct-cdp" | "herder-extension" | "bezbrowser")
    ) {
        return Some("unsupported_transport");
    }
    for (present, reason) in methods.into_iter().zip([
        "missing_init",
        "missing_send_message",
        "missing_get_session",
        "missing_get_session_messages",
    ]) {
        if !present {
            return Some(reason);
        }
    }
    if !advertised {
        return Some("attachments_not_advertised");
    }
    None
}

pub(super) fn handoff_request_refusal(
    ready: bool,
    target_matches: bool,
    empty: bool,
    valid_key: bool,
) -> Option<&'static str> {
    if !ready {
        Some("mutation_not_ready")
    } else if !target_matches {
        Some("target_mismatch")
    } else if empty {
        Some("empty_payload")
    } else if !valid_key {
        Some("invalid_request_key")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automatic_handoff_attachment_capability_reasons() {
        let cases = [
            ("chatgpt", Some("bezbrowser"), [true; 4], true, None),
            (
                "opencode",
                Some("bezbrowser"),
                [true; 4],
                true,
                Some("unsupported_harness"),
            ),
            (
                "chatgpt",
                Some("other"),
                [true; 4],
                true,
                Some("unsupported_transport"),
            ),
            (
                "chatgpt",
                Some("bezbrowser"),
                [false, true, true, true],
                true,
                Some("missing_init"),
            ),
            (
                "chatgpt",
                Some("bezbrowser"),
                [true, false, true, true],
                true,
                Some("missing_send_message"),
            ),
            (
                "chatgpt",
                Some("bezbrowser"),
                [true, true, false, true],
                true,
                Some("missing_get_session"),
            ),
            (
                "chatgpt",
                Some("bezbrowser"),
                [true, true, true, false],
                true,
                Some("missing_get_session_messages"),
            ),
            (
                "chatgpt",
                Some("bezbrowser"),
                [true; 4],
                false,
                Some("attachments_not_advertised"),
            ),
        ];
        let attachment = crate::domain::attachment::InlineAttachment {
            name: "handoff.txt".into(),
            mime_type: "text/plain".into(),
            data_base64: "aGk=".into(),
        };
        let files = [attachment];
        let payload = crate::domain::adapter::SendPayload::new("handoff", &files).unwrap();
        assert_eq!(payload.attachments().len(), 1);
        for (harness, transport, methods, advertised, expected) in cases {
            assert_eq!(
                attachment_capability_reason(harness, transport, methods, advertised),
                expected
            );
        }
    }

    #[test]
    fn handoff_request_refusal_rules() {
        for (ready, target, empty, key, expected) in [
            (true, true, false, true, None),
            (false, true, false, true, Some("mutation_not_ready")),
            (true, false, false, true, Some("target_mismatch")),
            (true, true, true, true, Some("empty_payload")),
            (true, true, false, false, Some("invalid_request_key")),
        ] {
            assert_eq!(handoff_request_refusal(ready, target, empty, key), expected);
        }
    }

}
