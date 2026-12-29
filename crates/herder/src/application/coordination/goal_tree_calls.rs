use super::*;

#[test]
fn file_tree_and_update_one_reading() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let set = |id: &str, mut args: serde_json::Value| {
        args["topic"] = json!("t");
        args["me"] = json!("a");
        args["id"] = json!(id);
        call(&store, "goal_set", args, &ctx(id)).unwrap()
    };
    set("g", json!({"text":"Grow","level":"goal","lead":"coordinator@t","measure":{"now":"1","target":"5"}}));
    set("d", json!({"text":"Reach","level":"direction","parent":"g"}));
    set("t", json!({"text":"Do","parent":"d"}));
    set("s", json!({"text":"Try","parent":"t"}));
    set("g", json!({"measure":{"now":"2"}}));
    let list = call(&store,"goal_list",json!({"topic":"t"}), &ctx("read")).unwrap();
    let item = |id: &str| list["tasks"].as_array().unwrap().iter().find(|v| v["id"] == id).unwrap();
    assert_eq!(item("g")["measure"], json!({"now":"2","target":"5"}));
    assert_eq!(item("s")["path"],json!(["g","d","t"]));
    assert_eq!(item("t")["children"]["open"],1);
    assert_eq!(item("g")["need"],"moving");
    assert!(set("other",json!({"text":"other"}))["hint"].as_str().unwrap().contains("Reach"));
    assert!(set("g", json!({"state":"cancelled"}))["hint"].as_str().unwrap().contains("open"));
}

#[test]
fn brief_and_one_item_through_goal_list() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let set = |id: &str, mut args: serde_json::Value| {
        args["topic"] = json!("t");
        args["me"] = json!("a");
        args["id"] = json!(id);
        call(&store, "goal_set", args, &ctx(id)).unwrap()
    };
    set("g", json!({"text":"Grow","level":"goal"}));
    set("d", json!({"text":"Reach\nlong text","level":"direction","parent":"g"}));
    set("x", json!({"text":"Do","parent":"d"}));
    let top = set("u", json!({"text":"Up","level":"goal","parent":"other/top"}));
    assert!(top["hint"].as_null().is_some() || !top["hint"].as_str().unwrap().contains("no such item"));
    let list = |args| call(&store, "goal_list", args, &ctx("read")).unwrap();
    let old = list(json!({"topic":"t"}));
    assert!(old["tasks"].as_array().unwrap().len() == 4 && old.get("harnesses").is_some());
    let brief = list(json!({"brief":true}));
    assert!(brief.get("tasks").is_none() && brief.get("harnesses").is_none());
    let roots = brief["topics"][0]["tree"].as_array().unwrap();
    let g = roots.iter().find(|n| n["id"] == "g").unwrap();
    assert_eq!(g["under"][0]["title"], "Reach");
    assert!(roots.iter().any(|n| n["id"] == "u"));
    let one = list(json!({"topic":"t","id":"d"}));
    assert_eq!(one["item"]["text"], "Reach\nlong text");
    assert_eq!(one["children"][0]["id"], "x");
    assert_eq!(call(&store, "goal_list", json!({"id":"d"}), &ctx("r")).unwrap_err(), "topic_or_cwd_required");
}
