use super::*;
use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

const START: &str = "2026-12-12T00:00:00Z";
const EVENTS: i64 = 4000;

fn stamp(minutes: i64) -> String {
    let start = chrono::DateTime::parse_from_rfc3339(START).unwrap();
    (start + chrono::Duration::minutes(minutes)).with_timezone(&chrono::Utc).to_rfc3339()
}

/// Event `n` of a long session happened `n` minutes after its start.
fn event(n: i64) -> Value {
    let payload = match n % 3 {
        0 => json!({"type":"user","uuid":format!("u{n}"),"message":{"role":"user","content":format!("ask {n}")}}),
        1 => json!({"type":"assistant","uuid":format!("u{n}"),"message":{"role":"assistant","content":[
            {"type":"text","text":format!("say {n}")},
            {"type":"tool_use","name":"Bash","input":{"command":format!("run {n}")}}]}}),
        _ => json!({"type":"system"}),
    };
    json!({"sequence_num":n.to_string(),"created_at":stamp(n),"payload":payload})
}

fn number(path: &str, key: &str) -> Option<i64> {
    path.split(['?', '&']).find_map(|pair| pair.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
}

fn reply(path: &str) -> Option<Value> {
    if path.starts_with("/v1/code/sessions/cse_01Long/events") {
        let from = number(path, "cursor").unwrap_or(EVENTS);
        let limit = number(path, "limit").unwrap();
        let end = (from - limit).max(0);
        let rows: Vec<_> = (end + 1..=from).rev().map(event).collect();
        return Some(json!({"data":rows,"next_cursor":if end == 0 { json!("") } else { json!(end.to_string()) }}));
    }
    if path.starts_with("/v1/code/sessions/cse_01Opaque/events") {
        return Some(if path.contains("cursor=b") {
            json!({"data":[event(2000), event(1)],"next_cursor":""})
        } else {
            json!({"data":[event(3999)],"next_cursor":"b"})
        });
    }
    path.starts_with("/v1/code/channels/chan_014JADyr4bYBVmxFEcaAgG3g/timeline").then(|| {
        json!({"data":[
            {"id":"late","created_at":stamp(3000),"body":"late"},
            {"id":"then","created_at":stamp(2000),"body":"in the room"},
            {"id":"early","created_at":stamp(10),"body":"early"}],"next_cursor":"never-asked"})
    })
}

fn claude_ai(asked: Arc<AtomicUsize>) -> String {
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in socket.incoming() {
            let asked = asked.clone();
            std::thread::spawn(move || {
                let mut stream = stream.unwrap();
                asked.fetch_add(1, Ordering::SeqCst);
                let lines = BufReader::new(&stream).lines().map(Result::unwrap);
                let head = lines.take_while(|line| !line.is_empty()).collect::<Vec<_>>().swap_remove(0);
                let (status, body) = match head.split(' ').nth(1).and_then(reply) {
                    Some(body) => ("200 OK", body.to_string()),
                    None => ("404 Not Found", String::new()),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    api
}

fn call(ids: &[&str], from: i64, to: i64) -> Call {
    let ms = |minutes: i64| chrono::DateTime::parse_from_rfc3339(&stamp(minutes)).unwrap().timestamp_millis();
    let profile = Profile::new("claude", &["init", "listHistory"]).unwrap();
    let input = json!({"jsonrpc":"2.0","id":1,"method":"listHistory",
        "params":{"options":{"ids":ids,"fromMs":ms(from),"toMs":ms(to)}}})
    .to_string();
    let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input.as_bytes()) else { panic!() };
    call
}

#[tokio::test]
async fn the_hours_of_a_long_session_are_found_without_reading_all_of_it() {
    let asked = Arc::new(AtomicUsize::new(0));
    let webs = vec![Web::at(claude_ai(asked.clone()))];
    let call = call(&["session_01Long"], 1998, 2002);
    let result = history(&webs, &call, Duration::from_secs(10)).await.unwrap();
    let said: Vec<_> = result["entries"].as_array().unwrap().iter().map(|row| (row["role"].as_str().unwrap(), row["text"].as_str().unwrap())).collect();
    assert_eq!(said, [("user", "ask 1998"), ("assistant", "say 1999"), ("tool", "Bash {\"command\":\"run 1999\"}"), ("user", "ask 2001")]);
    assert_eq!((&result["read"], &result["pending"]), (&json!(["session_01Long"]), &json!([])));
    let first = asked.load(Ordering::SeqCst);
    assert!(first < 12, "{first} requests");
    // What is past does not change, so it is not asked for twice.
    assert_eq!(history(&webs, &call, Duration::from_secs(10)).await.unwrap(), result);
    assert_eq!(asked.load(Ordering::SeqCst), first);
}

#[tokio::test]
async fn a_cursor_of_another_kind_and_a_channel_are_read_page_by_page() {
    let webs = vec![Web::at(claude_ai(Arc::default()))];
    let room = "chan_014JADyr4bYBVmxFEcaAgG3g";
    let result = history(&webs, &call(&["session_01Opaque", room, "session_01Gone"], 1990, 2010), Duration::from_secs(10)).await.unwrap();
    let mut said: Vec<_> = result["entries"].as_array().unwrap().iter().map(|row| (row["id"].as_str().unwrap(), row["text"].as_str().unwrap())).collect();
    said.sort_unstable();
    assert_eq!(said, [(room, "in the room")], "event 2000 is a system one");
    assert_eq!(result["read"], json!(["session_01Opaque", room]));
    assert_eq!(result["pending"], json!([]), "a session no account opens is not waited for");
}

#[tokio::test]
async fn an_answer_does_not_wait_for_a_slow_read() {
    let webs = vec![Web::at(claude_ai(Arc::default()))];
    let slow = call(&["session_01Long"], 100, 130);
    let result = history(&webs, &slow, Duration::ZERO).await.unwrap();
    assert_eq!((&result["read"], &result["pending"]), (&json!([]), &json!(["session_01Long"])));
    // The read goes on, and the next question finds it done.
    let result = history(&webs, &slow, Duration::from_secs(10)).await.unwrap();
    assert_eq!(result["read"], json!(["session_01Long"]));
}

#[test]
fn table_the_next_probe_halves_what_is_left() {
    for (low, high, expected) in [(0, 4000, Some(2000)), (1900, 2100, None), (1900, 2101, Some(2000)), (0, 0, None)] {
        assert_eq!(probe(low, high), expected, "{low}..{high}");
    }
}

#[test]
fn table_an_answer_keeps_whole_sessions_that_fit() {
    let entry = |id: &str, size: usize| vec![json!({"id":id,"text":"x".repeat(size)})];
    let done = [("a".to_owned(), Some(Arc::new(entry("a", 10)))), ("b".to_owned(), Some(Arc::new(entry("b", 500)))), ("c".to_owned(), None)];
    let result = answer(&done, 200);
    assert_eq!((&result["read"], &result["pending"]), (&json!(["a"]), &json!(["b", "c"])));
    // One that never fits is still given alone, or it would be asked for forever.
    assert_eq!(answer(&done[1..], 200)["read"], json!(["b"]));
}
