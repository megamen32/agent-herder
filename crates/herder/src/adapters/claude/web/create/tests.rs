use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
};

#[test]
fn decisions() {
    for (raw, expected) in [
        (
            r#"{"ok":true,"session_id":"session_A"}"#,
            Receipt::Created("session_A".into()),
        ),
        (
            "With --print, --cloud sends the prompt to an existing cloud session",
            Receipt::Refused,
        ),
        (r#"{"ok":true,"session_id":"../bad"}"#, Receipt::Unknown),
        ("broken", Receipt::Unknown),
    ] {
        assert_eq!(contract::receipt(raw, ""), expected);
    }
    for (sources, valid) in [
        (json!([]), false),
        (json!([{}, {}]), false),
        (json!([{"url":"https://github.com/team/app.git"}]), true),
    ] {
        assert_eq!(
            contract::source(&json!({"session_context":{"sources":sources}})).is_some(),
            valid
        );
    }
    assert_eq!(
        contract::repo("git@github.com:team/app.git"),
        contract::repo("https://github.com/team/app")
    );
}

#[tokio::test]
async fn one_creation_on_owner_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let folder = root.join("checkout");
    fs::create_dir(&folder).unwrap();
    let git = |args: &[&str]| {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(&folder)
            .output()
            .unwrap()
            .status
            .success())
    };
    git(&["init", "-b", "main"]);
    git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=a@b",
        "commit",
        "--allow-empty",
        "-m",
        "start",
    ]);
    let url = format!("file://{}", folder.display());
    git(&["remote", "add", "origin", &url]);
    let dirs = [root.join("other"), root.join("owner")];
    for (dir, token) in dirs.iter().zip(["other", "owner"]) {
        fs::create_dir(dir).unwrap();
        fs::write(
            dir.join(".credentials.json"),
            json!({"claudeAiOauth":{"accessToken":token}}).to_string(),
        )
        .unwrap();
    }
    let cli = root.join("claude");
    let log = dirs[1].join("log");
    let config = Config {
        cli: cli.clone(),
        folders: BTreeMap::from([(url.clone(), folder.clone())]),
        timeout: Duration::from_millis(400),
        delay: Duration::ZERO,
    };
    for (case, requests, outcome) in [
        ("dirty", 2, "not_created"),
        ("created", 3, "created"),
        ("refused", 2, "not_created"),
        ("found", 5, "created"),
        ("absent", 4, "not_created"),
        ("unreadable", 3, "unknown"),
        ("bad", 3, "unknown"),
    ] {
        let dirty = folder.join("dirty");
        if case == "dirty" {
            fs::write(&dirty, "secret").unwrap();
        }
        let action = match case {
            "created" => r#"echo '{"ok":true,"session_id":"session_New","not_applied":["model"]}'"#,
            "refused" => "echo 'With --print, --cloud sends the prompt to an existing cloud session' >&2; exit 1",
            "bad" => "echo broken",
            _ => "sleep 10",
        };
        fs::write(&cli,format!("#!/bin/sh\necho \"$PWD $*\" >>\"$CLAUDE_CONFIG_DIR/log\"\ncat >>\"$CLAUDE_CONFIG_DIR/log\"\n{action}\n")).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = crate::test_ports::loopback_listener();
        let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
        let path = log.clone();
        let source = url.clone();
        let server = std::thread::spawn(move || {
            for (i, stream) in socket.incoming().take(requests).enumerate() {
                let mut stream = stream.unwrap();
                let headers: Vec<_> = BufReader::new(&stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|s| !s.is_empty())
                    .collect();
                let token = if i == 0 { "other" } else { "owner" };
                assert!(headers
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&format!("authorization: Bearer {token}"))));
                assert!(headers[0].starts_with("GET "));
                let body = match headers[0].split_whitespace().nth(1).unwrap() {
                    "/v1/sessions/session_Old" if i==0 => json!({}),
                    "/v1/sessions/session_Old" => json!({"id":"session_Old","session_context":{"model":"opus","sources":[{"url":source}]}}),
                    "/v1/sessions/session_New" => json!({"id":"session_New","configured_model":"sonnet","bound_device_uuid":"device"}),
                    "/v1/sessions/?limit=100" => match case {
                        "absent" => json!({"data":[],"has_more":false}),
                        "found" => json!({"data":[{"id":"session_New","created_at":chrono::Utc::now().to_rfc3339()}],"has_more":false}),
                        _ => json!({}),
                    },
                    p if p.starts_with("/v1/code/sessions/cse_New/events?") => {
                        let text = fs::read_to_string(&path).unwrap();
                        json!({"data":[{"payload":{"type":"user","message":{"role":"user","content":text.lines().skip(1).collect::<Vec<_>>().join("\n")}}}]})
                    },
                    p => panic!("{p}"),
                }.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let answer = run(
            &api,
            &dirs,
            &json!({"sourceSessionId":"session_Old","prompt":"task"}),
            &config,
        )
        .await;
        if outcome == "created" {
            let row = answer.unwrap();
            assert_eq!(row["id"], "session_New");
            assert_eq!(row["model"], "sonnet");
            assert_eq!(row["bound_device_uuid"], "device");
        } else {
            assert_eq!(
                answer.unwrap_err().data.unwrap()["outcome"],
                outcome,
                "{case}"
            );
        }
        server.join().unwrap();
        assert!(!dirs[0].join("log").exists());
        if case == "dirty" {
            assert!(!log.exists());
            fs::remove_file(dirty).unwrap();
            continue;
        }
        let text = fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 3, "{text}");
        assert_eq!(
            text.lines().next().unwrap(),
            format!(
                "{} -p --cloud --output-format json --model opus",
                folder.display()
            )
        );
        assert!(text.ends_with("\ntask"));
        fs::remove_file(&log).unwrap();
    }
}
