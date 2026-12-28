//! OmniRoute quota decision and binding tests.

use super::api::*;
use super::decide::*;
use rusqlite::{Connection, params};
use serde_json::Value;
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

const KEY_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ACCOUNT: &str = "selected-account";
const FOREIGN: &str = "foreign-account";
const MODEL: &str = "codex/gpt-5.6-luna";
const SPARK: &str = "codex/gpt-5.3-codex-spark";
const NOW: &str = "2026-11-20T10:00:00Z";

struct Fixture {
    database: PathBuf,
    writer: Option<Connection>,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "herder-omniroute-quota-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let database = directory.join("storage.sqlite");
        let fixture = Self {
            writer: Some(Connection::open(&database).unwrap()),
            database,
        };
        let db = fixture.db();
        db.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            CREATE TABLE api_keys (
                id TEXT PRIMARY KEY, key_hash TEXT, expires_at TEXT, revoked_at TEXT,
                is_active INTEGER DEFAULT 1, is_banned INTEGER DEFAULT 0, model_access_mode TEXT,
                allowed_connections TEXT, allowed_models TEXT, blocked_models TEXT,
                allowed_quotas TEXT, auto_resolve INTEGER DEFAULT 0, forced_model TEXT
            );
            CREATE TABLE provider_connections (id TEXT PRIMARY KEY, provider TEXT, is_active INTEGER);
            CREATE TABLE key_value (namespace TEXT, key TEXT, value TEXT, PRIMARY KEY (namespace, key));
            CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT);
            CREATE TABLE model_combo_mappings (combo_id TEXT, pattern TEXT, enabled INTEGER);
            CREATE TABLE reasoning_routing_rules (
                scope TEXT, api_key_id TEXT, connection_id TEXT, model_pattern TEXT,
                target_kind TEXT, enabled INTEGER
            );
            "#,
        )
        .unwrap();
        db.execute(
            "INSERT INTO api_keys (id, key_hash, model_access_mode, allowed_connections, allowed_models)
             VALUES ('key', ?1, 'restricted', ?2, ?3)",
            params![KEY_HASH, json!([ACCOUNT]).to_string(), json!([MODEL, SPARK]).to_string()],
        )
        .unwrap();
        for account in [ACCOUNT, FOREIGN] {
            db.execute(
                "INSERT INTO provider_connections VALUES (?1, 'codex', 1)",
                [account],
            )
            .unwrap();
            fixture.store_cache(account, &fresh_cache());
        }
        fixture
    }

    fn db(&self) -> &Connection {
        self.writer.as_ref().unwrap()
    }

    fn store_cache(&self, account: &str, cache: &Value) {
        self.db()
            .execute(
                "INSERT OR REPLACE INTO key_value VALUES ('providerLimitsCache', ?1, ?2)",
                params![account, cache.to_string()],
            )
            .unwrap();
    }

    fn check(&self, account: &str, model: &str, reserve: u8) -> Option<bool> {
        available(
            &self.database,
            KEY_HASH,
            "codex",
            account,
            model,
            reserve,
            timestamp(NOW).unwrap(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.writer.take());
        let _ = fs::remove_dir_all(self.database.parent().unwrap());
    }
}

fn window(used: f64) -> Value {
    json!({
        "used": used, "total": 100, "remaining": 100.0 - used,
        "unlimited": false, "resetAt": "2026-11-21T10:00:00Z"
    })
}

fn fresh_cache() -> Value {
    json!({
        "fetchedAt": "2026-11-20T09:55:00Z", "source": "manual", "message": null,
        "limitReached": false, "quotas": { "weekly": window(25.5) }
    })
}

#[test]
fn missing_usage_preserves_only_the_authorized_route_binding() {
    let fixture = Fixture::new();
    fixture.db().execute("DELETE FROM key_value", []).unwrap();
    let binding = |account| {
        bound_quota(
            &fixture.database,
            KEY_HASH,
            "codex",
            account,
            MODEL,
            0,
            timestamp(NOW).unwrap(),
        )
    };
    assert!(binding(ACCOUNT).is_some_and(|q| q.available.is_none()));
    assert!(binding(FOREIGN).is_none());
}

