//! `discover models` must not depend on the shared message reader.
use super::*;
use crate::{
    adapters::codex::{connection::CodexInstance, read::CodexReader},
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::address::{InstanceRef, NodeRef},
};
use std::{sync::Mutex, time::Instant};

#[test]
fn native_pages_are_bounded_even_without_routed_models() {
    let rows: Vec<_> = (0..35).map(|i| json!({"id":format!("m{i}")})).collect();
    let catalog = json!({"models":rows});
    let first = page(catalog.clone(), |_| true, None, false, 20, 0);
    assert_eq!(first["models"].as_array().unwrap().len(), 20);
    assert_eq!(first["next_cursor"], "20");
    let last = page(catalog, |_| true, None, false, 20, 20);
    assert_eq!(last["models"][0]["id"], "m20");
    assert!(last.get("next_cursor").is_none());
}

#[test]
fn name_lookup_is_small_and_searches_hidden_rows_without_a_cursor() {
    let rows: Vec<_> = (0..320).map(|i| json!({"id":format!("router/model-{i:03}"),"contextTokens":128000,"outputTokens":16000})).collect();
    let old = json!({"models":rows.iter().map(|row| row["id"].clone()).collect::<Vec<_>>(),"modelDetails":rows});
    let catalog = json!({"models":rows});
    let found = page(catalog, |_| false, Some("MODEL-319"), false, 20, 0);
    assert_eq!(found["models"], json!([{"id":"router/model-319","contextTokens":128000,"outputTokens":16000}]));
    assert!(found["next_cursor"].is_null());
    let before = serde_json::to_vec(&old).unwrap().len();
    let after = serde_json::to_vec(&found).unwrap().len();
    eprintln!("synthetic 320-model JSON payload before={before} bytes after={after} bytes");
    assert!(after < before / 10);
}

const FAKE: &str = r#"
import json, os, sys
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {"codexHome": os.path.realpath(os.environ["CODEX_HOME"])}
    elif method == "model/list":
        # Same wire shape as the live daemon: a page plus a cursor as a string.
        cursor = int(request["params"].get("cursor") or 0)
        rows = [{"model": "gpt-6.2-astra", "isDefault": cursor == 0},
                {"model": "gpt-6.2-sol"}, {"model": "gpt-6.1-terra"}]
        rows += [{"model": f"router/other-{i}"} for i in range(80)]
        result = {"data": rows, "nextCursor": "100" if cursor == 0 else None}
    else:
        result = {}
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
"#;

fn fixture() -> (CodexInstance, OwnerPolicy, PathBuf) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!(
            "herder-model-catalog-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // The reader starts `<executable> app-server --stdio` in `cwd`; the script lives there.
    std::fs::write(
        root.join("app-server"),
        format!("#!/usr/bin/python3\n{FAKE}"),
    )
    .unwrap();
    let instance = InstanceRef {
        node: NodeRef("catalog-node".into()),
        instance_id: "codex-local".into(),
    };
    let process = CodexInstance {
        instance_id: instance.instance_id.clone(),
        executable: PathBuf::from("/usr/bin/python3"),
        code_home: home,
        cwd: root.clone(),
        socket_path: None,
    };
    let policy = OwnerPolicy {
        callback_cache: Default::default(),
        semantic_profile: None,
        existing_sessions: Vec::new(),
        principal: PrincipalId("local-owner".into()),
        harness: "codex".into(),
        instance,
        generation: "generation".into(),
        db: root.join("state.db"),
        gate: root.join("gate"),
    };
    (process, policy, root)
}

async fn discover(models: &Reader, policy: &OwnerPolicy) -> Value {
    query(models, policy, json!({})).await
}

async fn query(models: &Reader, policy: &OwnerPolicy, mut args: Value) -> Value {
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: policy.principal.clone(),
        }),
        None,
    );
    args["action"] = json!("models");
    args["instance_ref"] = json!(policy.instance.instance_id);
    let request = Request::Discover(serde_json::from_value(args).unwrap());
    models
        .call(&identity, &request, policy)
        .await
        .unwrap()
        .structured_content
        .unwrap()
}

#[tokio::test]
async fn discover_models_does_not_wait_for_the_shared_message_reader() {
    let (instance, policy, root) = fixture();
    // The message reader, held by a long read the way the callback scanner keeps it.
    let messages = Mutex::new(CodexReader::open(instance.clone(), Duration::from_secs(5)).unwrap());
    let (release, held) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _busy = messages.lock().unwrap();
        let _ = held.recv();
    });
    let models = Reader::new(Source::codex(instance, Duration::from_secs(5)));

    let began = Instant::now();
    let value = tokio::time::timeout(Duration::from_secs(10), discover(&models, &policy))
        .await
        .expect("the catalog read must not wait for the message reader");
    let elapsed = began.elapsed();
    drop(release);
    holder.join().unwrap();
    let retry = discover(&models, &policy).await;
    assert!(value.get("modelDetails").is_none());
    assert_eq!(value["hidden"], 80);
    assert!(value["hint"].as_str().unwrap().contains("include_all"));
    let first = query(&models, &policy, json!({"include_all":true,"limit":4})).await;
    assert_eq!(first["models"][3]["id"], "router/other-0");
    let next = query(&models, &policy, json!({"include_all":true,"limit":4,"cursor":first["next_cursor"]})).await;
    assert_eq!(next["models"][0]["id"], "router/other-1");
    let invalid = query(&models, &policy, json!({"cursor":"nope"})).await;
    assert_eq!(invalid["code"], "invalid_cursor");
    assert_eq!(invalid["effect"], "none");
    let found = query(&models, &policy, json!({"name":"OTHER-79"})).await;
    assert_eq!(found["models"], json!([{"id":"router/other-79"}]));
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("while the message reader was busy ({elapsed:?}): {value}\nafter release: {retry}");
    assert_eq!(
        value["source"], "live",
        "catalog hidden behind a busy message reader: {value}"
    );
    assert_eq!(
        value["models"],
        json!([{"id":"gpt-6.2-astra"}, {"id":"gpt-6.2-sol"}, {"id":"gpt-6.1-terra"}])
    );
    assert_eq!(value["defaultModel"], "gpt-6.2-astra");
    assert_eq!(
        retry, value,
        "a read catalog is served unchanged on the next call"
    );
}

#[tokio::test]
async fn an_unreadable_catalog_is_reported_with_its_reason() {
    let (mut instance, policy, root) = fixture();
    instance.code_home = root.join("missing");
    let models = Reader::new(Source::codex(instance, Duration::from_secs(5)));
    let value = discover(&models, &policy).await;
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("unreadable: {value}");
    assert_eq!(value["source"], "unavailable");
    assert_eq!(value["models"], json!([]));
    assert_ne!(
        value["error"], "No current model catalog available",
        "{value}"
    );
}

#[tokio::test]
async fn owner_zcode_discovery_warns_when_native_profile_cannot_be_read() {
    let (_, mut policy, root) = fixture();
    policy.harness = "zcode".into();
    policy.instance.instance_id = "zcode-local".into();
    let config = root.join("config.json");
    std::fs::write(&config, br#"{"model":{"main":"stale/model$high"}}"#).unwrap();
    // An isolated profile without a registered native server never tries another one.
    let reader = Reader::new(Source::Zcode(config, None, None));
    let value = discover(&reader, &policy).await;
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(value["instance_ref"], "zcode-local");
    assert_eq!(value["source"], "config");
    assert_eq!(value["models"][0]["id"], "stale/model$high");
    assert!(
        value["warning"]
            .as_str()
            .unwrap()
            .contains("Native ZCode profile unavailable")
    );
}
