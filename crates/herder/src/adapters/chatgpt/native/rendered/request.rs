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
