use super::*;

#[test]
fn a_session_without_a_live_container_is_idle_not_stopped() {
    // "stopped" would register a human STOP that nobody pressed.
    for (connection, status) in [(json!("connected"), "running"), (json!("disconnected"), "idle"), (Value::Null, "idle")] {
        let row = json!({"id":"session_ABC","connection_status":connection});
        assert_eq!(session(&row, "now").unwrap()["status"], status, "{row}");
    }
}

#[test]
fn a_long_chat_is_read_back_only_for_so_long() {
    let seconds = Duration::from_secs;
    for (found, spent, on) in [(3, 1, true), (3, 8, false), (0, 8, true), (200, 1, false)] {
        assert_eq!(read_on(found, 200, seconds(spent), seconds(8)), on, "{found} after {spent}");
    }
}

/// Live 25.12 23:43: the messages of a chat with thousands of tool calls were never there in time, so
/// nothing of it could be read. Its start is not reached here either, but its newest words are given.
#[tokio::test]
async fn a_chat_too_long_to_read_in_time_gives_its_newest_messages() {
    use std::io::{BufRead, BufReader, Write};
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    std::thread::spawn(move || {
        for (page, stream) in socket.incoming().enumerate() {
            let mut stream = stream.unwrap();
            BufReader::new(&stream).lines().map(Result::unwrap).take_while(|line| !line.is_empty()).for_each(drop);
            let at = 1000 - page;
            let body = json!({"next_cursor":format!("before-{at}"),"data":[{"sequence_num":at.to_string(),
                "payload":{"type":"assistant","uuid":format!("u{at}"),"message":{"role":"assistant","content":format!("said {at}")}}}]})
            .to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let web = Web { raw_patience: Duration::ZERO, ..Web::at(api) };
    let (messages, whole) = web.recent("session_ABC", 200, 50).await.unwrap();
    assert_eq!((messages.len(), whole), (1, false), "{messages:?}");
    assert_eq!(messages[0]["text"], "said 1000");
}


#[tokio::test]
async fn recent_keeps_pages_already_read_when_a_later_page_fails() {
    use std::io::{BufRead, BufReader, Write};
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    std::thread::spawn(move || {
        for page in 0..2 {
            let (mut stream, _) = socket.accept().unwrap();
            BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .for_each(drop);
            if page == 0 {
                let body = json!({
                    "next_cursor":"next",
                    "data":[{
                        "sequence_num":"100",
                        "payload":{"type":"assistant","uuid":"u100","message":{"role":"assistant","content":"first"}}
                    }]
                }).to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        }
    });
    let web = Web::at(api);
    assert_eq!(web.raw_patience, Duration::from_secs(25));
    let (messages, whole) = web.recent("session_ABC", 200, 20).await.unwrap();
    assert_eq!(messages.len(), 1);
    assert!(!whole);
    assert_eq!(messages[0]["text"], "first");
}

#[test]
fn plural_profiles_win_and_keep_their_order() {
    let dirs = web_dirs(Some("/a/.claude-rc2:/a/.claude-web: :/a/.claude-rc2"), Some("/single"));
    assert_eq!(dirs, vec![PathBuf::from("/a/.claude-rc2"), PathBuf::from("/a/.claude-web")]);
    assert_eq!(web_dirs(None, Some("/single")), vec![PathBuf::from("/single")]);
    assert_eq!(web_dirs(Some(""), Some("/single")), vec![PathBuf::from("/single")]);
    assert!(web_dirs(Some("relative"), None).is_empty());
    assert!(web_dirs(None, None).is_empty());
}

#[test]
fn only_listings_fan_out_and_only_reads_fall_through() {
    assert_eq!(plan("listSessions"), Plan::EveryAccount);
    assert_eq!(plan("getSession"), Plan::FirstThatAnswers);
    assert_eq!(plan("getSessionMessages"), Plan::FirstThatAnswers);
    assert_eq!(plan("listChildren"), Plan::FirstThatAnswers);
    assert_eq!(plan("cancelTurn"), Plan::OwnerThenOnce);
}

#[test]
fn listing_keeps_the_accounts_that_answered() {
    let rows = combine(vec![Err(ERROR), Ok(json!([{"id":"session_A"}])), Ok(json!([{"id":"session_B"}]))]);
    assert_eq!(rows.unwrap(), json!([{"id":"session_A"},{"id":"session_B"}]));
    assert!(combine(vec![Err(ERROR), Err(ERROR)]).is_err());
    assert!(combine(vec![]).is_err());
}

#[test]
fn raw_text_keeps_the_newest_messages_that_fit() {
    let decode = |raw: &Value| String::from_utf8(STANDARD.decode(raw["bytes_base64"].as_str().unwrap()).unwrap()).unwrap();
    let empty = web_raw("session_A", &[]);
    assert_eq!((decode(&empty).as_str(), &empty["complete"]), ("", &json!(false)));
    assert_eq!(decode(&web_raw("session_A", &[json!({"n":1}), json!({"n":2})])), "{\"n\":1}\n{\"n\":2}");
    let long = json!("x".repeat(RAW_LIMIT - 10));
    assert_eq!(decode(&web_raw("session_A", &[json!({"n":1}), long.clone()])), long.to_string());
}

fn accounts(root: &Path) -> Vec<PathBuf> {
    ["first", "second"]
        .into_iter()
        .map(|token| {
            let dir = root.join(token);
            std::fs::create_dir(&dir).unwrap();
            let creds = json!({"claudeAiOauth":{"accessToken":token}}).to_string();
            std::fs::write(dir.join(".credentials.json"), creds).unwrap();
            dir
        })
        .collect()
}

/// Search and export take a session as raw text; a web session has no file.
#[tokio::test]
async fn a_web_session_has_a_raw_transcript() {
    use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
    use std::io::{BufRead, BufReader, Write};
    let root = tempfile::tempdir().unwrap();
    let dirs = accounts(root.path())[..1].to_vec();
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = socket.accept().unwrap();
        let line = BufReader::new(&stream).lines().map(Result::unwrap).take_while(|s| !s.is_empty()).next();
        let body = json!({"next_cursor":"","data":[
            {"sequence_num":"2","payload":{"type":"assistant","uuid":"u2","message":{"role":"assistant","content":[
                {"type":"tool_use","name":"mcp__hearthbot__post_message","input":{"text":"Готово"}}]}}},
            {"sequence_num":"1","payload":{"type":"user","uuid":"u1","message":{"role":"user","content":"найди иголку"}}}]})
        .to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        line.unwrap()
    });
    let profile = Profile::new("claude", &["init", "getRawTranscript"]).unwrap();
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"getRawTranscript","params":{"id":"session_ABC"}}"#;
    let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input) else { panic!() };
    let raw = across(&api, &dirs, &call).await.unwrap();
    let text = String::from_utf8(STANDARD.decode(raw["bytes_base64"].as_str().unwrap_or_default()).unwrap()).unwrap();
    let rows: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(rows.iter().map(|r| r["text"].as_str().unwrap()).collect::<Vec<_>>(), ["найди иголку", "Готово"]);
    assert_eq!(raw["complete"], false);
    assert_eq!(raw["source"], json!({"kind":"native-api","location":"session_ABC","format":"jsonl"}));
    assert!(server.join().unwrap().starts_with("GET /v1/code/sessions/cse_ABC/events"));
}

