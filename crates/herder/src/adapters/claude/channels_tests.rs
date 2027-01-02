use super::*;
use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
use std::io::{BufRead, BufReader, Write};

const PROJECT: &str = "chan_01PPPPPPPPPPPPPPPPPPPPPP";
const ROOM: &str = "chan_01RRRRRRRRRRRRRRRRRRRRRR";
const FAR: &str = "chan_01FFFFFFFFFFFFFFFFFFFFFF";
const OWN_ROOM: &str = "chan_01OOOOOOOOOOOOOOOOOOOOOO";
const THREAD_ROOM: &str = "chan_01TTTTTTTTTTTTTTTTTTTTTT";
const FOREIGN: &str = "chan_01XXXXXXXXXXXXXXXXXXXXXX";

fn note(channel: &str, name: &str) -> String {
    format!("cmsg_{}{name}", &channel[5..])
}

#[test]
fn an_address_is_a_channel_or_a_message_in_one() {
    assert_eq!(address(ROOM), Some(Address::Channel(ROOM.into())));
    let message = note(ROOM, "Note");
    assert_eq!(address(&message), Some(Address::Thread { channel: ROOM.into(), message: message.clone() }));
    for id in ["session_01A", "chan_", "chan_a/b", "chan_..", "cmsg_short", &format!("cmsg_{}", &ROOM[5..]), ""] {
        assert_eq!(address(id), None, "{id}");
    }
}

#[test]
fn a_channel_points_at_the_session_it_has_now() {
    let channel = |template: &str| json!({"id":ROOM,"name":"bezhands","template":template,
        "channel_session_id":"cse_01Now","created_at":"2026-12-22T10:00:00Z","last_activity_at":"2026-12-24T13:00:00Z"});
    let row = channel_row(&channel("aibo_room"), false).unwrap();
    assert_eq!((&row["id"], &row["title"], &row["status"]), (&json!(ROOM), &json!("bezhands"), &json!("idle")));
    assert_eq!(row["meta"], json!({"claudeWeb":true,"createdAt":"2026-12-22T10:00:00Z","kind":"duet","sessionId":"session_01Now"}));
    assert_eq!(channel_row(&channel("project"), true).unwrap()["meta"]["kind"], "project");
    assert!(channel_row(&json!({"id":"session_01A"}), false).is_none());
}

#[test]
fn a_thread_is_its_session_or_else_its_message() {
    let channel = json!({"id":PROJECT,"channel_session_id":"cse_01Now"});
    let id = note(PROJECT, "One");
    let thread = |sessions: Value, status: &str| json!({"id":id,"body":"\n Fix it \nmore","thread_status":status,
        "bound_sessions":sessions,"created_at":"a","last_reply_at":"b"});
    let bound = thread_row(&channel, &thread(json!([{"id":"cse_01Old"},{"id":"cse_01T"}]), "working")).unwrap();
    assert_eq!((&bound["id"], &bound["status"], &bound["title"]), (&json!("session_01T"), &json!("running"), &json!("Fix it")));
    assert_eq!((&bound["parentThreadId"], &bound["lastActivity"]), (&json!(PROJECT), &json!("b")));
    let bare = thread_row(&channel, &thread(json!([]), "idle")).unwrap();
    assert_eq!((&bare["id"], &bare["meta"]["sessionId"]), (&json!(id), &json!("session_01Now")));
    assert!(thread_row(&channel, &json!({"id":"odd","body":"x"})).is_none());
}

#[test]
fn messages_are_what_people_see() {
    let rows = vec![
        json!({"id":"3","created_at":"3","body":"{\"content\":\"in an envelope\"}"}),
        json!({"id":"2","created_at":"2","body":"{\"kind\":\"status\",\"text\":\"checklist\"}"}),
        json!({"id":"1","created_at":"1","body":"question","author_account_id":"user_1"}),
        json!({"id":"0","created_at":"0","body":" "}),
    ];
    let seen = |limit| -> Vec<_> {
        let rows = messages(rows.clone(), limit).into_iter();
        rows.map(|m| format!("{}:{}", m["role"].as_str().unwrap(), m["text"].as_str().unwrap())).collect()
    };
    assert_eq!(seen(10), ["user:question", "assistant:in an envelope"]);
    assert_eq!(seen(1), ["assistant:in an envelope"]);
}

#[test]
fn only_new_channels_count_as_mentioned() {
    let text = format!("{ROOM} https://claude.ai/duet/{FAR}?pane=tasks chan_01short {FAR}");
    assert_eq!(mentioned(&text, &BTreeSet::from([ROOM.into()])), BTreeSet::from([FAR.to_owned()]));
}

