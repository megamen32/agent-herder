use super::*;

const CONFIG: &str = r#"{
  // mine, do not touch
  "model": "a/b",
  "mcp": {
    "old": {"type": "remote", "url": "https://old", "enabled": false}, // legacy
    "servers": {
      /* work */
      "docs": {
        "type": "remote",
        "url": "https://docs",
      },
      "db": {"type": "local", "command": ["db"], "disabled": true},
    },
  },
}
"#;

fn apply(text: &str, name: &str, change: Edit) -> Value {
    let text = edit(text, name, change).unwrap().expect("changed");
    CstRootNode::parse(&text, &ParseOptions::default())
        .unwrap()
        .to_serde_value()
        .unwrap()
}

#[test]
fn a_new_server_joins_the_others_and_the_text_around_it_stays() {
    let server = json!({"type":"remote","url":"https://new"});
    let put = Edit::Put {
        server: &server,
        force: false,
    };
    let text = edit(CONFIG, "new", put).unwrap().unwrap();
    for kept in [
        "// mine, do not touch",
        "/* work */",
        "// legacy",
        r#""model": "a/b""#,
    ] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
    let end = CONFIG.rfind("    },\n  },").unwrap();
    assert!(
        text.starts_with(&CONFIG[..end]) && text.ends_with(&CONFIG[end..]),
        "{text}"
    );
    assert_eq!(apply(CONFIG, "new", put)["mcp"]["servers"]["new"], server);
    // Asking twice changes nothing the second time.
    assert_eq!(edit(&text, "new", put), Ok(None));
}

#[test]
fn a_config_without_servers_gets_them() {
    let server = json!({"type":"local","command":["x"]});
    let put = Edit::Put {
        server: &server,
        force: false,
    };
    for text in ["", "{}", "{\n}\n", r#"{"mcp":{}}"#, "// only a comment\n{}"] {
        assert_eq!(
            apply(text, "x", put)["mcp"]["servers"]["x"],
            server,
            "{text:?}"
        );
    }
}

#[test]
fn another_server_is_replaced_only_by_force() {
    let server = json!({"type":"remote","url":"https://other"});
    for (name, path) in [("docs", "/mcp/servers/docs"), ("old", "/mcp/old")] {
        assert_eq!(
            edit(
                CONFIG,
                name,
                Edit::Put {
                    server: &server,
                    force: false
                }
            ),
            Err(EditError::NameTaken)
        );
        let forced = apply(
            CONFIG,
            name,
            Edit::Put {
                server: &server,
                force: true,
            },
        );
        assert_eq!(forced.pointer(path), Some(&server));
    }
}

#[test]
fn a_server_is_switched_the_way_its_place_expects() {
    for (name, on, path, want) in [
        (
            "docs",
            false,
            "/mcp/servers/docs/disabled",
            Some(json!(true)),
        ),
        ("db", true, "/mcp/servers/db/disabled", None),
        ("old", true, "/mcp/old/enabled", None),
    ] {
        let value = apply(CONFIG, name, Edit::Enabled(on));
        assert_eq!(value.pointer(path), want.as_ref(), "{name}");
    }
    assert_eq!(edit(CONFIG, "docs", Edit::Enabled(true)), Ok(None));
    assert_eq!(edit(CONFIG, "db", Edit::Enabled(false)), Ok(None));
    assert_eq!(
        edit(CONFIG, "none", Edit::Enabled(true)),
        Err(EditError::NotFound)
    );
}

