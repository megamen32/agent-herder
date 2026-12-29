#![cfg(unix)]
use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[tokio::test]
async fn owner_only_one_attempt_and_read_back() {
    for case in [
        "created",
        "refused",
        "found",
        "absent",
        "unreadable",
        "dirty",
        "bad-json",
    ] {
        scenario(case).await;
    }
}

async fn scenario(case: &'static str) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let folder = root.join("repo");
    fs::create_dir(&folder).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &[
            "-c",
            "user.email=test@example.org",
            "-c",
            "user.name=test",
            "commit",
            "--allow-empty",
            "-m",
            "test",
        ],
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/project.git",
        ],
    ] {
        git(&folder, args).await.unwrap();
    }
    if case == "dirty" {
        fs::write(folder.join("private"), "uncommitted").unwrap();
    }
    let dirs = [root.join("other"), root.join("owner")];
    for dir in &dirs {
        fs::create_dir(dir).unwrap();
        let token = dir.file_name().unwrap().to_str().unwrap();
        fs::write(
            dir.join(".credentials.json"),
            json!({"claudeAiOauth":{"accessToken":token,"expiresAt":4102444800000_i64}})
                .to_string(),
        )
        .unwrap();
    }
    let cli = root.join("claude");
    let action = match case {
        "created" => r#"echo '{"ok":true,"session_id":"session_New","not_applied":["model"]}'"#,
        "refused" => {
            "echo 'With --print, --cloud sends the prompt to an existing cloud session' >&2; exit 1"
        }
        "bad-json" => "echo broken",
        _ => "sleep 10",
    };
    fs::write(
        &cli,
        format!(
            "#!/bin/sh\necho \"$CLAUDE_CONFIG_DIR $PWD $*\" >> ../calls\ncat > ../input\n{action}\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let launch = Launch {
        remote: ".",
        cli,
        folders: json!({"example/project":folder}),
        deadline: Duration::from_millis(500),
        again: Duration::ZERO,
    };
    let opts = json!({"sourceSession":"session_Old","topic":"team","letters":[3,5],"prompt":"task","cwd":folder,"name":"handover"});
    let marker = contract::marker(&opts).unwrap();
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    let lists = Arc::new(AtomicUsize::new(0));
    let count = lists.clone();
    let key = marker.clone();
    let addr = socket.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for stream in socket.incoming() {
            let mut stream = stream.unwrap();
            let lines: Vec<_> = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|l| !l.is_empty())
                .collect();
            if lines.is_empty() {
                break;
            }
            let request = &lines[0];
            assert!(request.starts_with("GET /v1/sessions/"));
            let owner = lines.iter().any(|s| s.ends_with("Bearer owner"));
            let mut status = "200 OK";
            let body = if !owner {
                assert!(request.contains("/session_Old"));
                status = "404 Not Found";
                Value::Null
            } else if request.contains("/session_Old") {
                json!({"id":"session_Old","configured_model":"old-model","session_context":{"sources":[{"url":"https://github.com/example/project"}]}})
            } else if request.contains("/session_New/events") {
                json!({"data":[{"payload":{"type":"user","message":{"content":format!("{key}\ntask")}}}]})
            } else if request.contains("/session_New") {
                json!({"id":"session_New","configured_model":"actual","bound_device_uuid":"test"})
            } else {
                assert!(request.contains("?limit=100"));
                count.fetch_add(1, Ordering::SeqCst);
                match case {
                    "found" | "bad-json" => json!({"data":[{"id":"session_New","created_at":"2099-01-01T00:00:00Z"}]}),
                    "unreadable" => {status = "503 Unavailable"; Value::Null},
                    _ => json!({"data":[]}),
                }
            }.to_string();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let result = launch.run(&api, &dirs, &opts).await;
    drop(std::net::TcpStream::connect(addr).unwrap());
    server.join().unwrap();
    match case {
        "unreadable" => assert_eq!(result, Err(ERROR)),
        "refused" | "absent" | "dirty" => assert_eq!(result, Err(OLD)),
        _ => {
            let row = result.unwrap();
            assert_eq!(row["id"], "session_New");
            assert_eq!(row["model"], "actual");
            assert_eq!(row["meta"]["boundDevice"], true);
            assert_eq!(row["meta"]["notApplied"], case == "created");
        }
    }
    assert_eq!(
        lists.load(Ordering::SeqCst),
        match case {
            "absent" => 2,
            "found" | "bad-json" | "unreadable" => 1,
            _ => 0,
        }
    );
    if case == "dirty" {
        assert!(!root.join("calls").exists());
        return;
    }
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        format!(
            "{} {} -p --cloud --output-format json --model old-model\n",
            dirs[1].display(),
            folder.display()
        )
    );
    assert_eq!(
        fs::read_to_string(root.join("input")).unwrap(),
        format!("{marker}\ntask")
    );
}
