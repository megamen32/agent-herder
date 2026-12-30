use super::channel_store::ChannelStore;
use super::goals;
use super::mailbox::Context;
use serde_json::json;
use std::hint::black_box;
use std::time::Instant;

fn topic_fixture() -> String {
    const TASKS: usize = 2_000;
    const BRANCHES: usize = 40;
    let id = |i| format!("item-{i:04}");
    let mut file = String::new();
    for i in 0..TASKS {
        let mut item = json!({
            "type": "task", "from": "fixture-lead", "id": id(i), "text": format!("Invented work item {i}"),
            "state": if i >= BRANCHES && i % 5 == 0 { "done" } else { "open" },
            "at": "2026-12-29T22:00:00Z", "size": "S"
        });
        if i == 0 {
            item["level"] = json!("goal");
        } else if i < BRANCHES {
            item["parent"] = json!(id((i - 1) / 3));
            item["level"] = json!("direction");
        } else {
            item["parent"] = json!(id(1 + ((i - BRANCHES) / 5) % (BRANCHES - 1)));
            if (i - BRANCHES) % 5 != 0 {
                item["after"] = json!([id(i - 1)]);
            }
        }
        file.push_str(&item.to_string());
        file.push('\n');
    }
    file
}

#[test]
#[ignore = "one-off performance measurement on GitHub Actions"]
fn measure_full_goal_list() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let path = store.topic_path("work-graph-measurement").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, topic_fixture()).unwrap();
    let context = Context {
        now_ms: 1_798_581_600_000,
        at: "2026-12-29T23:00:00Z".into(),
        new_id: "measurement".into(),
        new_key: String::new(),
        via: "measurement".into(),
        session: None,
        mark: None,
        public_base: "https://example.invalid".into(),
        harnesses: Default::default,
    };
    let args = json!({"topic": "work-graph-measurement", "all": true});
    let list = || goals::call(&store, "goal_list", args.clone(), &context, None).unwrap();

    let warm = list();
    assert_eq!(warm["tasks"].as_array().unwrap().len(), 2_000);
    std::fs::write(
        std::env::var_os("LIST_SNAPSHOT").unwrap(),
        serde_json::to_vec(&warm).unwrap(),
    )
    .unwrap();
    for _ in 0..4 {
        black_box(list());
    }
    for _ in 0..25 {
        let start = Instant::now();
        let result = list();
        let micros = start.elapsed().as_micros();
        black_box(&result);
        println!("LIST_US {micros}");
    }
}