#[test]
fn a_long_title_is_cut_on_a_letter() {
    assert_eq!(head(&"я".repeat(300)).chars().count(), 120);
    assert_eq!(head(" \n"), "Untitled thread");
}

#[test]
fn a_catalog_is_renewed_when_it_ages_but_never_while_it_is_running() {
    let now = Instant::now();
    assert!(due(false, None, now));
    assert!(!due(false, Some(now), now + FRESH / 2));
    assert!(due(false, Some(now), now + FRESH));
    assert!(!due(true, Some(now), now + FRESH * 2));
}

#[test]
fn catalog_pagination_detects_the_end_and_repeated_cursors() {
    let mut seen = BTreeSet::new();
    for cursor in ["first", "second"] {
        assert_eq!(next_cursor(&mut seen, &json!(cursor)).unwrap().as_deref(), Some(cursor));
    }
    assert!(next_cursor(&mut seen, &json!("first")).is_err());
    for end in [Value::Null, json!("")] {
        assert_eq!(next_cursor(&mut seen, &end).unwrap(), None);
    }
}

#[test]
fn found_rooms_are_kept() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("rooms.json");
    remember(Some(&file), &BTreeSet::from([ROOM.to_owned()]));
    remember(Some(&file), &BTreeSet::from([FAR.to_owned()]));
    assert_eq!(recall(Some(&file)), BTreeSet::from([FAR.to_owned(), ROOM.to_owned()]));
    assert!(recall(None).is_empty());
}

#[test]
fn room_seeds_use_native_links_and_ignore_invalid_ids() {
    let own = [
        json!({"title":format!("Open https://claude.ai/code/project/{OWN_ROOM}")}),
        json!({"title":format!("{OWN_ROOM} and chan_short")}),
        json!({"metadata":{"channel":THREAD_ROOM}}),
    ];
    assert_eq!(session_room_seeds(&own), BTreeSet::from([OWN_ROOM.into(), THREAD_ROOM.into()]));
    assert!(session_room_seeds(&[]).is_empty());
}

#[test]
fn catalog_keeps_one_thread_with_its_channel_and_session_fields() {
    let own = [
        json!({"id":"session_01T","title":"standalone","configured_model":"sonnet","session_context":{"cwd":"/work"}}),
        json!({"id":"session_01L","title":"other"}),
    ];
    let thread = json!({"id":"session_01T","parentThreadId":ROOM,"title":"thread","cwd":"","meta":{"kind":"thread"}});
    let rows = catalog_rows(vec![thread.clone(), thread], &own, "now");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], json!({"id":"session_01T","parentThreadId":ROOM,"title":"thread",
        "cwd":"/work","model":"sonnet","lastActivity":"now","meta":{"kind":"thread"}}));
    assert_eq!(rows[1]["id"], "session_01L");
    assert!(catalog_rows(vec![], &[], "now").is_empty());
}

