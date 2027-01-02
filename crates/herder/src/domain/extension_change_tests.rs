use super::*;
use serde_json::{Value, json};

fn change(value: Value) -> ExtensionChange {
    serde_json::from_value(value).unwrap()
}

fn caps(scopes: Value, actions: Value) -> ExtensionCaps {
    let block = json!({"scopes":scopes,"actions":actions});
    ExtensionCaps::declared(&json!({"extensions":{"mcp":block,"skill":block}}))
}

#[test]
fn the_harness_declaration_decides_what_may_change() {
    let remove = change(json!({"change":"remove","kind":"mcp","name":"docs"}));
    let in_project = change(json!({"change":"remove","kind":"mcp","name":"docs","project":"/p"}));
    let global = caps(json!(["global"]), json!(["list", "remove"]));
    let both = caps(json!(["global", "project"]), json!(["remove"]));
    for (caps, change, want) in [
        (&ExtensionCaps::default(), &remove, Err("not_declared")),
        (&caps(json!(["global"]), json!(["list"])), &remove, Err("action_unsupported")),
        (&global, &remove, Ok(())),
        (&global, &in_project, Err("only_global_scope_supported")),
        (&both, &in_project, Ok(())),
        (&caps(json!(["project"]), json!(["remove"])), &remove, Err("project_required")),
    ] {
        assert_eq!(plan_change(caps, change), want, "{change:?}");
    }
    assert_eq!(remove.scope(), ExtensionScope::Global);
    assert_eq!(in_project.scope(), ExtensionScope::Project);
}

#[test]
fn the_arguments_must_describe_exactly_what_is_attached() {
    let all = caps(json!(["global", "project"]), json!(["add", "remove", "enable", "disable"]));
    let skill = "---\nname: notes\ndescription: Keeps notes\n---\nBody";
    let url = json!({"url":"https://mcp.example/mcp"});
    for (value, want) in [
        (json!({"change":"add","kind":"mcp","name":"docs","server":url}), Ok(())),
        (json!({"change":"add","kind":"mcp","name":"docs","server":{"command":["npx","x"]}}), Ok(())),
        (json!({"change":"add","kind":"skill","name":"notes","content":skill}), Ok(())),
        (json!({"change":"add","kind":"mcp","name":"docs"}), Err("server_required")),
        (json!({"change":"add","kind":"skill","name":"notes"}), Err("content_required")),
        (json!({"change":"add","kind":"skill","name":"notes","content":skill,"server":url}), Err("server_not_expected")),
        (json!({"change":"remove","kind":"mcp","name":"docs","server":url}), Err("server_not_expected")),
        (json!({"change":"add","kind":"mcp","name":"docs","server":url,"content":skill}), Err("content_not_expected")),
        (json!({"change":"add","kind":"skill","name":"other","content":skill}), Err("skill_header_needs_name_and_description")),
        (json!({"change":"add","kind":"mcp","name":"docs","server":{}}), Err("server_needs_url_or_command")),
        (json!({"change":"remove","kind":"skill","name":"../x"}), Err("invalid_name")),
        (json!({"change":"remove","kind":"skill","name":"x","project":"rel"}), Err("project_must_be_an_absolute_directory")),
    ] {
        assert_eq!(plan_change(&all, &change(value.clone())), want, "{value}");
    }
}

#[test]
fn only_declared_mcp_enable_accepts_a_display_name() {
    let actions = json!(["enable", "add"]);
    let ids = caps(json!(["global"]), actions.clone());
    let display = json!({"scopes":["global"],"actions":actions,"enableByDisplayName":true});
    let named = ExtensionCaps::declared(&json!({"extensions":{"mcp":display,"skill":display}}));
    let malformed = ExtensionCaps::declared(&json!({"extensions":{
        "mcp":{"scopes":["global"],"actions":["enable"],"enableByDisplayName":"true"}
    }}));
    let long = "a".repeat(257);
    for (caps, action, kind, name, want) in [
        (&named, "enable", "mcp", "Документы команды", Ok(())),
        (&named, "enable", "mcp", "Docs v2", Ok(())),
        (&named, "enable", "mcp", " ", Err("invalid_name")),
        (&named, "enable", "mcp", "Docs\n2", Err("invalid_name")),
        (&named, "enable", "mcp", long.as_str(), Err("invalid_name")),
        (&named, "enable", "skill", "Docs v2", Err("invalid_name")),
        (&named, "add", "mcp", "Docs v2", Err("invalid_name")),
        (&ids, "enable", "mcp", "Docs v2", Err("invalid_name")),
        (&malformed, "enable", "mcp", "Docs v2", Err("invalid_name")),
    ] {
        let request = change(json!({"change":action,"kind":kind,"name":name}));
        assert_eq!(plan_change(caps, &request), want);
    }
}

#[test]
fn names_stay_inside_their_folder() {
    use ExtensionKind::*;
    for (kind, name, valid) in [
        (Mcp, "docs.v2_x-1", true),
        (Skill, "notes", true),
        (Skill, "a.b", false),
        (Mcp, "", false),
        (Mcp, ".hidden", false),
        (Mcp, "a/b", false),
        (Mcp, "a b", false),
    ] {
        assert_eq!(valid_name(kind, ExtensionAction::Remove, name), valid, "{name:?}");
    }
    assert!(!valid_name(Mcp, ExtensionAction::Remove, &"a".repeat(65)));
}

#[test]
fn a_server_is_remote_or_local_never_both() {
    for (value, valid) in [
        (json!({"url":"http://127.0.0.1:1/mcp","headers":{"A":"b"}}), true),
        (json!({"command":["x"],"environment":{"A":"b"},"cwd":"/w"}), true),
        (json!({"url":"ftp://h"}), false),
        (json!({"url":"https://h /x"}), false),
        (json!({"url":"https://h","command":["x"]}), false),
        (json!({"url":"https://h","environment":{"A":"b"}}), false),
        (json!({"command":["x"],"headers":{"A":"b"}}), false),
        (json!({"command":[" "]}), false),
    ] {
        assert_eq!(valid_server(&serde_json::from_value(value.clone()).unwrap()), valid, "{value}");
    }
}

#[test]
fn a_skill_carries_its_name_and_description() {
    for (content, valid) in [
        ("---\nname: a\ndescription: d\n---\nx", true),
        ("---\r\nname: a\r\ndescription: d\r\n---\r\nx", true),
        ("---\nname: a\n---\nx", false),
        ("name: a\ndescription: d", false),
        ("---\nname: [\n---\n", false),
    ] {
        assert_eq!(valid_skill("a", content), valid, "{content:?}");
    }
}

#[test]
fn a_logged_change_shows_no_secret() {
    let logged = format!("{:?}", change(json!({"change":"add","kind":"mcp","name":"a",
        "server":{"url":"https://h/SECRET","headers":{"A":"SECRET"}}})));
    assert!(!logged.contains("SECRET"), "{logged}");
}
