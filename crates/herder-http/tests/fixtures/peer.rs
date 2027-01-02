//! Loopback launcher's synthetic AHAP peer. Each session owns its journal.
use chrono::{DateTime, TimeDelta, Utc};
mod observations;
mod profile_ahap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, Write},
    path::PathBuf,
    time::SystemTime,
};

#[derive(Serialize, Deserialize)]
struct Session {
    info: Value,
    messages: Vec<Value>,
}

fn answer(
    sessions: &mut Vec<Session>,
    request: &Value,
    now: DateTime<Utc>,
    cwd: &PathBuf,
) -> Value {
    let params = &request["params"];
    match request["method"].as_str().unwrap() {
        "initialize" => json!({"harness":"chatgpt","capabilities":{"methods":[
            "init","listSessions","getSession","createSession","getSessionMessages","sendMessage"
        ],"deliveryModes":["queue"]}}),
        "init" => Value::Null,
        "createSession" => {
            let n = sessions.len() + 1;
            let (id, title, activity) = if n == 1 {
                ("http-session".into(), "HTTP fixture session".into(), now)
            } else {
                (
                    format!("http-session-{n}"),
                    format!("HTTP fixture session {n}"),
                    now - TimeDelta::days(2),
                )
            };
            let info = json!({"id":id,"title":title,"harness":"chatgpt","status":"idle",
                "meta":{"nativeStateObserved":true},"cwd":cwd,"lastActivity":activity.to_rfc3339()});
            sessions.push(Session {
                info: info.clone(),
                messages: vec![],
            });
            info
        }
        "listSessions" => sessions.iter().map(|s| s.info.clone()).collect(),
        method => {
            let Some(s) = sessions.iter_mut().find(|s| s.info["id"] == params["id"]) else {
                return Value::Null;
            };
            match method {
                "getSession" => s.info.clone(),
                "getSessionMessages" => json!(s.messages),
                "sendMessage" => {
                    let options = &params["options"];
                    let text = options["message"].as_str().unwrap();
                    let mid = format!(
                        "input-{}-{}",
                        params["id"].as_str().unwrap(),
                        s.messages.len()
                    );
                    let timestamp = &s.info["lastActivity"];
                    s.messages
                        .push(json!({"id":mid,"role":"user","text":text,"timestamp":timestamp}));
                    s.messages
                        .push(json!({"id":format!("assistant-{mid}"),"role":"assistant",
                        "text":format!("Fixture reply to {text}"),"timestamp":timestamp}));
                    json!({"ok":true,"admitted":true,"inputId":options["inputId"],
                        "nativeInputMessageId":mid,"sessionId":s.info["id"],"harness":"chatgpt"})
                }
                _ => panic!("unexpected fixture method: {method}"),
            }
        }
    }
}

fn timings(log: &str, windows: &[(String, u64, u64)]) -> Vec<(String, u64)> {
    let mut starts = HashMap::new();
    let mut result = vec![];
    for data in log
        .lines()
        .filter_map(|line| line.strip_prefix("herder_owner_admission "))
    {
        let event: Value = serde_json::from_str(data).unwrap();
        let key = &event["request"];
        if event["event"] == "start" {
            starts.insert(key.clone(), event["started_at_ms"].as_u64().unwrap());
        } else if event["event"] == "end"
            && let Some(start) = starts.remove(key)
        {
            for (label, lo, hi) in windows {
                if *lo <= start && start <= *hi {
                    result.push((label.clone(), event["elapsed_ms"].as_u64().unwrap()));
                }
            }
        }
    }
    result
}

fn check_browser(observed: &Value) {
    check_terminal_page(&observed["second"]);
    assert_eq!(observed["foreign"], 0, "mixed browser history");
    assert_eq!(observed["older"], "Fixture reply to older");
}