/// claude.ai lists only projects as joined channels. Rooms can also be found
/// in a channel timeline, a room's events, a project thread or a native chat row.
fn reply(path: &str) -> Option<Value> {
    let channel = |id: &str, template: &str, session: &str| json!({"id":id,"name":format!("name {session}"),
        "template":template,"channel_session_id":format!("cse_01{session}")});
    let rest = path.strip_prefix("/v1/code/channels").unwrap_or(path);
    let thread = |name: &str| json!({"id":note(PROJECT, name),"body":name,"thread_status":"idle",
        "bound_sessions":[{"id":format!("cse_01{name}")}]});
    let of = |id: &str, tail: &str| rest == format!("/{id}{tail}");
    Some(match () {
        _ if rest == "?scope=joined&limit=50" => {
            json!({"data":[channel(PROJECT, "project", "P")],"next_cursor":""})
        }
        _ if of(PROJECT, "") => json!({"channel":channel(PROJECT, "project", "P")}),
        _ if of(ROOM, "") => json!({"channel":channel(ROOM, "aibo_room", "R")}),
        _ if of(FAR, "") => json!({"channel":channel(FAR, "aibo_room", "F")}),
        _ if of(OWN_ROOM, "") => json!({"channel":channel(OWN_ROOM, "aibo_room", "O")}),
        _ if of(THREAD_ROOM, "") => json!({"channel":channel(THREAD_ROOM, "aibo_room", "T")}),
        _ if of(PROJECT, "/timeline?limit=100") => json!({"data":[{"id":"m","body":format!("см. {ROOM} и {FOREIGN}")}]}),
        _ if of(PROJECT, "/threads?limit=100") => json!({"sections":[
            {"status":"idle","data":[thread("A")],"next_cursor":"t.6"},{"status":"working","data":[]}]}),
        _ if of(PROJECT, "/threads?limit=100&status=idle&cursor=t.6") => {
            let mut linked = thread("B");
            linked["body"] = json!(format!("Open {THREAD_ROOM}"));
            json!({"sections":[{"status":"idle","data":[linked],"next_cursor":null}]})
        }
        _ if of(ROOM, "/timeline?limit=100") => json!({"data":[
            {"id":note(ROOM, "Two"),"created_at":"2","body":"reply","has_thread":true},
            {"id":note(ROOM, "One"),"created_at":"1","body":"ask","author_account_id":"user_1"}]}),
        _ if of(FAR, "/timeline?limit=100") => json!({"data":[
            {"id":note(FAR, "Five"),"created_at":"5","body":"newer"}],"next_cursor":"4"}),
        _ if of(FAR, "/timeline?limit=100&cursor=4") => json!({"data":[
            {"id":note(FAR, "Four"),"created_at":"4","body":"recent"}],"next_cursor":"3"}),
        _ if of(FAR, "/timeline?limit=100&cursor=3") => json!({"data":[
            {"id":note(FAR, "Three"),"created_at":"3","body":"older"}],"next_cursor":"page-4"}),
        _ if rest.starts_with(&format!("/{FAR}/timeline?limit=100&cursor=page-")) => {
            let page: usize = rest.rsplit_once("page-")?.1.parse().ok()?;
            if page < 22 {
                json!({"data":[],"next_cursor":format!("page-{}", page + 1)})
            } else {
                json!({"data":[{"id":note(FAR, "Two"),"created_at":"2","body":"far reply","has_thread":true}]})
            }
        }
        _ if of(OWN_ROOM, "/timeline?limit=100") => json!({"data":[
            {"id":note(OWN_ROOM, "One"),"created_at":"1","body":"own room reply","has_thread":true}]}),
        _ if of(THREAD_ROOM, "/timeline?limit=100") => json!({"data":[
            {"id":note(THREAD_ROOM, "One"),"created_at":"1","body":"linked room reply","has_thread":true}]}),
        _ if path == "/v1/code/sessions/cse_01R/events?limit=100&sort_order=desc" => json!({"data":[
            {"payload":{"type":"result","is_error":true,"api_error":"usage_limit_reached","api_error_status":429}},
            {"created_at":"2026-12-26T03:25:30Z","payload":{"type":"rate_limit_event","rate_limit_info":{
                "status":"rejected","rateLimitType":"five_hour","resetsAt":1798260000,
                "unifiedWindows":{"five_hour":{"resetsAt":1798260000,"status":"rejected","utilization":1}}}}},
            {"payload":{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}}}
        ],"next_cursor":"ignore"}),
        _ if path == "/v1/sessions/session_01R/events?limit=100" => json!({"data":[{"rooms":FAR}]}),
        _ if path == "/v1/sessions/session_01R" => json!({"id":"session_01R"}),
        _ if path.starts_with("/v1/sessions/session_01") => json!({"data":[]}),
        _ if path == "/v1/sessions/?limit=100" => json!({"data":[], "has_more":true, "last_id":"page-2"}),
        _ if path.starts_with("/v1/sessions/?limit=100&after_id=page-") && !path.ends_with("=page-21") => {
            let page: usize = path.rsplit_once("page-")?.1.parse().ok()?;
            json!({"data":[], "has_more":true, "last_id":format!("page-{}", page + 1)})
        }
        _ if path == "/v1/sessions/?limit=100&after_id=page-21" => json!({"data":[
            {"id":"session_01Own","title":format!("Open {OWN_ROOM}"),"created_at":"2026-12-12T07:00:00Z"},
            {"id":"session_01A","title":"also listed as a standalone chat","configured_model":"sonnet"}
        ],"has_more":false}),
        _ if path == "/v1/code/sessions/cse_01Long/events?limit=100&sort_order=desc" => json!({"next_cursor":"7","data":[
            {"sequence_num":"11","payload":{"type":"result","is_error":false}},
            {"sequence_num":"10","payload":{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"sent"}]}}},
            {"sequence_num":"9","created_at":"2026-12-13T09:00:00Z","payload":{"type":"assistant","uuid":"u9","message":{"role":"assistant","content":"last"}}},
            {"sequence_num":"8","payload":{"type":"system"}}]}),
        _ if path == "/v1/code/sessions/cse_01Long/events?limit=100&sort_order=desc&cursor=7" => json!({"next_cursor":"1","data":[
            {"sequence_num":"7","payload":{"type":"user","uuid":"u7","timestamp":"2026-12-13T08:00:00Z","message":{"role":"user","content":"ask"}}}]}),
        _ => return None,
    })
}