#[test]
fn fresh_weekly_cache_at_age_boundary_and_lowest_window() {
    let fixture = Fixture::new();
    assert_eq!(fixture.check(ACCOUNT, MODEL, 74), Some(true));
    assert_eq!(fixture.check(ACCOUNT, MODEL, 75), Some(false));
    let mut cache = fresh_cache();
    cache["quotas"]["session"] = window(50.0);
    fixture.store_cache(ACCOUNT, &cache);
    assert_eq!(fixture.check(ACCOUNT, MODEL, 50), Some(false));
    assert_eq!(fixture.check(ACCOUNT, MODEL, 49), Some(true));
    cache["limitReached"] = json!(true);
    fixture.store_cache(ACCOUNT, &cache);
    assert_eq!(fixture.check(ACCOUNT, MODEL, 49), Some(false));
}

#[test]
fn foreign_cache_and_non_singleton_or_missing_account_allowlists_are_unknown() {
    let fixture = Fixture::new();
    assert_eq!(fixture.check(FOREIGN, MODEL, 50), None);
    for accounts in [
        None,
        Some(json!([])),
        Some(json!([FOREIGN])),
        Some(json!([ACCOUNT, FOREIGN])),
        Some(json!([ACCOUNT, ACCOUNT])),
    ] {
        fixture
            .db()
            .execute(
                "UPDATE api_keys SET allowed_connections = ?1",
                [accounts.map(|value| value.to_string())],
            )
            .unwrap();
        assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None);
    }
    fixture
        .db()
        .execute(
            "UPDATE api_keys SET allowed_connections = ?1",
            [json!([ACCOUNT]).to_string()],
        )
        .unwrap();
    fixture
        .db()
        .execute("DELETE FROM key_value WHERE key = ?1", [ACCOUNT])
        .unwrap();
    assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None);
}

#[test]
fn inactive_or_wrong_provider_connection_and_ambiguous_key_are_unknown() {
    let fixture = Fixture::new();
    for (provider, active) in [("openai", 1), ("codex", 0)] {
        fixture
            .db()
            .execute(
                "UPDATE provider_connections SET provider = ?1, is_active = ?2 WHERE id = ?3",
                params![provider, active, ACCOUNT],
            )
            .unwrap();
        assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None);
    }
    fixture
        .db()
        .execute(
            "UPDATE provider_connections SET is_active = 1 WHERE id = ?1",
            [ACCOUNT],
        )
        .unwrap();
    fixture
        .db()
        .execute(
            "INSERT INTO api_keys (id, key_hash, is_active) VALUES ('duplicate', ?1, 0)",
            [KEY_HASH],
        )
        .unwrap();
    assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None);
}

#[test]
fn key_must_be_usable_and_cover_the_literal_model() {
    let fixture = Fixture::new();
    for model in [
        "gpt-5.6-luna",
        "codex/gpt-5.6-terra",
        "cx/gpt-5.6-luna",
        "combo/gpt-5.6-luna",
    ] {
        assert_eq!(fixture.check(ACCOUNT, model, 50), None);
    }
    for model in [
        "codex/gpt-5.6-luna-high",
        "codex/deepseek-v4-pro",
        "codex/codex-auto-review",
    ] {
        fixture
            .db()
            .execute(
                "UPDATE api_keys SET allowed_models = ?1",
                [json!([model]).to_string()],
            )
            .unwrap();
        assert_eq!(fixture.check(ACCOUNT, model, 50), None);
    }
    fixture
        .db()
        .execute(
            "UPDATE api_keys SET allowed_models = ?1",
            [json!([MODEL, SPARK]).to_string()],
        )
        .unwrap();
    for (reject, restore) in [
        ("is_active = 0", "is_active = 1"),
        ("is_banned = 1", "is_banned = 0"),
        ("revoked_at = '2026-11-19T00:00:00Z'", "revoked_at = NULL"),
        ("expires_at = '2026-11-20T10:00:00Z'", "expires_at = NULL"),
        (
            "model_access_mode = 'all'",
            "model_access_mode = 'restricted'",
        ),
        ("auto_resolve = 1", "auto_resolve = 0"),
        (
            "forced_model = 'codex/gpt-5.6-terra'",
            "forced_model = NULL",
        ),
        (
            "allowed_quotas = '[\"another-bucket\"]'",
            "allowed_quotas = NULL",
        ),
        (
            r#"blocked_models = '["cx/gpt-5.6-*"]'"#,
            "blocked_models = NULL",
        ),
    ] {
        fixture
            .db()
            .execute(&format!("UPDATE api_keys SET {reject}"), [])
            .unwrap();
        assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None, "{reject}");
        fixture
            .db()
            .execute(&format!("UPDATE api_keys SET {restore}"), [])
            .unwrap();
    }
    for models in [None, Some(json!([])), Some(json!([MODEL, "codex/*"]))] {
        fixture
            .db()
            .execute(
                "UPDATE api_keys SET allowed_models = ?1",
                [models.map(|value| value.to_string())],
            )
            .unwrap();
        assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None);
    }
}

