use super::*;
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};

async fn serve(home: &Path) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/api/statistics/activity", listener.local_addr().unwrap());
    let app = router(home.to_owned());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

async fn read(url: &str) -> Value {
    let answer = reqwest::Client::builder().no_proxy().build().unwrap().get(url).send().await.unwrap();
    assert_eq!(answer.status(), 200, "{url}");
    answer.json().await.unwrap()
}

/// What the page does: asks once and polls while the count runs.
async fn settled(address: &str, query: &str) -> Value {
    let mut answer = read(&format!("{address}?{query}")).await;
    let days = query.split('&').next().unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while answer["refreshing"] == true {
            tokio::time::sleep(Duration::from_millis(20)).await;
            answer = read(&format!("{address}?{days}")).await;
        }
    })
    .await
    .expect("the count ends");
    answer
}

fn rollout(home: &Path, name: &str) {
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).format("%Y-%m-%dT%H:%M:%SZ");
    let row = json!({"timestamp": now.to_string(), "type": "turn_context", "payload": {"cwd": "/r", "model": "gpt-6"}});
    let dir = home.join(".codex/sessions/2026/12/28");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(name), format!("{row}\n")).unwrap();
}

/// The fault of 28.12: the count was gone, the page showed a file of 2 December for ever,
/// and "Обновить" answered that it cannot.
#[tokio::test]
async fn an_old_snapshot_is_replaced_and_refresh_sees_a_new_session() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join(".cache/agent-herder");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("activity-statistics-90d.json"), r#"{"schemaVersion":2,"windowDays":90,"generatedAt":"2026-10-27T16:18:41.462Z"}"#).unwrap();
    rollout(home.path(), "one.jsonl");
    let address = serve(home.path()).await;

    for days in [7, 30, 90] {
        // A week never waits for a quarter, whose old histories lie on a slow disk.
        assert_eq!(read(&format!("{address}?days={days}")).await["deep"]["sessions"], 0, "{days} days are not counted before they are asked for");
        let answer = settled(&address, &format!("days={days}")).await;
        assert_eq!(answer["refreshError"], Value::Null);
        assert_eq!((answer["windowDays"].as_u64(), answer["deep"]["sessions"].as_u64()), (Some(days), Some(1)), "{answer}");
    }
    rollout(home.path(), "two.jsonl");
    assert_eq!(settled(&address, "days=30").await["deep"]["sessions"], 1, "a fresh report is not counted again");
    let asked = settled(&address, "days=30&refresh=1").await;
    assert_eq!((&asked["refreshError"], &asked["deep"]["sessions"]), (&Value::Null, &json!(2)));
}

#[test]
fn when_a_period_is_counted_anew() {
    let now = 100 * FRESH_MS;
    let run = Run { waiting: [90].into(), progress: None, failed: [(30, (now - 1, "x".into()))].into() };
    for (days, asked, counted, expected) in [
        (7, false, None, true),
        (7, false, Some(now - 1), false),
        (7, false, Some(now - FRESH_MS), true),
        (7, true, Some(now - 1), true),
        (90, true, None, false),
        (30, false, None, false),
        (30, true, None, true),
    ] {
        assert_eq!(starts(&run, days, asked, counted, now), expected, "{days} {asked} {counted:?}");
    }
}