fn claude_ai() -> String {
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in socket.incoming() {
            let mut stream = stream.unwrap();
            let lines = BufReader::new(&stream).lines().map(Result::unwrap);
            let head = lines.take_while(|line| !line.is_empty()).next().unwrap_or_default();
            let (status, body) = match head.split(' ').nth(1).and_then(reply) {
                Some(body) => ("200 OK", body.to_string()),
                None => ("404 Not Found", String::new()),
            };
            let size = body.len();
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}");
        }
    });
    api
}

fn call(method: &'static str, params: Value) -> Call {
    let profile = Profile::new("claude", &["init", method]).unwrap();
    let input = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
    let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input.as_bytes()) else { panic!() };
    call
}

#[tokio::test]
async fn limit_follows_the_current_channel_session() {
    let web = Web::at(claude_ai());
    for id in [ROOM, "session_01R"] {
        let read = call("getSession", json!({"id":id,"options":{"includeLimit":true}}));
        let row = web.execute(&read, Path::new("/account"), "2026-12-26T03:26:00Z").await.unwrap();
        assert_eq!(row["meta"]["limit"], json!({"status":"limited","window":"five_hour",
            "resets_at_ms":1798260000000_i64,"seen_at":"2026-12-26T03:25:30Z"}));
    }
}

#[tokio::test]
async fn everything_an_account_holds_is_listed_and_read() {
    let web = Web::at(claude_ai());
    let ask = async |method, params: Value| {
        web.execute(&call(method, params), Path::new("/account"), "now").await.map_err(|fault| fault.message)
    };
    let list = ask("listSessions", json!({})).await.unwrap();
    let find = |id: &str| list.as_array().unwrap().iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("{id}: {list}"));
    let near_thread = note(ROOM, "Two");
    let far_thread = note(FAR, "Two");
    let own_thread = note(OWN_ROOM, "One");
    let linked_thread = note(THREAD_ROOM, "One");
    for (id, parent) in [
        ("session_01A", PROJECT),
        ("session_01B", PROJECT),
        (near_thread.as_str(), ROOM),
        (far_thread.as_str(), FAR),
        (own_thread.as_str(), OWN_ROOM),
        (linked_thread.as_str(), THREAD_ROOM),
    ] {
        assert_eq!(find(id)["parentThreadId"], parent);
    }
    for id in [PROJECT, ROOM, FAR, OWN_ROOM, THREAD_ROOM, "session_01Own"] {
        assert_eq!(find(id)["parentThreadId"], Value::Null);
    }
    for id in [ROOM, FAR, OWN_ROOM, THREAD_ROOM] {
        assert_eq!(find(id)["meta"]["kind"], "duet");
    }
    assert_eq!(list.as_array().unwrap().len(), 12, "{list}");
    assert_eq!(find("session_01A")["model"], "sonnet");
    assert_eq!(find("session_01Own")["meta"]["createdAt"], "2026-12-12T07:00:00Z");

    assert_eq!(ask("getSession", json!({"id":ROOM})).await.unwrap()["meta"]["sessionId"], "session_01R");
    assert!(ask("getSession", json!({"id":FOREIGN})).await.is_err());
    let texts = |rows: Value| -> Vec<String> {
        rows.as_array().unwrap().iter().map(|row| row["text"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(texts(ask("getSessionMessages", json!({"id":ROOM,"limit":10})).await.unwrap()), ["ask", "reply"]);
    // The catalog found the thread on page 22; the ordinary transcript keeps its shorter page budget.
    assert_eq!(texts(ask("getSessionMessages", json!({"id":FAR,"limit":10})).await.unwrap()), ["older", "recent", "newer"]);
    // The tail of a session is read without walking through all of it.
    let tail = ask("getSessionMessages", json!({"id":"session_01Long","limit":2})).await.unwrap();
    let times: Vec<_> = tail.as_array().unwrap().iter().map(|row| row["timestamp"].clone()).collect();
    assert_eq!(times, ["2026-12-13T08:00:00Z", "2026-12-13T09:00:00Z"], "a search by day needs the time of a message");
    let ends: Vec<_> = tail.as_array().unwrap().iter().map(|row| [&row["endTurn"], &row["completionStatus"]]).collect();
    assert_eq!(json!(ends), json!([[null, null], [true, "finished_successfully"]]), "a tool result after the last words does not hide the end");
    assert_eq!(texts(tail), ["ask", "last"]);
}
