use super::*;
use crate::domain::extension_change::McpServer;
use std::collections::BTreeMap;

const CONFIG: &str = r#"# mine, do not touch
model = "gpt-5" # pinned

[mcp_servers.docs]
url = "https://docs.example/mcp"
startup_timeout_sec = 20 # unknown to herder

[mcp_servers.docs.http_headers]
Authorization = "Bearer secret-token"

# a local one
[mcp_servers.db]
command = "/usr/bin/db-mcp"
args = ["--password", "hunter2"]
enabled = false

[profiles.fast]
model = "gpt-5-mini"
"#;

fn local(program: &str) -> McpServer {
    McpServer {
        command: vec![program.into(), "--quiet".into()],
        ..McpServer::default()
    }
}

fn put(server: &McpServer, force: bool) -> Edit<'static> {
    Edit::Put {
        server: Box::leak(Box::new(super::server_json(server))),
        force,
    }
}

#[test]
fn a_new_server_joins_and_everything_else_stays_byte_for_byte() {
    let text = edit(CONFIG, "echo", put(&local("/bin/echo-mcp"), false))
        .unwrap()
        .unwrap();
    assert!(
        text.contains("[mcp_servers.echo]\ncommand = \"/bin/echo-mcp\"\nargs = [\"--quiet\"]\n"),
        "{text}"
    );
    // Taking it away again gives the very text the person wrote.
    assert_eq!(edit(&text, "echo", Edit::Remove).unwrap().unwrap(), CONFIG);
    let rows = servers(&text).unwrap();
    let names: Vec<_> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["docs", "db", "echo"]);
}

#[test]
fn a_file_without_servers_gets_its_first_one() {
    for start in ["", "model = \"x\"\n"] {
        let text = edit(start, "echo", put(&local("echo"), false))
            .unwrap()
            .unwrap();
        assert!(text.contains("[mcp_servers.echo]"), "{text}");
        assert!(
            !text.contains("[mcp_servers]\n"),
            "no empty parent table: {text}"
        );
        assert!(text.starts_with(start));
    }
}

#[test]
fn switching_off_and_on_touches_only_the_switch() {
    let off = edit(CONFIG, "docs", Edit::Enabled(false)).unwrap().unwrap();
    assert!(
        off.contains("startup_timeout_sec = 20 # unknown to herder\nenabled = false\n"),
        "{off}"
    );
    assert!(!servers(&off).unwrap()[0].enabled);
    let on = edit(&off, "docs", Edit::Enabled(true)).unwrap().unwrap();
    assert_eq!(on, CONFIG);
    // Already so: nothing to write.
    assert_eq!(edit(CONFIG, "docs", Edit::Enabled(true)).unwrap(), None);
    assert_eq!(edit(CONFIG, "db", Edit::Enabled(false)).unwrap(), None);
    let db_on = edit(CONFIG, "db", Edit::Enabled(true)).unwrap().unwrap();
    assert!(!db_on.contains("enabled = false"), "{db_on}");
    assert!(db_on.contains("# a local one"));
}

#[test]
fn removing_drops_the_whole_server_and_its_sub_tables() {
    let text = edit(CONFIG, "docs", Edit::Remove).unwrap().unwrap();
    assert!(
        !text.contains("docs") && !text.contains("secret-token"),
        "{text}"
    );
    for kept in [
        "# mine, do not touch",
        "model = \"gpt-5\" # pinned",
        "[mcp_servers.db]",
        "[profiles.fast]",
    ] {
        assert!(text.contains(kept), "{kept} kept:\n{text}");
    }
    assert_eq!(edit(&text, "docs", Edit::Remove).unwrap(), None);
}

#[test]
fn a_taken_name_needs_force_and_an_equal_server_is_no_change() {
    let db = McpServer {
        command: vec![
            "/usr/bin/db-mcp".into(),
            "--password".into(),
            "hunter2".into(),
        ],
        ..McpServer::default()
    };
    // The same program, but the file also switches it off: not the same entry.
    assert_eq!(
        edit(CONFIG, "db", put(&db, false)),
        Err(EditError::NameTaken)
    );
    let replaced = edit(CONFIG, "db", put(&local("other"), true))
        .unwrap()
        .unwrap();
    assert!(replaced.contains("command = \"other\""), "{replaced}");
    assert!(replaced.contains("[profiles.fast]"));
    assert_eq!(
        edit(&replaced, "db", put(&local("other"), false)).unwrap(),
        None
    );
}

#[test]
fn unknown_names_and_broken_files_are_refused_without_a_rewrite() {
    assert_eq!(
        edit(CONFIG, "nope", Edit::Enabled(false)),
        Err(EditError::NotFound)
    );
    assert_eq!(
        edit("model = [", "x", Edit::Remove),
        Err(EditError::Unreadable)
    );
    assert_eq!(
        edit("mcp_servers = 3\n", "x", put(&local("a"), false)),
        Err(EditError::Unreadable)
    );
    assert_eq!(servers("model = ["), Err(EditError::Unreadable));
}

