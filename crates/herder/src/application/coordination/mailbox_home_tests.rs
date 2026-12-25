use super::*;
use crate::application::fleet::meshd::wire;
use serde_json::json;

const KEY: &str = "ab56f645792b4e4a0c93745ba5b252f468087b8087447ec06d975e62e1b94504";

#[test]
fn the_variable_names_a_roster_key_or_nothing() {
    for (raw, expected) in [
        (None, Ok(None)),
        (Some(""), Ok(None)),
        (Some("   "), Ok(None)),
        (Some(KEY), Ok(Some(KEY.to_owned()))),
        (Some(&format!("  {KEY}\n")), Ok(Some(KEY.to_owned()))),
        (Some(&KEY[..63]), Err(INVALID)),
        (Some("server-100"), Err(INVALID)),
        (Some(&KEY.to_uppercase()), Err(INVALID)),
    ] {
        assert_eq!(home(raw), expected, "{raw:?}");
    }
}

#[test]
fn an_invalid_value_warns_with_the_variable_name_only() {
    assert!(INVALID_WARNING.contains(VARIABLE));
    assert!(INVALID_WARNING.contains("mail stays on this machine"));
    assert!(!INVALID_WARNING.contains("server-100"));
}

#[test]
fn a_read_that_fails_is_reported_without_effect() {
    for cause in [
        MeshdFailure::Unavailable,
        MeshdFailure::PeerUnknown,
        MeshdFailure::NoService,
        MeshdFailure::SendFailed,
        MeshdFailure::Invalid,
    ] {
        let value = failure("mailbox_read", cause);
        assert_eq!(value["code"], "mail_home_unreachable", "{cause:?}");
        assert_eq!(value["effect"], "none", "{cause:?}");
        assert_eq!(value["reason"], cause.code(), "{cause:?}");
        assert!(value["hint"].as_str().unwrap().contains("nothing was written"), "{cause:?}");
    }
}

#[test]
fn a_write_that_never_left_is_reported_without_effect() {
    for cause in [MeshdFailure::Unavailable, MeshdFailure::PeerUnknown, MeshdFailure::NoService, MeshdFailure::TooLarge] {
        assert_eq!(failure("mailbox_post", cause)["effect"], "none", "{cause:?}");
    }
}

#[test]
fn a_write_that_may_have_arrived_is_unknown_and_says_how_to_retry() {
    for cause in [MeshdFailure::SendFailed, MeshdFailure::Invalid] {
        for tool in ["mailbox_post", "mailbox_join", "goal_set"] {
            let value = failure(tool, cause);
            assert_eq!(value["effect"], "unknown", "{tool} {cause:?}");
            let hint = value["hint"].as_str().unwrap();
            assert!(hint.contains("read the topic before writing again"), "{hint}");
            assert!(hint.contains("same nonce"), "{hint}");
        }
    }
}

#[test]
fn a_refusal_of_the_mail_home_keeps_its_code() {
    let value = failure("mailbox_post", MeshdFailure::Refused("unsupported"));
    assert_eq!(value, json!({"code":"unsupported","effect":"none"}));
}

#[test]
fn a_write_still_running_at_the_mail_home_is_unknown() {
    let cause = MeshdFailure::Refused("fleet_read_deadline");
    assert_eq!(failure("mailbox_post", cause)["effect"], "unknown");
    assert_eq!(failure("mailbox_read", cause)["effect"], "none");
}

#[test]
fn every_mailbox_tool_is_classified_read_or_write_the_same_way() {
    for name in mailbox::TOOLS {
        let read = mailbox::is_read(name);
        assert_eq!(wire::is_read_only(name), read, "meshd {name}");
        assert_eq!(crate::mcp::catalog::coordination_is_read(name, &json!({})), read, "catalog {name}");
    }
}

#[test]
fn an_error_of_the_mail_home_travels_whole() {
    let error = json!({"code":"coordination_unavailable","effect":"unknown"});
    let sealed = seal("mailbox_post", Some(&error)).expect("a mailbox error travels");
    assert_eq!(open(sealed), Err(error.clone()));
    assert_eq!(seal("session_stop", Some(&error)), None, "other tools keep their own codes");
    assert_eq!(seal("mailbox_post", None), None, "nothing to carry");
    for answer in [json!({"posts":[]}), json!({"code":"x"}), json!({(SEALED): {}, "posts": []})] {
        assert_eq!(open(answer.clone()), Ok(answer), "an answer is passed on as it is");
    }
}
