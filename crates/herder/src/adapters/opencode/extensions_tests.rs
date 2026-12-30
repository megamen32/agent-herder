//! Shapes are recorded from OpenCode 2.6.7 (`tests/fixtures/opencode-extensions-2.6.7.json`);
//! every private value in the record is the word SECRET.
use super::*;
use crate::{
    config::Profile,
    domain::address::{InstanceRef, NodeRef},
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const HOME: &str = "/home/u";
const PROJECT: &str = "/home/u/work/proj/sub";

fn recorded() -> Value {
    serde_json::from_str(include_str!(
        "../../../tests/fixtures/opencode-extensions-2.6.7.json"
    ))
    .unwrap()
}

fn at(directory: &str) -> Place<'_> {
    Place {
        directory,
        home: Some(HOME),
    }
}

#[test]
fn scope_follows_the_directory_that_owns_the_file() {
    use ExtensionScope::*;
    for (path, expected) in [
        ("/home/u/.config/opencode/opencode.json", Global),
        ("/home/u/.agents/skills/ga/SKILL.md", Global),
        ("/home/u/.opencode/opencode.json", Global),
        ("/home/u/opencode.json", Global),
        ("/etc/opencode/opencode.json", Global),
        ("/opencode.json", Global),
        ("/home/u/work/proj/opencode.json", Project),
        ("/home/u/work/opencode.json", Project),
        ("/home/u/work/proj/.opencode/skills/pa/SKILL.md", Project),
        ("/home/u/work/proj/sub/docs/skills/x/SKILL.md", Project),
        ("/home/u/work/project-two/opencode.json", Global),
    ] {
        assert_eq!(scope(path, &at(PROJECT)), expected, "{path}");
    }
    let worktree = "/home/u/.claude/worktrees/x";
    assert_eq!(
        scope(
            "/home/u/.claude/worktrees/x/.opencode/opencode.json",
            &at(worktree)
        ),
        Project
    );
    assert_eq!(scope("/home/u/opencode.json", &at(HOME)), Global);
}

#[test]
fn only_origins_survive_in_text() {
    for (text, expected) in [
        ("plain failure", "plain failure"),
        (
            "HTTP 401 at https://u:p@h.example/a/b?k=SECRET",
            "HTTP 401 at https://h.example",
        ),
        ("(url=http://127.0.0.1:9/x?t=1)", "(url=http://127.0.0.1:9"),
        ("://broken", "[url]"),
    ] {
        assert_eq!(without_url_details(text), expected);
    }
    assert_eq!(
        without_url_details(&"я".repeat(900)).chars().count(),
        TEXT_LIMIT
    );
    let server = json!({"command":["/bin/x","--key=abc"],"environment":{"T":"tok en-value"}});
    assert_eq!(
        public_error("spawn (/bin/x --key=resolved)", Some(&server)),
        "spawn (/bin/x […]"
    );
    assert_eq!(
        public_error("exited: en-value --key=abc", Some(&server)),
        "exited: […] […]"
    );
    assert!(!public_error("spawn SECRET", None).contains("SECRET"));
}

#[test]
fn rows_join_live_status_with_the_file_that_declares_the_server() {
    let shapes = recorded();
    let rows = mcp_rows(
        &shapes["mcp_project"],
        &shapes["config_project"],
        &at(PROJECT),
    );
    let view: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.name.as_str(),
                row.scope,
                row.status.as_str(),
                row.transport.as_deref(),
                row.target.as_deref(),
            )
        })
        .collect();
    use ExtensionScope::*;
    assert_eq!(
        view,
        [
            ("both", Project, "disabled", Some("stdio"), Some("true")),
            (
                "glob",
                Global,
                "disabled",
                Some("http"),
                Some("http://127.0.0.1:9")
            ),
            (
                "nobin",
                Project,
                "failed",
                Some("stdio"),
                Some("absent-bin")
            ),
            (
                "proj",
                Project,
                "failed",
                Some("http"),
                Some("http://127.0.0.1:9")
            ),
            ("rt", Runtime, "disabled", None, None),
        ]
    );
}

#[test]
fn an_unlisted_server_is_reported_and_old_style_entries_count() {
    let config = json!([{"type":"document","path":"/home/u/.config/opencode/opencode.json",
        "info":{"mcp":{"timeout":{"startup":1},"old":{"type":"local","command":["a"],"enabled":false},
        "servers":{"new":{"type":"remote","url":"https://x.example/mcp"}}}}}]);
    let empty = json!({"data":[]});
    let place = at(HOME);
    assert!(unsettled(&empty, &config, &place));
    let statuses: Vec<_> = mcp_rows(&empty, &config, &place)
        .into_iter()
        .map(|row| (row.name, row.status))
        .collect();
    assert_eq!(
        statuses,
        [
            ("new".to_owned(), "not_loaded".to_owned()),
            ("old".to_owned(), "disabled".to_owned())
        ]
    );
    for (status, waits) in [("pending", true), ("connected", false), ("failed", false)] {
        let mcp = json!({"data":[{"name":"new","status":{"status":status}}]});
        assert_eq!(unsettled(&mcp, &config, &place), waits, "{status}");
    }
}

fn look(shapes: &Value, moment: &str) -> Snapshot {
    Snapshot {
        mcp: Some(shapes[format!("mcp_{moment}")].clone()),
        skills: Some(shapes[format!("skill_{moment}")].clone()),
    }
}

