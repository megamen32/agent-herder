use super::*;
use std::io::{BufRead, BufReader, Write};

fn ask() -> Value {
    json!({"payload":{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"AskUserQuestion","input":{"questions":[{"question":"Colour?","options":[{"label":"Blue","description":"Ocean"},{"label":"Green"}]}]}}]}}})
}

#[test]
fn web_question_projection() {
    let row = json!({"id":"session_ABC"});
    let request = json!({"payload":{"type":"control_request","request_id":"req","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"a","input":ask()["payload"]["message"]["content"][0]["input"]}}});
    let reply = json!({"payload":{"type":"control_response","response":{"request_id":"req","subtype":"success","response":{"updatedInput":{"answers":{"Colour?":"Green"}}}}}});
    let decision = json!({"payload":{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b","name":"mcp__hearthbot__request_decision","input":{"question":"Ship?","options":[{"label":"Yes","consequence":"Publish"}]}}]}}});
    let receipt = json!({"payload":{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","content":[{"type":"text","text":"{\"message_id\":\"card\"}"}]}]}}});
    let thread = json!({"id":"session_ABC","thread":"cmsg_abcdefghijklmnopqrstuvwx123","open_decisions":["card"]});
    for (source, events, count) in [
        (&row, vec![request.clone(), ask()], 1),
        (&row, vec![reply, request, ask()], 0),
        (&thread, vec![receipt.clone(), decision.clone()], 1),
        (&row, vec![receipt, decision], 0),
    ] {
        let cards = questions::project(source, &events);
        assert_eq!(cards.len(), count);
        if source == &thread {
            assert_eq!(
                cards[0]["url"],
                "https://claude.ai/code/project/chan_abcdefghijklmnopqrstuvwx?thread=cmsg_abcdefghijklmnopqrstuvwx123"
            );
            assert_eq!(
                cards[0]["fields"][0]["options"][0]["description"],
                "Publish"
            );
        }
    }
}

#[tokio::test]
async fn web_question_disappears_after_external_reply() {
    let socket = crate::test_ports::loopback_listener();
    let web = Web::at(format!(
        "http://{}/v1/sessions/",
        socket.local_addr().unwrap()
    ));
    let server = std::thread::spawn(move || {
        let answer = json!({"payload":{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}});
        for page in [json!([ask()]), json!([answer, ask()])] {
            let (mut stream, _) = socket.accept().unwrap();
            let mut reader = BufReader::new(&stream).lines().map(Result::unwrap);
            assert!(
                reader
                    .next()
                    .unwrap()
                    .starts_with("GET /v1/code/sessions/cse_ABC/events?")
            );
            reader.take_while(|s| !s.is_empty()).for_each(drop);
            let body = json!({"data":page}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    });
    let mut cache = questions::Cache::default();
    let mut rows = vec![json!({"id":"session_ABC","session_status":"waiting","updated_at":"one"})];
    let (open, failed) = cache.scan(&web, &rows).await;
    assert!(!failed);
    assert_eq!(open[0]["fields"][0]["options"][0]["label"], "Blue");
    assert_eq!(open[0]["read_only"], true);
    assert_eq!(open[0]["url"], "https://claude.ai/code/cse_ABC");
    rows[0]["session_status"] = json!("idle");
    rows[0]["updated_at"] = json!("two");
    assert_eq!(cache.scan(&web, &rows).await, (vec![], false));
    assert_eq!(cache.scan(&web, &rows).await, (vec![], false));
    server.join().unwrap();
}

#[tokio::test]
async fn web_question_rate_limit_stops_further_reads() {
    let socket = crate::test_ports::loopback_listener();
    let mut web = Web::at(format!(
        "http://{}/v1/sessions/",
        socket.local_addr().unwrap()
    ));
    web.pause = Some(Default::default());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = socket.accept().unwrap();
        BufReader::new(&stream)
            .lines()
            .map(Result::unwrap)
            .take_while(|s| !s.is_empty())
            .for_each(drop);
        write!(stream,"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    for _ in 0..2 {
        assert!(matches!(
            web.fetch_checked("../sessions", &[], false).await,
            Err(super::super::link::Failure::Wait(_))
        ));
    }
    server.join().unwrap();
}