fn check_http(observed: &Value) {
    assert!(!observed["currentRef"].is_null() && !observed["olderRef"].is_null());
    assert_ne!(observed["currentRef"], observed["olderRef"]);
    let texts = |key: &str| {
        observed[key]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["text"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    let older = texts("older");
    assert!(!older.contains(&"first"), "foreign session history");
    assert_eq!(older, ["older", "Fixture reply to older"]);
    assert_eq!(texts("current"), ["first", "Fixture reply to first"]);
    assert_eq!(observed["native"]["sessions"].as_array().unwrap().len(), 2);
    for key in ["recent", "first"] {
        assert_eq!(observed[key]["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(observed[key]["sessions"][0]["id"], "http-session");
    }
    assert_eq!(observed["recent"].get("nextCursor"), Some(&Value::Null));
    assert!(!observed["first"]["nextCursor"].as_str().unwrap().is_empty());
    check_terminal_page(&observed["second"]);
    assert_eq!(observed["rows"]["total"], 2);
    let mut ids = observed["rows"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["http-session", "http-session-2"]);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    match env::args().nth(1).as_deref() {
        Some("--profile-ahap") => return profile_ahap::serve(),
        Some("--exercise-http") => {
            let base = env::args().nth(2).unwrap();
            let current = serde_json::from_reader(io::stdin())?;
            let windows = observations::exercise(&base, current)?;
            fs::write(
                env::current_exe()?.with_file_name("windows.json"),
                serde_json::to_vec(&windows)?,
            )?;
            return Ok(());
        }
        Some("--check-browser") => {
            check_browser(&serde_json::from_reader(io::stdin())?);
            println!("Chrome: terminal cursor page and isolated older history passed");
            return Ok(());
        }
        Some("--check-http") => {
            check_http(&serde_json::from_reader(io::stdin())?);
            return Ok(());
        }
        _ => {}
    }
    if env::args().nth(1).as_deref() == Some("--timings") {
        let windows: Vec<(String, u64, u64)> = serde_json::from_slice(&fs::read(
            env::current_exe()?.with_file_name("windows.json"),
        )?)?;
        let log = io::read_to_string(io::stdin())?;
        println!("BACKEND_OWNER_WAIT_MS {:?}", timings(&log, &windows));
        return Ok(());
    }
    let journal = PathBuf::from(env::var_os("HOME").unwrap()).join("messages.json");
    let cwd = env::current_dir()?;
    let mut sessions = if journal.try_exists()? {
        serde_json::from_slice(&fs::read(&journal)?)?
    } else {
        vec![]
    };
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line?)?;
        let result = answer(&mut sessions, &request, SystemTime::now().into(), &cwd);
        if matches!(
            request["method"].as_str(),
            Some("createSession" | "sendMessage")
        ) {
            fs::write(&journal, serde_json::to_vec(&sessions)?)?;
        }
        println!(
            "{}",
            json!({"jsonrpc":"2.0","id":request["id"],"result":result})
        );
        io::stdout().flush()?;
    }
    Ok(())
}

fn check_terminal_page(page: &Value) {
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(page["sessions"][0]["id"], "http-session-2");
    assert_eq!(page.get("nextCursor"), Some(&Value::Null));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_contracts_reject_mixed_histories_and_wrong_pages() {
        let current = json!({"id":"http-session"});
        let older = json!({"id":"http-session-2"});
        let second = json!({"sessions":[older],"nextCursor":null});
        let browser = json!({"second":second,"foreign":0,"older":"Fixture reply to older"});
        let http = json!({
            "currentRef":"a","olderRef":"b",
            "current":{"messages":[{"text":"first"},{"text":"Fixture reply to first"}]},
            "older":{"messages":[{"text":"older"},{"text":"Fixture reply to older"}]},
            "native":{"sessions":[current,older]},"rows":{"total":2,"sessions":[older,current]},
            "recent":{"sessions":[current],"nextCursor":null},
            "first":{"sessions":[current],"nextCursor":"1"},"second":second
        });
        check_browser(&browser);
        check_http(&http);
        for (check, valid, field, invalid) in [
            (check_browser as fn(&Value), &browser, "/foreign", json!(1)),
            (check_browser, &browser, "/second/nextCursor", json!("2")),
            (check_http, &http, "/older/messages/0/text", json!("first")),
            (
                check_http,
                &http,
                "/current/messages/1/text",
                json!("Fixture reply to older"),
            ),
            (
                check_http,
                &http,
                "/second/sessions/0/id",
                json!("http-session"),
            ),
            (check_http, &http, "/currentRef", Value::Null),
        ] {
            let mut observed = valid.clone();
            *observed.pointer_mut(field).unwrap() = invalid;
            assert!(
                std::panic::catch_unwind(|| check(&observed)).is_err(),
                "accepted invalid {field}"
            );
        }
    }

    #[test]
    fn histories_follow_the_requested_session() {
        let mut sessions = vec![];
        let mut call = |method: &str, params: Value| {
            answer(
                &mut sessions,
                &json!({"method":method,"params":params}),
                DateTime::UNIX_EPOCH,
                &PathBuf::from("/fixture"),
            )
        };
        let a = call("createSession", json!({}));
        let b = call("createSession", json!({}));
        for (session, text) in [(&b, "older"), (&a, "first")] {
            call(
                "sendMessage",
                json!({"id":session["id"],"options":{"message":text,"inputId":text}}),
            );
        }
        for (session, text) in [(&a, "first"), (&b, "older")] {
            let history = call("getSessionMessages", json!({"id":session["id"]}));
            assert_eq!(history.as_array().unwrap().len(), 2);
            assert_eq!(history[0]["text"], text);
            assert_eq!(history[1]["text"], format!("Fixture reply to {text}"));
        }
    }

    #[test]
    fn interleaved_completions_use_the_matching_start_window() {
        let log = r#"herder_owner_admission {"event":"start","request":1,"started_at_ms":10}
herder_owner_admission {"event":"start","request":2,"started_at_ms":20}
herder_owner_admission {"event":"end","request":2,"elapsed_ms":3}
herder_owner_admission {"event":"end","request":1,"elapsed_ms":17}
herder_owner_admission {"event":"end","request":3,"elapsed_ms":4}"#;
        assert_eq!(
            timings(log, &[("a".into(), 5, 10), ("b".into(), 20, 25)]),
            [("b".into(), 3), ("a".into(), 17)]
        );
    }

    #[test]
    #[should_panic]
    fn absent_cursor_is_not_a_terminal_page() {
        check_terminal_page(&json!({"sessions":[{"id":"http-session-2"}]}));
    }
}