#[test]
fn a_listing_settles_after_two_equal_looks_with_every_server_known() {
    let shapes = recorded();
    let config = &shapes["config_project"];
    let mut pending = look(&shapes, "project");
    pending.mcp.as_mut().unwrap()["data"][3]["status"] = json!({"status":"pending"});
    let empty = Snapshot::default();
    let (first, full) = (look(&shapes, "first"), look(&shapes, "project"));
    for (name, previous, now, expected) in [
        ("only one look", &empty, &full, false),
        ("the list has grown", &first, &full, false),
        (
            "equal, but enabled servers are missing",
            &first,
            &first,
            false,
        ),
        ("equal, but one is connecting", &pending, &pending, false),
        ("equal and complete", &full, &full, true),
    ] {
        assert_eq!(
            settled(previous, now, config, Some(PROJECT)),
            expected,
            "{name}"
        );
    }
}

#[test]
fn skills_take_their_scope_from_their_path() {
    use ExtensionScope::*;
    let skills = json!({"data":[
        {"id":"a","name":"A","path":"skill://a/SKILL.md","description":"d".repeat(900),"content":"BODY"},
        {"id":"b","path":"/home/u/.agents/skills/b/SKILL.md"},
        {"name":"c","path":"/home/u/work/proj/.opencode/skills/c/SKILL.md"},
        {"id":"d"},
        {"path":"/nameless/SKILL.md"}]});
    let permissions =
        SkillPermissions::from_json(r#"{"permission":{"skill":{"b*":"allow","b":"deny"}}}"#)
            .unwrap();
    let rows = skill_rows(&skills, &at(PROJECT), &permissions);
    let view: Vec<_> = rows
        .iter()
        .map(|row| (row.name.as_str(), row.scope))
        .collect();
    assert_eq!(
        view,
        [
            ("a", Builtin),
            ("b", Global),
            ("c", Project),
            ("d", Runtime)
        ]
    );
    assert_eq!(rows[0].description.as_ref().unwrap().len(), TEXT_LIMIT);
    assert_eq!(rows[0].status, "loaded");
    assert_eq!(rows[1].status, "disabled");
}

#[test]
fn without_a_project_its_rows_are_left_out() {
    let shapes = recorded();
    let config = &shapes["config_project"];
    let now = look(&shapes, "project");
    let names = |project| -> Vec<String> {
        rows(&now, config, &SkillPermissions::default(), project)
            .into_iter()
            .map(|row| row.name)
            .collect()
    };
    assert_eq!(
        names(None),
        ["glob", "rt", "opencode", "report", "browser", "ga"]
    );
    assert_eq!(names(Some(PROJECT)).len(), 10);
}

/// Answers like the recorded instance: a location is empty on the first look.
async fn stand(looks: Arc<Mutex<Vec<String>>>) -> OpenCodeConnection {
    let listener = crate::test_ports::loopback_listener_async();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let shapes = recorded();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap();
            let target = head.split_whitespace().nth(1).unwrap().to_owned();
            let url = Url::parse(&format!("http://stand{target}")).unwrap();
            let directory = url
                .query_pairs()
                .find(|(key, _)| key == "location[directory]")
                .map(|(_, value)| value.into_owned());
            let kind = url.path().trim_start_matches("/api/").to_owned();
            let first = {
                let mut looks = looks.lock().unwrap();
                let first = !looks.contains(&target);
                looks.push(target);
                first
            };
            let (status, body) = match (kind.as_str(), directory.as_deref()) {
                ("/openapi.json", _) => (
                    200,
                    json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}),
                ),
                (_, Some("/nonexistent/x")) => (404, shapes["missing"].clone()),
                ("mcp" | "skill", _) if first => (200, shapes[format!("{kind}_first")].clone()),
                (_, Some(PROJECT)) => (200, shapes[format!("{kind}_project")].clone()),
                (_, None) => (200, shapes[format!("{kind}_default")].clone()),
                _ => (500, Value::Null),
            };
            let body = body.to_string();
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let instance = InstanceRef {
        node: NodeRef("n".into()),
        instance_id: "oc".into(),
    };
    let profile = Profile {
        runtime_cwd: "/".into(),
        worktree_root: "/".into(),
        endpoint: Some(endpoint),
        secret_ref: None,
    };
    OpenCodeConnection::open(instance, &profile, None)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_listing_waits_for_the_location_and_never_shows_private_values() {
    let peer = stand(Arc::default()).await;
    let project = list(&peer, &ExtensionKind::ALL, Some(PROJECT))
        .await
        .unwrap();
    let names: Vec<_> = project.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(
        names,
        ["both", "glob", "nobin", "proj", "rt", "opencode", "report", "browser", "ga", "pa"]
    );
    let text = serde_json::to_string(&project).unwrap();
    assert!(!text.contains("SECRET") && !text.contains("BODY"), "{text}");

    let global = list(&peer, &[ExtensionKind::Mcp], None).await.unwrap();
    let global: Vec<_> = global
        .iter()
        .map(|row| (row.name.as_str(), row.scope))
        .collect();
    assert_eq!(
        global,
        [
            ("both", ExtensionScope::Global),
            ("glob", ExtensionScope::Global)
        ]
    );
    assert_eq!(
        list(&peer, &[ExtensionKind::Mcp], Some("/nonexistent/x")).await,
        Err(ExtensionReadError::ProjectNotFound)
    );
    assert_eq!(list(&peer, &[], None).await, Ok(vec![]));
}
