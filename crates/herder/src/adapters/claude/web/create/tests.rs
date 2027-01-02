use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
};

fn task(dir: &Path, repos: &[&str]) -> Task {
    Task {
        config_dir: dir.into(),
        token_file: dir.join("token"),
        fire_url: String::new(),
        repositories: repos.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn owner_and_repository_coverage() {
    let dir = Path::new("/owner");
    let tasks = [
        task(Path::new("/other"), &["a/b", "c/d"]),
        task(dir, &["a/b"]),
        task(dir, &["c/d", "a/b"]),
    ];
    for (sources, expected) in [
        (vec![], None),
        (vec!["x/y"], None),
        (vec!["a/b", "c/d"], Some((2, vec![]))),
        (vec!["a/b", "x/y"], Some((1, vec!["x/y".to_string()]))),
    ] {
        let row = json!({"session_context":{"sources":sources}});
        assert_eq!(select(&tasks, dir, &row), expected);
    }
    let text = payload(
        "marker",
        &[],
        &format!("letters\nCut:\n{}end", "я".repeat(65536)),
    )
    .unwrap();
    assert_eq!(text.chars().count(), 65536);
    assert!(text.starts_with("marker\nletters") && text.ends_with("end"));
    assert!(payload("marker", &[], &"x".repeat(65536)).is_err());
}

#[test]
fn repositoryless_source_selects_profile_routine_with_no_missing_repositories() {
    let dir = Path::new("/tmp/claude-profile");
    let tasks = [
        task(dir, &["team/app"]),
        task(Path::new("/tmp/other"), &["team/other"]),
    ];
    let row = json!({"session_context":{"sources":[]}});
    assert_eq!(select(&tasks, dir, &row), Some((0, Vec::new())));
}

#[tokio::test]
async fn routine_posts_once_then_only_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join(".credentials.json"),
        json!({"claudeAiOauth":{"accessToken":"owner"}}).to_string(),
    )
    .unwrap();
    let mut task = task(dir, &["team/app"]);
    fs::write(&task.token_file, "fixture\n").unwrap();
    fs::set_permissions(&task.token_file, fs::Permissions::from_mode(0o600)).unwrap();
    for (status, id, count, outcome) in [
        (200, "cse_New", 2, "created"),
        (200, "session_New", 2, "created"),
        (400, "", 2, "not_created"),
        (401, "", 2, "not_created"),
        (403, "", 2, "not_created"),
        (404, "", 2, "not_created"),
        (429, "", 2, "not_created"),
        (500, "found", 4, "created"),
        (200, "", 4, "not_created"),
        (503, "unknown", 3, "unknown"),
    ] {
        let socket = crate::test_ports::loopback_listener();
        let base = format!("http://{}", socket.local_addr().unwrap());
        task.fire_url = format!("{base}/fire");
        let server = std::thread::spawn(move || {
            let mut text = String::new();
            for (i, stream) in socket.incoming().take(count).enumerate() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(&stream);
                let headers: Vec<_> = reader
                    .by_ref()
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|s| !s.is_empty())
                    .map(|s| s.to_lowercase())
                    .collect();
                let (code, body) = if i == 1 {
                    assert!(headers[0].starts_with("post /fire "));
                    assert!(headers.contains(&"authorization: bearer fixture".into()));
                    assert!(headers.contains(&"anthropic-version: 2026-10-21".into()));
                    let mut bytes = vec![
                        0;
                        headers
                            .iter()
                            .find_map(|s| s.strip_prefix("content-length: "))
                            .unwrap()
                            .parse()
                            .unwrap()
                    ];
                    reader.read_exact(&mut bytes).unwrap();
                    text = serde_json::from_slice::<Value>(&bytes).unwrap()["text"]
                        .as_str()
                        .unwrap()
                        .into();
                    assert!(text.contains("team/missing") && text.contains("letters"));
                    (
                        status,
                        json!({"type":"routine_fire","claude_code_session_id":id,"claude_code_session_url":format!("https://claude.ai/code/{id}")}),
                    )
                } else {
                    assert!(
                        headers[0].starts_with("get ")
                            && headers.contains(&"authorization: bearer owner".into())
                    );
                    (
                        200,
                        match i {
                            0 => {
                                json!({"id":"session_Old","session_context":{"sources":[{"url":"https://github.com/team/app.git"},"team/missing"]}})
                            }
                            2 if id == "unknown" => json!({}),
                            2 if id == "found" => {
                                json!({"data":[{"id":"session_New","connection_status":"connected","session_context":{"sources":[]},"created_at":chrono::Utc::now().to_rfc3339()}],"has_more":false})
                            }
                            3 if id == "found" => {
                                json!({"data":[{"payload":{"type":"user","client_platform":"fire_routine","message":{"role":"user","content":format!("saved prompt\n<routine-fire-payload>\nThe following was supplied by the caller\n{text}")}}}]})
                            }
                            _ => json!({"data":[],"has_more":false}),
                        },
                    )
                };
                write!(stream,"HTTP/1.1 {code} Answer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.to_string().len()).unwrap();
            }
        });
        let result = run(
            &format!("{base}/v1/sessions/"),
            &[dir.into()],
            &json!({"sourceSessionId":"session_Old","prompt":"letters"}),
            std::slice::from_ref(&task),
            Duration::ZERO,
        )
        .await;
        if outcome == "created" {
            assert_eq!(result.unwrap()["id"], "session_New");
        } else {
            assert_eq!(result.unwrap_err().data.unwrap()["outcome"], outcome);
        }
        server.join().unwrap();
    }
}