/// An interrupt goes once, to the account that owns the session; the
/// other account is only read, never asked to interrupt.
#[tokio::test]
async fn an_interrupt_is_sent_once_to_the_owning_account() {
    use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
    use std::io::{BufRead, BufReader, Read, Write};
    let root = tempfile::tempdir().unwrap();
    let dirs = accounts(root.path());
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut seen = vec![];
        for _ in 0..3 {
            let (mut stream, _) = socket.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let lines: Vec<_> =
                reader.by_ref().lines().map(Result::unwrap).take_while(|s| !s.is_empty()).collect();
            let second = lines.iter().any(|h| h.eq_ignore_ascii_case("authorization: Bearer second"));
            if lines[0].starts_with("POST") {
                let mut body = [0; 2];
                reader.read_exact(&mut body).unwrap();
            }
            seen.push((lines[0].clone(), second));
            let (status, body) = match (lines[0].starts_with("POST"), second) {
                (true, _) => ("204 No Content", String::new()),
                (false, true) => ("200 OK", json!({"id":"session_ABC"}).to_string()),
                (false, false) => ("404 Not Found", String::new()),
            };
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .unwrap();
        }
        seen
    });
    let profile = Profile::new("claude", &["init", "cancelTurn"]).unwrap().with_local_manifest().with_launcher_caps(&["quotaFallback"]);
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"cancelTurn","params":{"id":"session_ABC"}}"#;
    let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input) else { panic!() };
    assert_eq!(across(&api, &dirs, &call).await.unwrap(), json!({"ok":true}));
    let seen = server.join().unwrap();
    let get = "GET /v1/sessions/session_ABC HTTP/1.1".to_owned();
    let post = "POST /v1/sessions/session_ABC/interrupt HTTP/1.1".to_owned();
    assert_eq!(seen, vec![(get.clone(), false), (get, true), (post, true)]);
}

/// The session lives in the second account: the first answers 404.
#[tokio::test]
async fn a_session_is_read_from_the_account_that_owns_it() {
    use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
    use std::io::{BufRead, BufReader, Write};
    let root = tempfile::tempdir().unwrap();
    let mut dirs = vec![];
    for (name, token) in [("rc2", "first"), ("web", "second")] {
        let dir = root.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        let creds = json!({"claudeAiOauth":{"accessToken":token}}).to_string();
        std::fs::write(dir.join(".credentials.json"), creds).unwrap();
        dirs.push(dir);
    }
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut seen = vec![];
        for _ in 0..2 {
            let (mut stream, _) = socket.accept().unwrap();
            let reader = BufReader::new(&stream);
            let lines: Vec<_> = reader.lines().map(Result::unwrap).take_while(|s| !s.is_empty()).collect();
            let second = lines.iter().any(|h| h.eq_ignore_ascii_case("authorization: Bearer second"));
            seen.push((lines[0].clone(), second));
            let body = if second {
                json!({"id":"session_ABC","title":"Duet thread","connection_status":"connected",
                    "updated_at":"2026-12-22T21:00:00Z","session_context":{"cwd":"/w"}}).to_string()
            } else {
                String::new()
            };
            let status = if second { "200 OK" } else { "404 Not Found" };
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        seen
    });
    let profile = Profile::new("claude", &["init", "getSession"]).unwrap();
    let input = br#"{"jsonrpc":"2.0","id":1,"method":"getSession","params":{"id":"session_ABC"}}"#;
    let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input) else { panic!() };
    let row = across(&api, &dirs, &call).await.unwrap();
    assert_eq!(row["id"], "session_ABC");
    assert_eq!(row["title"], "Duet thread");
    assert_eq!(row["status"], "running");
    let seen = server.join().unwrap();
    assert_eq!(seen[0], ("GET /v1/sessions/session_ABC HTTP/1.1".to_owned(), false));
    assert_eq!(seen[1].1, true);
}
