use super::*;
use serde_json::json;

fn entry(id: &str, token: Option<&str>) -> Entry {
    Entry {
        id: id.into(),
        token: token.map(str::to_owned),
        ..Entry::default()
    }
}

fn credential(id: &str, token: &str, primary: bool) -> Credential {
    Credential { backend_id: id.into(), token: token.into(), account: None, primary, label: None, email: None }
}

#[test]
fn dedupe_keeps_the_first_source_of_each_token() {
    let rows = dedupe(vec![
        credential("key-1", "t1", true),
        credential("key-2", "t1", false),
        credential("key-3", "t2", false),
    ]);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].primary);
    assert!(!rows[1].primary);
    assert_eq!(rows[1].token, "t2");
    assert_eq!(dedupe(vec![]), vec![]);
}

#[test]
fn the_pool_is_capped_and_never_loses_the_primary() {
    let rows = dedupe((0..MAX_ACCOUNTS + 4).map(|i| credential(&format!("key-{i}"), &format!("t{i}"), i == 0)).collect());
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
        .encode(br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acc-9"},"https://api.openai.com/profile":{"email":"me@mail.example"}}"#);
    let rows = with_chatgpt_accounts(vec![credential("key-1", &format!("h.{payload}.s"), true)]);
    assert_eq!((rows[0].account.as_deref(), rows[0].email.as_deref()), (Some("acc-9"), Some("me@mail.example")));
    let kept = with_chatgpt_accounts(vec![Credential { account: Some("already".into()), ..credential("key-2", "t", false) }]);
    assert_eq!(kept[0].account.as_deref(), Some("already"));
}

#[test]
fn every_key_of_opencode_is_an_account_under_its_name() {
    let stored = |label: &str, key: &str, active: bool| Stored { integration: "zai-coding-plan".into(), label: label.into(), key: key.into(), active };
    let opencode = [stored("max", "k1", true), stored("me@mail.example", "k2", false)];
    for own in [None, Some("k1".to_owned())] {
        let rows = collect_keys(own, &opencode, vec![entry("o1", Some("k2")), entry("o2", Some("k3"))]);
        let seen: Vec<_> = rows.iter().map(|r| (r.token.as_str(), r.primary, r.label.as_deref(), r.email.as_deref())).collect();
        assert_eq!(seen, [("k1", true, Some("max"), None), ("k2", false, None, Some("me@mail.example")), ("k3", false, None, None)]);
    }
    let rows = collect_keys(Some("own".into()), &opencode[..1], vec![]);
    assert_eq!((rows[0].primary, rows[1].primary, rows[1].label.as_deref()), (true, false, Some("max")));
    assert!(collect_keys(None, &[], vec![]).is_empty());
}

#[test]
fn a_key_the_router_keeps_encrypted_is_no_key() {
    let row = |api: &str| ("a".to_owned(), None, Some(api.to_owned()));
    assert_eq!(omni_entries(&[row("enc:v1:abc"), row("plain")]).len(), 1);
}

#[test]
fn codex_pool_chains_cli_then_routers_and_skips_empty_entries() {
    let rows = collect_codex(
        Some(Entry {
            id: "cli".into(),
            token: Some("cli-tok".into()),
            account: Some("acc-cli".into()),
            ..Entry::default()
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