#[test]
fn literal_combo_collision_and_routing_overrides_are_unknown() {
    let fixture = Fixture::new();
    for (setup, cleanup) in [
        (
            "INSERT INTO combos VALUES ('combo', 'CODEX/GPT-5.6-LUNA')",
            "DELETE FROM combos",
        ),
        (
            "INSERT INTO combos VALUES ('combo', 'other'); INSERT INTO model_combo_mappings VALUES ('combo', 'codex/gpt-5.6-?una', 1)",
            "DELETE FROM model_combo_mappings; DELETE FROM combos",
        ),
        (
            "INSERT INTO reasoning_routing_rules VALUES ('api_key', 'key', NULL, 'codex/*', 'model', 1)",
            "DELETE FROM reasoning_routing_rules",
        ),
        (
            "INSERT INTO key_value VALUES ('settings', 'stripModelPrefix', 'true')",
            "DELETE FROM key_value WHERE namespace = 'settings'",
        ),
    ] {
        fixture.db().execute_batch(setup).unwrap();
        assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None);
        fixture.db().execute_batch(cleanup).unwrap();
    }
    assert_eq!(fixture.check(ACCOUNT, MODEL, 50), Some(true));
    fixture
        .db()
        .execute(
            "INSERT INTO key_value VALUES ('settings', 'taskRouting', ?1)",
            [json!(json!({"enabled": true}).to_string()).to_string()],
        )
        .unwrap();
    assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None);
}

#[test]
fn stale_error_estimated_or_model_dependent_cache_is_unknown() {
    let fixture = Fixture::new();
    for (field, value) in [
        ("fetchedAt", json!("2026-11-20T09:54:59.999Z")),
        ("fetchedAt", json!("2026-11-20T10:00:00.001Z")),
        ("fetchedAt", Value::Null),
        ("_stale", json!(true)),
        ("source", json!("estimated")),
        ("message", json!("request failed")),
        ("connectionId", json!(FOREIGN)),
        ("modelId", json!(SPARK)),
        (
            "modelQuotas",
            json!({"other-model": {"weekly": window(5.0)}}),
        ),
        ("quotaGroups", json!([{"model": "other-model"}])),
    ] {
        let mut cache = fresh_cache();
        cache[field] = value;
        fixture.store_cache(ACCOUNT, &cache);
        assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None, "{field}");
    }
}

#[test]
fn numeric_windows_must_be_observed_and_current() {
    let fixture = Fixture::new();
    for (field, value) in [
        ("used", json!("20")),
        ("total", json!(0)),
        ("remaining", json!(100)),
        ("unlimited", json!(true)),
        ("estimated", json!(true)),
        ("resetAt", json!(NOW)),
    ] {
        let mut cache = fresh_cache();
        cache["quotas"]["weekly"][field] = value;
        fixture.store_cache(ACCOUNT, &cache);
        assert_eq!(fixture.check(ACCOUNT, MODEL, 50), None, "{field}");
    }
}

#[test]
fn spark_requires_its_own_window() {
    let fixture = Fixture::new();
    assert_eq!(fixture.check(ACCOUNT, SPARK, 50), None);
    let mut cache = fresh_cache();
    cache["quotas"][SPARK_WINDOWS[1]] = window(70.0);
    fixture.store_cache(ACCOUNT, &cache);
    assert_eq!(fixture.check(ACCOUNT, SPARK, 50), Some(false));
    assert_eq!(fixture.check(ACCOUNT, MODEL, 50), Some(true));
}