#[test]
fn only_the_named_server_is_removed() {
    let value = apply(CONFIG, "docs", Edit::Remove);
    assert_eq!(
        value["mcp"]["servers"],
        json!({"db":{"type":"local","command":["db"],"disabled":true}})
    );
    assert!(apply(CONFIG, "old", Edit::Remove)["mcp"]
        .get("old")
        .is_none());
    let server = r#"{"type":"remote","url":"https://h"}"#;
    let twice = format!(r#"{{"mcp":{{"x":{server},"servers":{{"x":{server},"y":{server}}}}}}}"#);
    let left = apply(&twice, "x", Edit::Remove);
    assert_eq!(
        left["mcp"],
        json!({"servers":{"y":{"type":"remote","url":"https://h"}}})
    );
    for absent in ["none", "servers"] {
        assert_eq!(edit(CONFIG, absent, Edit::Remove), Ok(None));
    }
}

#[test]
fn a_file_opencode_cannot_read_is_left_alone() {
    let server = json!({});
    for text in ["{", "[]", r#"{"a":1 "b":2}"#, "{'a':1}", r#"{"mcp":[]}"#] {
        let put = Edit::Put {
            server: &server,
            force: true,
        };
        assert_eq!(edit(text, "x", put), Err(EditError::Unreadable), "{text}");
    }
}

#[test]
fn a_server_is_written_in_the_shape_of_opencode() {
    for (server, want) in [
        (
            json!({"url":"https://h/mcp","headers":{"A":"{env:T}"}}),
            json!({"type":"remote","url":"https://h/mcp","headers":{"A":"{env:T}"}}),
        ),
        (
            json!({"command":["npx","x"],"environment":{"A":"b"},"cwd":"/w"}),
            json!({"type":"local","command":["npx","x"],"environment":{"A":"b"},"cwd":"/w"}),
        ),
    ] {
        assert_eq!(server_json(&serde_json::from_value(server).unwrap()), want);
    }
}

#[test]
fn every_json_value_survives_the_conversion() {
    let value = json!({"n":null,"b":true,"i":7,"s":"q\"\n","a":[1,"x",{"k":[]}]});
    let root = CstRootNode::parse("{}", &ParseOptions::default()).unwrap();
    root.set_value(input(&value));
    assert_eq!(root.to_serde_value(), Some(value));
}

#[test]
fn skill_permission_disable_enable_preserves_comments_and_restores_bytes() {
    let original = "{\n  // keep this comment\n  \"model\": \"a/b\",\n}\n";
    let disabled = edit_skill_permission(original, "gsd:plan", false)
        .unwrap()
        .unwrap();
    assert!(skill_denied(&disabled, "gsd:plan").unwrap());
    let restored = edit_skill_permission(&disabled, "gsd:plan", true)
        .unwrap()
        .unwrap();
    assert_eq!(restored, original);
}

#[test]
fn a_wildcard_deny_cannot_be_claimed_enabled() {
    let text = r#"{"permission":{"skill":{"*":"deny"}}}"#;
    assert!(skill_denied(text, "one").unwrap());
    assert_eq!(
        edit_skill_permission(text, "one", true),
        Err(EditError::PermissionRuleUnoverridable)
    );
}

#[test]
fn v2_permission_rules_use_last_matching_rule() {
    let original = r#"{"permissions":[{"action":"skill","resource":"*","effect":"allow"}]}"#;
    let disabled = edit_skill_permission(original, "one", false)
        .unwrap()
        .unwrap();
    assert!(skill_denied(&disabled, "one").unwrap());
    let restored = edit_skill_permission(&disabled, "one", true)
        .unwrap()
        .unwrap();
    assert_eq!(restored, original);
}


#[test]
fn object_rules_are_ordered_and_do_not_replace_explicit_allows() {
    let broad = r#"{"permission":{"skill":{"plug:*":"allow"}}}"#;
    let disabled = edit_skill_permission(broad, "plug:one", false).unwrap().unwrap();
    assert!(skill_denied(&disabled, "plug:one").unwrap());
    assert!(!skill_denied(&disabled, "plug:two").unwrap());
    assert_eq!(edit_skill_permission(&disabled, "plug:one", true).unwrap().as_deref(), Some(broad));
    let explicit = r#"{"permission":{"skill":{"plug:one":"allow"}}}"#;
    assert_eq!(edit_skill_permission(explicit, "plug:one", false), Err(EditError::PermissionRuleUnoverridable));
    assert!(skill_denied(r#"{"permission":{"skill":{"plug:one":"allow","plug:?ne":"deny"}}}"#, "plug:one").unwrap());
}


#[test]
fn an_existing_empty_permission_object_keeps_its_comments() {
    let original = r#"{"permission":{/* keep, even the comma in this comment */}}"#;
    let disabled = edit_skill_permission(original, "one", false).unwrap().unwrap();
    assert!(disabled.contains("keep, even the comma"));
    assert_eq!(edit_skill_permission(&disabled, "one", true).unwrap().as_deref(), Some(original));
}
