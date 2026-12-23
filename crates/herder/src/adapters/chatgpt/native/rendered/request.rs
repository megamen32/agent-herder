use super::*;
use crate::adapters::chatgpt::passive;

pub(super) fn mounted_followup(r: &Value) -> bool {
    r["id"].is_string()
        && r["recovery"].is_null()
        && matches!(
            r["op"].as_str(),
            Some("baseline" | "fill" | "click" | "receipt")
        )
}

/// The baseline of a send into a NEW chat (no id, no recovery). It used to list the chats of the account
/// (`GET /conversations`) as the proof of the new chat: a request of ours that ChatGPT answered with 429 (two cooldowns
/// in half an hour, 23.12). The chat is bound by the page script's `conversation` and `prompt` events, or by text and
/// time on the page: the page script gets no permission for the request.
pub(super) fn first_baseline(r: &Value) -> bool {
    r["op"] == "baseline" && r["id"].is_null() && r["recovery"].is_null()
}

pub(in crate::adapters::chatgpt::native) fn prepare(
    args: &mut Value,
    op: &str,
    scope: &str,
    bez: bool,
) {
    args["op"] = json!(op);
    args["scope"] = json!(scope);
    if bez && mounted_followup(args) {
        args["cachePolicy"] = passive::watchdog_cache_policy();
        args["gateDenied"] = json!(true);
    }
    if bez && op == "list" {
        // The list of chats is what the page's sidebar already holds: no `GET /conversations` of ours.
        args["listLocalOnly"] = json!(true);
    }
    if first_baseline(args) {
        args["gateDenied"] = json!(true);
    }
    match op {
        "baseline" if bez => args["observeBytes"] = json!(passive::OBSERVE_BYTES),
        "fill" => args["cdpInput"] = json!(true),
        "click" if bez => args["cdpClick"] = json!(true),
        _ => (),
    }
}

/// Pure: the arguments of a read that falls back to the page's display.
pub(super) fn display_args(args: &Value) -> Value {
    let mut shown = args.clone();
    shown["displayOnly"] = json!(true);
    shown["gateDenied"] = json!(true);
    shown
}

pub(in crate::adapters::chatgpt::native) async fn cache_miss(
    reader: &mut ChatGptReader,
    args: &Value,
) -> Result<Value, ChatGptReadError> {
    match args["op"].as_str() {
        // Whatever asked (the autopilot's snapshot is not `displayOnly`), a read without the page's cached conversation
        // can only show what the page displays.
        Some("read") => display_turn(reader, &display_args(args)).await,
        Some("receipt") => Ok(json!({"id":args["id"],"messageId":null})),
        _ => Err(InvalidResponse),
    }
}

#[test]
fn existing_chat_uses_page_data_without_relaxing_recovery() {
    for op in ["baseline", "fill", "click", "receipt"] {
        let mut r = json!({"id":"existing"});
        prepare(&mut r, op, "scope", true);
        assert_eq!(r["gateDenied"], true);
        assert_eq!(r["cachePolicy"]["mounted"], true);
        r["recovery"] = json!({});
        assert!(!mounted_followup(&r));
        assert!(!mounted_followup(&json!({"op":op,"id":null})));
    }
    assert!(!mounted_followup(&json!({"op":"download","id":"existing"})));
}

#[test]
fn a_read_that_misses_the_cache_falls_back_to_the_display_whoever_asked() {
    let asked = json!({"op":"read","id":"chat","scope":"a","displayOnly":false,"watchdogCacheOnly":false,"cachePolicy":{"mounted":true}});
    let shown = display_args(&asked);
    assert_eq!((shown["displayOnly"].clone(), shown["gateDenied"].clone()), (json!(true), json!(true)));
    assert_eq!((shown["id"].clone(), shown["scope"].clone(), shown["cachePolicy"].clone()), (asked["id"].clone(), asked["scope"].clone(), asked["cachePolicy"].clone()));
    assert_eq!(asked["displayOnly"], json!(false), "the original is not changed");
}

#[test]
fn a_list_through_the_bridge_asks_the_page_not_the_site() {
    let mut r = json!({"id": null});
    prepare(&mut r, "list", "scope", true);
    assert_eq!(r["listLocalOnly"], true);
    let mut r = json!({"id": null});
    prepare(&mut r, "list", "scope", false);
    assert!(r.get("listLocalOnly").is_none(), "another transport keeps its own rules");
    let mut r = json!({"id": "c"});
    prepare(&mut r, "read", "scope", true);
    assert!(r.get("listLocalOnly").is_none());
}

#[test]
fn the_baseline_of_a_new_chat_never_lists_the_chats_of_the_account() {
    for (op, id, recovery, denied) in [
        ("baseline", Value::Null, Value::Null, true),
        ("baseline", Value::Null, json!({"turnId": "t"}), false),
        ("fill", Value::Null, Value::Null, false),
    ] {
        let mut r = json!({"id": id, "recovery": recovery});
        prepare(&mut r, op, "scope", false);
        assert_eq!(r["gateDenied"] == true, denied, "{op} {r}");
    }
    let mut r = json!({"id": Value::Null});
    prepare(&mut r, "baseline", "scope", true);
    assert_eq!(r["gateDenied"], true, "also through a bezbrowser profile");
}
