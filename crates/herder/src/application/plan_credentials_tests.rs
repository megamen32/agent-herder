use super::*;
use serde_json::json;

fn entry(id: &str, token: Option<&str>) -> Entry {
    Entry {
        id: id.into(),
        token: token.map(str::to_owned),
        account: None,
    }
}

#[test]
fn dedupe_keeps_the_first_source_of_each_token() {
    let rows = dedupe(vec![
        Credential {
            backend_id: "key-1".into(),
            token: "t1".into(),
            account: None,
            primary: true,
        },
        Credential {
            backend_id: "key-2".into(),
            token: "t1".into(),
            account: None,
            primary: false,
        },
        Credential {
            backend_id: "key-3".into(),
            token: "t2".into(),
            account: None,
            primary: false,
        },
    ]);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].primary);
    assert!(!rows[1].primary);
    assert_eq!(rows[1].token, "t2");
    assert_eq!(dedupe(vec![]), vec![]);
}

#[test]
fn the_pool_is_capped_and_never_loses_the_primary() {
    let rows = dedupe((0..MAX_ACCOUNTS + 4).map(|i| Credential {
        backend_id: format!("key-{i}"),
        token: format!("t{i}"),
        account: None,
        primary: i == 0,
    }).collect());
    assert_eq!(rows.len(), MAX_ACCOUNTS);
    assert!(rows[0].primary);
}

#[test]
fn omni_rows_prefer_the_access_token_then_the_api_key() {
    let rows = omni_entries(&[
        ("a".into(), Some("  ".into()), Some("api-a".into())),
        ("b".into(), Some("tok-b".into()), None),
        ("c".into(), None, None),
        ("d".into(), None, Some("api-d".into())),
    ]);
    for (row, token) in rows.iter().zip([Some("api-a"), Some("tok-b"), None, Some("api-d")]) {
        assert_eq!(row.token.as_deref(), token);
    }
    assert_eq!(omni_entries(&[]), vec![]);
}

#[test]
fn ocx_entries_skip_deleted_accounts_and_keep_the_credential() {
    let raw = json!({
        "chatgpt-1": {"credential": {"accessToken": "tok-1", "chatgptAccountId": "acc-1"}},
        "chatgpt-2": {"deletedAt": "2026-12-01T00:00:00Z", "generation": 2},
        "chatgpt-3": {"credential": {"accessToken": "tok-3"}},
    });
    let rows = ocx_entries(&raw);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].token.as_deref(), Some("tok-1"));
    assert_eq!(rows[0].account.as_deref(), Some("acc-1"));
    assert_eq!(rows[1].account, None);
    assert_eq!(ocx_entries(&json!(null)), vec![]);
    assert_eq!(ocx_entries(&json!({"a": {}})).len(), 1);
}

#[test]
fn chatgpt_account_comes_from_the_jwt_claims() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let payload = URL_SAFE_NO_PAD
        .encode(br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acc-9"}}"#);
    let token = format!("hdr.{payload}.sig");
    assert_eq!(chatgpt_account(&token).as_deref(), Some("acc-9"));
    assert_eq!(chatgpt_account("not-a-jwt"), None);
    assert_eq!(chatgpt_account("a.b.c"), None);
}

#[test]
fn missing_account_ids_are_filled_from_the_token() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let payload = URL_SAFE_NO_PAD
        .encode(br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acc-9"}}"#);
    let rows = with_chatgpt_accounts(vec![Credential {
        backend_id: "key-1".into(),
        token: format!("h.{payload}.s"),
        account: None,
        primary: true,
    }]);
    assert_eq!(rows[0].account.as_deref(), Some("acc-9"));
    let kept = with_chatgpt_accounts(vec![Credential {
        backend_id: "key-2".into(),
        token: "t".into(),
        account: Some("already".into()),
        primary: false,
    }]);
    assert_eq!(kept[0].account.as_deref(), Some("already"));
}

#[test]
fn glm_pool_puts_the_herder_key_first_and_dedupes_store_keys() {
    let rows = collect_glm(
        Some("own".into()),
        vec![entry("o1", Some("own")), entry("o2", Some("store-2"))],
    );
    assert_eq!(rows.len(), 2);
    assert!(rows[0].primary);
    assert_eq!(rows[1].backend_id, backend_id("key", "store-2"));
    assert!(rows.iter().all(|r| r.account.is_none()));
    // No herder key: every store account is a non-primary pool member.
    let rows = collect_glm(None, vec![entry("o1", Some("s1")), entry("o2", Some("s2"))]);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| !r.primary));
}

#[test]
fn codex_pool_chains_cli_then_routers_and_skips_empty_entries() {
    let rows = collect_codex(
        Some(Entry {
            id: "cli".into(),
            token: Some("cli-tok".into()),
            account: Some("acc-cli".into()),
        }),
        vec![entry("o1", Some("omni-tok")), entry("o2", None)],
        ocx_entries(&json!({
            "chatgpt-1": {"credential": {"accessToken": "ocx-tok", "chatgptAccountId": "acc-1"}},
            "chatgpt-2": {"deletedAt": "2026-12-01T00:00:00Z"},
            "chatgpt-3": {"credential": {"accessToken": "omni-tok"}},
        })),
    );
    let tokens: Vec<_> = rows.iter().map(|r| r.token.as_str()).collect();
    assert_eq!(tokens, ["cli-tok", "omni-tok", "ocx-tok"]);
    assert_eq!(rows[0].account.as_deref(), Some("acc-cli"));
    assert_eq!(rows[1].account, None);
    // The OpenCodex copy of an already-seen token adds nothing.
    assert_eq!(rows.iter().filter(|r| r.token == "omni-tok").count(), 1);
}

#[test]
fn sqlite_store_reads_only_active_provider_rows() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE provider_connections(id TEXT, provider TEXT, is_active INTEGER, priority INTEGER, access_token TEXT, api_key TEXT);
         INSERT INTO provider_connections VALUES ('g1','glm',1,0,NULL,'k-g1');
         INSERT INTO provider_connections VALUES ('g2','glm',0,1,NULL,'k-off');
         INSERT INTO provider_connections VALUES ('c1','codex',1,0,'tok-c1',NULL);
         INSERT INTO provider_connections VALUES ('m1','minimax',1,2,NULL,'k-m');",
    )
    .unwrap();
    let glm = load(&db, "glm").unwrap();
    assert_eq!(glm.len(), 1);
    assert_eq!(glm[0].token.as_deref(), Some("k-g1"));
    let codex = load(&db, "codex").unwrap();
    assert_eq!(codex[0].token.as_deref(), Some("tok-c1"));
    assert_eq!(load(&db, "openrouter").unwrap(), vec![]);
}
