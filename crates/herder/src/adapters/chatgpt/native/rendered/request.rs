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
    match op {
        "baseline" if bez => args["observeBytes"] = json!(passive::OBSERVE_BYTES),
        "fill" => args["cdpInput"] = json!(true),
        "click" if bez => args["cdpClick"] = json!(true),
        _ => (),
    }
}

pub(in crate::adapters::chatgpt::native) async fn cache_miss(
    reader: &mut ChatGptReader,
    args: &Value,
) -> Result<Value, ChatGptReadError> {
    match args["op"].as_str() {
        Some("read") => display_turn(reader, args).await,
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
