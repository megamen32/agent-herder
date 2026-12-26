use super::link::*;
use sha2::{Digest, Sha256};

const URL: &str = "https://relay.gptadmin.bezrabotnyi.com/mcp";
const HEADERS: &str = r#"{"Authorization":"Bearer test-token"}"#;
const BAD_HEADERS: &str = r#"{"Authorization":"Bearer test-token","Bad Header":"x"}"#;
const NO_AUTH_HEADERS: &str = r#"{"X-Trace":"1"}"#;
const PIN: &str = "9545978957bc843a3b82900cc1ee3ab2f9ca97e648c83742b8d00abf24cfc3fc";

/// The mesh config the relay reads.
fn config(url: &str, headers: &str, enabled: Option<bool>) -> String {
    let mut text = String::from(r#"{"mcp":{"servers":{"gptadmin":{"url":""#);
    text.push_str(url);
    text.push_str(r#"","headers":"#);
    text.push_str(headers);
    if let Some(enabled) = enabled {
        text.push_str(r#","enabled":"#);
        text.push_str(if enabled { "true" } else { "false" });
    }
    text.push_str(r#"}}}}"#);
    text
}

/// The pin of a url and its headers: the hash of the exact JSON the config produces.
fn pin(url: &str, headers: &str) -> String {
    let payload = format!("[\"{url}\",{headers}]");
    Sha256::digest(payload.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn the_pin_is_the_hash_of_the_url_and_the_headers() {
    assert_eq!(pin(URL, HEADERS), PIN);
}

#[test]
fn every_reason_is_named() {
    let bad_pin = pin(URL, BAD_HEADERS);
    let no_auth_pin = pin(URL, NO_AUTH_HEADERS);
    let cases = [
        (None, Some("pin"), RelayOffReason::NoPin),
        (Some(config(URL, HEADERS, None)), None, RelayOffReason::NoPin),
        (
            Some(config(URL, HEADERS, None)),
            Some(""),
            RelayOffReason::NoPin,
        ),
        (None, Some("pin"), RelayOffReason::ConfigUnreadable),
        (
            Some("not json".to_owned()),
            Some("pin"),
            RelayOffReason::ConfigInvalid,
        ),
        (
            Some("{}".to_owned()),
            Some("pin"),
            RelayOffReason::ConfigInvalid,
        ),
        (
            Some(config(URL, HEADERS, Some(false))),
            Some("pin"),
            RelayOffReason::SwitchedOff,
        ),
        (
            Some(config(
                "http://relay.gptadmin.bezrabotnyi.com/mcp",
                HEADERS,
                None,
            )),
            Some("pin"),
            RelayOffReason::UrlNotAllowed,
        ),
        (
            Some(config("https://relay.example.com/mcp", HEADERS, None)),
            Some("pin"),
            RelayOffReason::UrlNotAllowed,
        ),
        (
            Some(config(
                "https://user@relay.gptadmin.bezrabotnyi.com/mcp",
                HEADERS,
                None,
            )),
            Some("pin"),
            RelayOffReason::UrlNotAllowed,
        ),
        (
            Some(config(
                "https://relay.gptadmin.bezrabotnyi.com/mcp?tenant=1",
                HEADERS,
                None,
            )),
            Some("pin"),
            RelayOffReason::UrlNotAllowed,
        ),
        (
            Some(config(URL, HEADERS, None)),
            Some("another pin"),
            RelayOffReason::FingerprintMismatch,
        ),
        (
            Some(config(URL, BAD_HEADERS, None)),
            Some(bad_pin.as_str()),
            RelayOffReason::HeaderInvalid,
        ),
        (
            Some(config(URL, NO_AUTH_HEADERS, None)),
            Some(no_auth_pin.as_str()),
            RelayOffReason::MissingAuthorization,
        ),
    ];
    for (text, given, expected) in cases {
        assert_eq!(
            decide(text.as_deref(), given).err(),
            Some(expected),
            "{text:?} with pin {given:?}"
        );
    }
}

#[test]
fn a_matching_pin_opens_the_link() {
    let settings = decide(Some(&config(URL, HEADERS, None)), Some(&pin(URL, HEADERS))).unwrap();
    assert_eq!(settings.url.as_str(), URL);
    assert!(settings.headers.contains_key(reqwest::header::AUTHORIZATION));
}

#[test]
fn no_reason_mentions_a_secret() {
    for reason in [
        RelayOffReason::NoPin,
        RelayOffReason::ConfigUnreadable,
        RelayOffReason::ConfigInvalid,
        RelayOffReason::SwitchedOff,
        RelayOffReason::UrlNotAllowed,
        RelayOffReason::FingerprintMismatch,
        RelayOffReason::HeaderInvalid,
        RelayOffReason::MissingAuthorization,
        RelayOffReason::ClientUnavailable,
    ] {
        let words = reason.as_str();
        for secret in [
            URL,
            HEADERS,
            "Bearer test-token",
            "test-token",
            PIN,
            pin(URL, HEADERS).as_str(),
        ] {
            assert!(!words.contains(secret), "{reason:?} mentions a secret");
        }
    }
}
