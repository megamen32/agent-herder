use super::*;
use serde_json::json;

#[test]
fn failed_provider_keeps_its_last_good_rows() {
    let old = vec![json!({"id":"old"})];
    let new = vec![json!({"id":"new"})];
    assert_eq!(provider_rows(Some(&old), Err(())), &old);
    assert_eq!(provider_rows(Some(&old), Ok(&new)), &new);
    assert!(provider_rows(None, Err(())).is_empty());
}

#[test]
fn detail_read_policy_preserves_exact_browser_reads_and_codex_fallbacks() {
    for quick in [true, false] {
        assert_eq!(
            detail_plan("alias", quick, true),
            DetailPlan {
                list: ListRead::None,
                direct_first: true,
                models: false,
                metrics: false,
                enrich: false,
                children: !quick
            }
        );
    }
    assert_eq!(
        detail_plan("minimax-code", true, false).list,
        ListRead::None
    );
    assert_eq!(
        detail_plan("codex", true, false).list,
        ListRead::SnapshotOrNative
    );
    assert_eq!(detail_plan("codex", false, false).list, ListRead::List);
    assert!(!detail_plan("codex", true, false).direct_first);
    assert!(detail_plan("zcode", true, false).direct_first);
    assert!(!detail_plan("codex", true, false).models);
    assert!(detail_plan("claude", false, false).metrics);
}

#[test]
fn stale_cache_shares_refresh_and_keeps_old_rows() {
    assert!(start_refresh(None, false, 10, 5));
    assert!(!start_refresh(None, true, 10, 5));
    assert!(!start_refresh(Some(1), true, 10, 5));
    assert!(start_refresh(Some(1), false, 10, 5));
    assert_eq!(
        cache_action(None, false, 10, 5),
        CacheAction::WaitForRefresh
    );
    assert_eq!(
        cache_action(Some(1), false, 10, 5),
        CacheAction::ServeAndRefresh
    );
    assert_eq!(cache_action(Some(1), true, 10, 5), CacheAction::Serve);
    assert_eq!(cache_action(Some(9), false, 10, 5), CacheAction::Serve);
    assert!(!discover(true, false, Some(false)));
    assert!(discover(true, true, Some(false)));
    assert!(discover(true, false, None));
}

#[test]
fn projection_filters_without_changing_native_rows() {
    let rows = vec![
        json!({"id":"a","harness":"codex","status":"idle","cwd":"/old","hostId":"old"}),
        json!({"id":"b","harness":"claude","status":"idle","cwd":"/other"}),
    ];
    let places = [("a", "new", "/new")];
    let projected = project(&rows, &places);
    assert_eq!(rows[0]["cwd"], "/old");
    assert_eq!(projected[0]["hostId"], "new");
    assert_eq!(projected[1], rows[1]);
    assert_eq!(
        filter(&projected, Some("codex"), Some("idle"), Some("/new")).len(),
        1
    );
    assert!(projection_stale(Some(9), 10, 10, 50));
    assert!(!projection_stale(Some(10), 10, 60, 50));
}

#[test]
fn live_empty_null_fallback_and_logical_turns() {
    let unavailable = history(
        "claude", "claude", "alias", "native", "auto", 3, None, None, None,
    );
    assert!(unavailable.warning.unwrap().contains("claude:native"));
    let empty = vec![];
    assert_eq!(
        history(
            "opencode",
            "s",
            "s",
            "s",
            "auto",
            3,
            Some(Ok(&empty)),
            None,
            None
        )
        .source,
        "acp-load"
    );
    assert!(
        history("opencode", "s", "s", "s", "auto", 3, None, None, None)
            .warning
            .unwrap()
            .contains("No readable history")
    );
    let messages = vec![
        json!({"role":"user","id":"1"}),
        json!({"role":"assistant"}),
        json!({"role":"user","id":"2"}),
        json!({"role":"tool"}),
        json!({"role":"user","id":"3"}),
    ];
    let result = history(
        "claude",
        "s",
        "s",
        "s",
        "auto",
        2,
        Some(Err("offline")),
        Some(Ok(&messages)),
        None,
    );
    assert_eq!(result.source, "session-convert");
    assert_eq!(result.messages.len(), 3);
    assert!(result.warning.unwrap().contains("offline"));
    let browser = history(
        "chatgpt",
        "s",
        "s",
        "s",
        "auto",
        3,
        Some(Ok(&empty)),
        None,
        None,
    );
    assert_eq!(browser.source, "live-cache");
    assert!(browser.warning.is_some());
}

#[test]
fn details_and_native_lineage_contract() {
    let cached = json!({"id":"profile:child","harness":"codex","meta":{"nativeSessionId":"child","parentThreadId":"root","agentRole":"worker"}});
    assert_eq!(
        select_session(
            "codex",
            "child",
            true,
            false,
            None,
            std::slice::from_ref(&cached)
        ),
        Some(&cached)
    );
    assert_eq!(
        select_session("missing", "x", false, false, None, &[]),
        None
    );
    let result = lineage("codex", &cached, None);
    assert_eq!(result["parentId"], "codex:root");
    assert_eq!(result["role"], "worker");
    assert_eq!(lineage("claude", &cached, None)["kind"], "external");
}

#[test]
fn converted_messages_preserve_tool_and_text_views() {
    let message = json!({"id":"m", "role":"assistant", "parts":[{"type":"text","text":" hello "}, {"type":"image"}, {"type":"tool_result","name":"Bash","content":"ok","isError":false}]});
    let view = message_view(&message);
    assert_eq!(view["text"], "hello \n[image]");
    assert_eq!(view["parts"][2]["output"], "ok");
    assert_eq!(
        message_view(
            &json!({"id":"t","role":"assistant","parts":[{"type":"tool_result","content":"ok"}]})
        )["role"],
        "tool"
    );
}

#[test]
fn child_records_and_native_children_are_deduplicated_by_native_key() {
    let records =
        vec![json!({"sessionKey":"codex:child","provider":"codex","nativeSessionId":"child"})];
    let native = vec![
        json!({"id":"alias","meta":{"nativeSessionId":"child"}}),
        json!({"id":"other"}),
    ];
    let keys = child_keys("codex", &records, &native, false);
    assert_eq!(keys, vec!["codex:child", "codex:other"]);
    assert!(child_keys("codex", &records, &native, true).is_empty());
}