#[test]
fn remote_servers_keep_tokens_out_of_the_file_when_given_as_env_references() {
    let server = McpServer {
        url: Some("https://mcp.example/x".into()),
        headers: BTreeMap::from([
            ("Authorization".into(), "{env:MCP_TOKEN}".into()),
            ("X-Team".into(), "blue".into()),
        ]),
        ..McpServer::default()
    };
    let table = server_json(&server);
    assert_eq!(
        table,
        serde_json::json!({"url":"https://mcp.example/x",
            "http_headers":{"X-Team":"blue"},
            "env_http_headers":{"Authorization":"MCP_TOKEN"}})
    );
    let env = McpServer {
        command: vec!["srv".into()],
        environment: BTreeMap::from([
            ("API_KEY".into(), "{env:API_KEY}".into()),
            ("MODE".into(), "ro".into()),
        ]),
        cwd: Some("/tmp".into()),
        ..McpServer::default()
    };
    assert_eq!(
        server_json(&env),
        serde_json::json!({"command":"srv","cwd":"/tmp","env":{"MODE":"ro"},"env_vars":["API_KEY"]})
    );
}

#[test]
fn listing_shows_only_the_shape_never_arguments_or_headers() {
    let rows = servers(CONFIG).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (
            rows[0].transport,
            rows[0].target.as_deref(),
            rows[0].enabled
        ),
        ("http", Some("https://docs.example"), true)
    );
    assert_eq!(
        (
            rows[1].transport,
            rows[1].target.as_deref(),
            rows[1].enabled
        ),
        ("stdio", Some("db-mcp"), false)
    );
    let shown = format!("{rows:?}");
    for secret in ["secret-token", "hunter2", "--password", "/mcp"] {
        assert!(!shown.contains(secret), "{secret} leaked: {shown}");
    }
}

#[test]
fn skill_switches_restore_codex_config_byte_for_byte() {
    let original = "# keep\nmodel = \"gpt-5\"\n\n[[skills.config]]\nname = \"one\"\n\n[[skills.config]]\nname = \"two\"\nenabled = true\n";
    let names = vec!["one".to_owned(), "two".to_owned()];
    let disabled = edit_skill_states(original, &names, false).unwrap().unwrap();
    assert!(skill_disabled(&disabled, "one").unwrap());
    assert!(skill_disabled(&disabled, "two").unwrap());
    let restored = edit_skill_states(&disabled, &names, true).unwrap().unwrap();
    assert_eq!(restored, original);
}

#[test]
fn legacy_skill_switch_keeps_notes_and_a_manually_disabled_entry() {
    let original = "[[skills.config]]\nname = 'note'\nenabled  =  true  # keep\n\n[[skills.config]]\nname = 'manual'\nenabled = false # keep too\n";
    let note = ["note".to_owned(), "added".to_owned()];
    let disabled = edit_skill_states(original, &note, false).unwrap().unwrap();
    assert!(skill_disabled(&disabled, "note").unwrap());
    assert!(skill_disabled(&disabled, "added").unwrap());
    assert_eq!(edit_skill_states(&disabled, &note, false), Ok(None));
    let restored = edit_skill_states(&disabled, &note, true).unwrap().unwrap();
    assert_eq!(restored, original);

    let manual = ["manual".to_owned()];
    let enabled = edit_skill_states(&restored, &manual, true)
        .unwrap()
        .unwrap();
    assert_eq!(
        enabled,
        original.replace("false # keep too", "true # keep too")
    );
    assert_eq!(edit_skill_states(&enabled, &manual, true), Ok(None));
}

#[test]
fn clears_only_legacy_denies_at_the_observed_paths() {
    let text = concat!(
        "[[skills.config]]\npath = '/trial/path-a/SKILL.md'\nenabled = false\n\n",
        "[[skills.config]]\npath = '/trial/path-b/SKILL.md'\nenabled = false\n",
    );
    let next = edit_skill_config(text, &["one".into()], &["/trial/path-a/SKILL.md"], true)
        .unwrap()
        .unwrap();
    assert!(!next.contains("path-a"));
    assert!(next.contains("path-b"));
}

#[test]
fn the_last_matching_codex_skill_rule_wins() {
    let original = concat!(
        "[[skills.config]]\nname = 'one'\nenabled = false\n\n",
        "[[skills.config]]\nname = 'one'\nenabled = true\n",
    );
    let names = ["one".into()];
    assert!(!skill_disabled(original, "one").unwrap());
    assert_eq!(edit_skill_states(original, &names, true), Ok(None));
    let disabled = edit_skill_states(original, &names, false).unwrap().unwrap();
    assert!(skill_disabled(&disabled, "one").unwrap());
    assert_eq!(edit_skill_states(&disabled, &names, false), Ok(None));
    assert_eq!(edit_skill_states(&disabled, &names, true).unwrap().as_deref(), Some(original));
}
