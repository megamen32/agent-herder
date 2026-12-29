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
