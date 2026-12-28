//! Discovery projection tests.

use super::*;
use serde_json::json;
use std::{
    future::pending,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

#[tokio::test]
async fn catalog_contract_per_profile() {
    let cache = CatalogCache::default();
    let reads = AtomicUsize::new(0);
    let read = || async {
        reads.fetch_add(1, Ordering::Relaxed);
        tokio::task::yield_now().await;
        Ok(fast_agent_config(
            &json!({"default_model":"provider.one","model_references":{
                "project":{"duplicate":"provider.one","choice":"provider/alias$high"},
                "system":{"last_used":"history"}}}),
        ))
    };
    let (a, b) = tokio::join!(
        cache.observe("fast-agent", "config", read()),
        cache.observe("fast-agent", "config", read())
    );
    assert_eq!(a, b);
    assert_eq!(a["models"], json!([{"id":"provider.one"}, {"id":"provider/alias$high"}]));
    assert_eq!(a["source"], "config");
    assert_eq!(
        a["observedAtMs"].as_i64(),
        Some(
            chrono::DateTime::parse_from_rfc3339(a["observedAt"].as_str().unwrap())
                .unwrap()
                .timestamp_millis()
        )
    );
    assert!(a["models"][0].get("outputTokens").is_none());
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    cache.0.lock().await.as_mut().unwrap().0 -= Duration::from_secs(61);
    let expired = cache
        .observe("fast-agent", "config", async { Err(String::new()) })
        .await;
    assert_eq!(expired["models"], json!([]));
    assert_eq!(expired["source"], "unavailable");
    let replacement = CatalogCache::default()
        .observe("fast-agent", "config", read())
        .await;
    assert_eq!(replacement["models"], a["models"]);
    assert_eq!(reads.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn timeout_is_local_and_logged_out_peer_returns_empty() {
    let slow = CatalogCache::default();
    let offline = CatalogCache::default();
    let healthy = CatalogCache::default();
    let (s, ()) = tokio::join!(slow.observe("opencode", "live", pending()), async {
        let q = offline
            .observe("qoder", "live", async { Err(String::new()) })
            .await;
        assert_eq!(q["source"], "unavailable");
        assert_eq!(q["models"], json!([]));
        let z = healthy
            .observe("zcode", "config", async {
                Ok(zcode::configured(
                    &json!({"model":{"main":"wire/a$high"},
                    "provider":{"key":{"name":"exact","models":{"wire.b":{}}}}}),
                    None,
                ))
            })
            .await;
        assert_eq!(z["models"], json!([{"id":"wire/a$high"}, {"id":"exact/wire.b"}]));
        assert_eq!(z["source"], "config");
    });
    assert_eq!(s["error"], "Model catalog timed out");
}

#[tokio::test]
async fn a_missed_catalog_carries_its_reason_and_is_not_served_for_a_minute() {
    let cache = CatalogCache::default();
    let missed = cache
        .observe("codex", "live", async {
            Err("model/list failed: busy".to_owned())
        })
        .await;
    assert_eq!(missed["source"], "unavailable");
    assert_eq!(missed["error"], "model/list failed: busy");
    // Within two seconds the miss is still served; after it the reader is asked again.
    cache.0.lock().await.as_mut().unwrap().0 -= Duration::from_secs(3);
    let recovered = cache
        .observe("codex", "live", async {
            Ok(vec![ObservedModel::new("gpt-6.1-terra")])
        })
        .await;
    assert_eq!(recovered["source"], "live");
    assert_eq!(recovered["models"][0]["id"], "gpt-6.1-terra");
    assert!(recovered.get("error").is_none());
}

#[tokio::test]
async fn warned_config_fallback_is_not_cached_as_a_live_registry_for_a_minute() {
    let cache = CatalogCache::default();
    let fallback = cache
        .observe_dynamic("zcode", async {
            Ok(zcode::fallback(
                "Registry timeout",
                &json!({"model":{"main":"stale/old$medium"}}),
                None,
            ))
        })
        .await;
    assert_eq!(fallback["source"], "config");
    assert_eq!(fallback["models"], json!([{"id":"stale/old$medium"}]));
    assert!(
        fallback["warning"]
            .as_str()
            .unwrap()
            .contains("Registry timeout")
    );
    cache.0.lock().await.as_mut().unwrap().0 -= Duration::from_secs(3);
    let recovered = cache.observe_dynamic("zcode", async {
        Ok(zcode::registry(&json!({"providers":[{"providerId":"live","models":[{"modelId":"fast","config":{"optionSpecs":{"reasoningLevel":{"values":["off","high"]}}}}]}]})).unwrap())
    }).await;
    assert_eq!(recovered["source"], "live");
    assert_eq!(
        recovered["models"],
        json!([{"id":"live/fast$off"}, {"id":"live/fast$high"}])
    );
    assert!(recovered.get("warning").is_none());
}
