//! Loopback launcher's synthetic AHAP peer. Each session owns its journal.
use chrono::{DateTime, TimeDelta, Utc};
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::args().nth(1).as_deref() == Some("--timings") {
        let windows: Vec<(String, u64, u64)> = serde_json::from_str(&env::args().nth(2).unwrap())?;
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
