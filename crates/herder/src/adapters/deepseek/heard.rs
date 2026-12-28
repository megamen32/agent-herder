//! What the page of a chat loaded, as messages. Pure: `assets/deepseek-page.js` only collects.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Message, Role};

/// How long an answer that is not finished counts as running when no stream of it is open (the page takes a cut stream
/// up again).
const CUT_MS: u64 = 60_000;

/// The open chat as the page script tells it.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct Heard {
    pub origin: String,
    pub path: String,
    #[serde(default)]
    pub now: u64,
    #[serde(default)]
    known: Option<Chat>,
    #[serde(default)]
    history: Option<History>,
    #[serde(default)]
    turns: Vec<Turn>,
    /// The model works with tools: another answer follows this one.
    #[serde(default)]
    pub(super) tools: bool,
    /// Read off the screen, when neither the page's requests nor its cache tell the chat.
    #[serde(default)]
    drawn: Option<Vec<Message>>,
}

#[derive(Debug, Clone, Deserialize)]
struct History {
    at: u64,
    live: bool,
    current: Option<u64>,
    messages: Vec<Row>,
}

/// One request of the page that is answered with the stream of a message.
#[derive(Debug, Clone, Deserialize)]
struct Turn {
    n: u64,
    #[serde(default)]
    sent_at: u64,
    prompt: Option<String>,
    parent: Option<u64>,
    text: String,
    status: u16,
    open: bool,
    stopped: bool,
    at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Row {
    message_id: u64,
    #[serde(default)]
    parent_id: Option<u64>,
    role: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    fragments: Vec<Fragment>,
    #[serde(default)]
    content: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Fragment {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    content: Value,
}

/// The messages of a chat and how its last turn stands.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Chat {
    messages: BTreeMap<u64, Row>,
    current: Option<u64>,
    /// When the page last heard of the chat.
    at: u64,
    pub live: bool,
    stopped: bool,
    /// The last turn that is taken into this.
    pub turn: u64,
    pub error: Option<String>,
    /// The site itself said no to the last message, so it took nothing.
    pub refused: bool,
}

impl Row {
    fn text(&self) -> String {
        let parts: String = self.fragments.iter().filter(|part| matches!(part.kind.as_str(), "REQUEST" | "RESPONSE")).filter_map(|part| part.content.as_str()).collect();
        let text = if parts.is_empty() { self.content.as_str().unwrap_or_default() } else { &parts };
        text.trim().to_owned()
    }
    fn user(&self) -> bool {
        self.role == "USER"
    }
}

impl Chat {
    /// The branch that is shown: from the current message up to the first.
    fn branch(&self) -> Vec<&Row> {
        let mut rows: Vec<&Row> = Vec::new();
        let mut next = self.current;
        while let Some(row) = next.and_then(|id| self.messages.get(&id)).filter(|_| rows.len() <= self.messages.len()) {
            rows.push(row);
            next = row.parent_id;
        }
        rows.reverse();
        rows
    }
    fn unfinished(&self) -> bool {
        self.branch().last().is_some_and(|last| if last.user() { self.error.is_none() } else { last.status.as_deref() == Some("WIP") })
    }
    pub fn messages(&self) -> Vec<Message> {
        let message = |row: &Row| Message {
            id: format!("{}-{}", row.role.to_lowercase(), row.message_id),
            role: if row.user() { Role::User } else { Role::Assistant },
            text: row.text(),
        };
        self.branch().into_iter().map(message).filter(|message| !message.text.is_empty()).collect()
    }
    fn with_history(mut self, history: &History) -> Self {
        self.messages.extend(history.messages.iter().map(|row| (row.message_id, row.clone())));
        self.current = self.current.max(history.current);
        Self { at: history.at, live: history.live, ..self }
    }
    fn with_turn(mut self, turn: &Turn) -> Self {
        let stream = Stream::of(&turn.text);
        let (question, answer) = (stream.id("request_message_id"), stream.answer());
        if let (Some(id), Some(prompt)) = (question, &turn.prompt) {
            let fragments = vec![Fragment { kind: "REQUEST".into(), content: json!(prompt) }];
            self.messages.insert(id, Row { message_id: id, parent_id: turn.parent, role: "USER".into(), status: None, fragments, content: Value::Null });
        }
        self.current = answer.as_ref().map(|row| row.message_id).or(question).or(self.current);
        self.messages.extend(answer.map(|row| (row.message_id, row)));
        let (error, refused) = if turn.open || stream.ready.is_object() { (stream.error, false) } else { outcome(&turn.text, turn.status) };
        Self { at: turn.at, live: self.live || stream.ready.is_object(), stopped: turn.stopped, turn: turn.n, error, refused, ..self }
    }
}

impl Heard {
    pub fn sends(&self) -> Vec<(u64, u64)> {
        self.turns.iter().filter(|turn| turn.sent_at > 0).map(|turn| (turn.n, turn.sent_at)).collect()
    }
    pub fn chat(&self) -> Chat {
        let known = self.known.clone().unwrap_or_default();
        let read = self.history.iter().fold(known, Chat::with_history);
        self.turns.iter().fold(read, Chat::with_turn)
    }
    pub fn drawn(&self) -> &[Message] {
        self.drawn.as_deref().unwrap_or_default()
    }
    /// Does an answer run? `None`: nothing was heard of the chat, and what is drawn does not tell.
    pub fn busy(&self, chat: &Chat) -> Option<bool> {
        if self.tools || self.turns.iter().any(|turn| turn.open) {
            return Some(true);
        }
        let waits = !chat.stopped && self.now.saturating_sub(chat.at) < CUT_MS;
        chat.current.map(|_| chat.unfinished() && waits).or((!self.path.starts_with("/a/chat/")).then_some(false))
    }
    /// The turn up to which the page may forget the raw streams: there is one, and none of them still runs.
    pub fn settled(&self) -> Option<u64> {
        self.turns.last().filter(|_| self.turns.iter().all(|turn| !turn.open)).map(|turn| turn.n)
    }
}

/// How a request that got no stream ended, and whether the site itself said no: `{code, msg, data: {biz_code, biz_msg}}`.
/// When it did not, nobody knows whether the message was taken.
fn outcome(text: &str, status: u16) -> (Option<String>, bool) {
    let body: Value = serde_json::from_str(text).unwrap_or_default();
    let set = |value: &Value| value.as_i64().is_some_and(|code| code != 0);
    let said = [&body["data"]["biz_msg"], &body["msg"]].into_iter().filter_map(Value::as_str).find(|text| !text.is_empty());
    if set(&body["code"]) || set(&body["data"]["biz_code"]) {
        return (Some(said.unwrap_or("refused").to_owned()), true);
    }
    (Some(format!("http {status}")), (400..500).contains(&status))
}

/// The answer's stream: server-sent events with deltas of one document.
#[derive(Default)]
struct Stream {
    data: Value,
    ready: Value,
    error: Option<String>,
    path: String,
    op: String,
}

impl Stream {
    /// Folds the events that are whole; the last one may still be coming.
    fn of(text: &str) -> Self {
        let text = text.replace("\r\n", "\n");
        let whole = text.rfind("\n\n").map_or("", |end| &text[..end]);
        whole.split("\n\n").fold(Self { data: json!({}), ..Self::default() }, Self::event)
    }
    fn event(mut self, block: &str) -> Self {
        let field = |name: &str| block.lines().find_map(|line| line.strip_prefix(name)).map(str::trim);
        let Some(data) = field("data:").and_then(|raw| serde_json::from_str::<Value>(raw).ok()) else { return self };
        match field("event:").unwrap_or("message") {
            "ready" => self.ready = data,
            "hint" | "toast" if data["type"] == "error" || data["finish_reason"].is_string() => {
                self.error = data["content"].as_str().or(data["finish_reason"].as_str()).or(Some("error")).map(str::to_owned);
            }
            "message" if data.get("v").is_some() => {
                let op = data["o"].as_str().map(str::to_owned);
                if let Some(path) = data["p"].as_str() {
                    let text = data["v"].is_string() && path.ends_with("content");
                    (self.path, self.op) = (path.into(), op.unwrap_or_else(|| if text { "APPEND" } else { "SET" }.into()));
                } else if let Some(op) = op {
                    self.op = op;
                }
                patch(&mut self.data, &self.path, &self.op, &data["v"]);
            }
            _ => {}
        }
        self
    }
    fn id(&self, name: &str) -> Option<u64> {
        self.ready[name].as_u64()
    }
    fn answer(&self) -> Option<Row> {
        serde_json::from_value(self.data["response"].clone()).ok()
    }
}

/// One delta: `op` at `path` (slash separated, a negative number counts from the end) of `root`.
fn patch(root: &mut Value, path: &str, op: &str, value: &Value) {
    if op == "BATCH" {
        for item in value.as_array().into_iter().flatten() {
            let path = format!("{path}/{}", item["p"].as_str().unwrap_or_default());
            patch(root, &path, item["o"].as_str().unwrap_or("SET"), &item["v"]);
        }
        return;
    }
    let mut keys: Vec<&str> = path.split('/').filter(|key| !key.is_empty()).collect();
    let Some(last) = keys.pop() else {
        if let (Some(root), Some(value)) = (root.as_object_mut(), value.as_object()) {
            root.extend(value.clone());
        }
        return;
    };
    let Some(parent) = keys.into_iter().try_fold(root, |node, key| child(node, key)) else { return };
    match (child(parent, last), op) {
        (Some(Value::String(old)), "APPEND") => old.push_str(value.as_str().unwrap_or_default()),
        (Some(Value::Array(old)), "APPEND") => match value {
            Value::Array(items) => old.extend(items.iter().cloned()),
            item => old.push(item.clone()),
        },
        (Some(old), _) => *old = value.clone(),
        (None, _) => {
            if let Some(parent) = parent.as_object_mut() {
                parent.insert(last.to_owned(), value.clone());
            }
        }
    }
}

fn child<'a>(node: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    match node {
        Value::Array(items) => {
            let index: i64 = key.parse().ok()?;
            let index = if index < 0 { items.len().checked_add_signed(index as isize)? } else { index as usize };
            items.get_mut(index)
        }
        node => node.get_mut(key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shapes chat.deepseek.com sent on 25.12.
    const STREAM: &[&str] = &[
        "event: ready\ndata: {\"request_message_id\":1,\"response_message_id\":2,\"model_type\":\"default\"}",
        r#"data: {"v":{"response":{"message_id":2,"parent_id":1,"role":"ASSISTANT","status":"WIP","fragments":[{"id":2,"type":"THINK","content":"Ду"}]}}}"#,
        r#"data: {"p":"response/fragments/-1/content","o":"APPEND","v":"маю"}"#,
        r#"data: {"v":"."}"#,
        r#"data: {"p":"response/fragments","o":"APPEND","v":[{"id":3,"type":"RESPONSE","content":"Пр"}]}"#,
        r#"data: {"p":"response/fragments/-1/content","v":"ив"}"#,
        r#"data: {"v":"ет"}"#,
        r#"data: {"p":"response","o":"BATCH","v":[{"p":"accumulated_token_usage","v":148},{"p":"quasi_status","v":"FINISHED"}]}"#,
        "event: update_chat_status\ndata: {\"mute\":null,\"quotas\":[]}",
        r#"data: {"p":"response/status","o":"SET","v":"FINISHED"}"#,
        "event: close\ndata: {\"click_behavior\":\"none\",\"auto_resume\":false}",
    ];

    fn stream(events: usize) -> String {
        STREAM[..events].iter().map(|event| format!("{event}\n\n")).collect()
    }
    fn heard(now: u64, turns: Value) -> Heard {
        serde_json::from_value(json!({"origin":"o","path":"/a/chat/s/x","now":now,"turns":turns})).unwrap()
    }
    fn turn(text: &str, open: bool, status: u16) -> Value {
        json!({"n":1,"prompt":"Привет?","parent":null,"text":text,"status":status,"open":open,"stopped":false,"at":1_000})
    }
    fn texts(heard: &Heard) -> Vec<String> {
        heard.chat().messages().into_iter().map(|m| format!("{} {}", m.id, m.text)).collect()
    }

    #[test]
    fn table_an_answer_is_read_as_far_as_it_came() {
        for (text, expected) in [
            (stream(STREAM.len()), "assistant-2 Привет"),
            (stream(STREAM.len()).replace('\n', "\r\n"), "assistant-2 Привет"),
            (stream(6), "assistant-2 Прив"),
            (format!("{}data: {{\"v\":\"е", stream(6)), "assistant-2 Прив"),
        ] {
            assert_eq!(texts(&heard(1_000, json!([turn(&text, false, 200)]))), ["user-1 Привет?", expected]);
        }
    }

    #[test]
    fn table_an_unfinished_answer_runs_but_not_for_ever() {
        let stopped = |mut turn: Value| { turn["stopped"] = json!(true); turn };
        for (now, turn, expected) in [
            (2_000, turn(&stream(6), true, 0), Some(true)),
            (200_000, turn(&stream(6), true, 0), Some(true)),
            (2_000, turn(&stream(6), false, 0), Some(true)),
            (200_000, turn(&stream(6), false, 0), Some(false)),
            (2_000, stopped(turn(&stream(6), false, 0)), Some(false)),
            (2_000, turn(&stream(STREAM.len()), false, 200), Some(false)),
            (2_000, turn("", false, 502), None),
        ] {
            let heard = heard(now, json!([turn]));
            assert_eq!(heard.busy(&heard.chat()), expected, "{now} {turn}");
            assert_eq!(Heard { tools: true, ..heard.clone() }.busy(&heard.chat()), Some(true));
        }
    }

    #[test]
    fn what_was_read_takes_the_place_of_the_streams() {
        let first = heard(1_000, json!([turn(&stream(STREAM.len()), false, 200)]));
        assert_eq!(first.settled(), Some(1));
        assert_eq!(heard(1_000, json!([turn("", true, 0)])).settled(), None);
        let known: Heard = serde_json::from_value(json!({"origin":"o","path":"/a/chat/s/x","known":serde_json::to_value(first.chat()).unwrap()})).unwrap();
        assert_eq!(known.chat(), first.chat());
        assert_eq!(known.settled(), None);
    }

    #[test]
    fn a_chat_shows_the_branch_of_its_current_message() {
        let row = |id: u64, parent: Option<u64>, role: &str, text: &str| json!({"message_id":id,"parent_id":parent,"role":role,"status":"FINISHED","fragments":[{"type":if role == "USER" {"REQUEST"} else {"RESPONSE"},"content":text}]});
        let messages = [row(1, None, "USER", "а"), row(2, Some(1), "ASSISTANT", "старый"), row(3, Some(1), "ASSISTANT", "б"), row(4, Some(3), "USER", "в")];
        let heard: Heard = serde_json::from_value(json!({"origin":"o","path":"/a/chat/s/x","history":{"at":0,"live":true,"current":4,"messages":messages}})).unwrap();
        assert_eq!(texts(&heard), ["user-1 а", "assistant-3 б", "user-4 в"]);
    }

    #[test]
    fn table_only_the_sites_own_no_is_a_refusal() {
        for (text, status, error, refused) in [
            (r#"{"code":0,"msg":"","data":{"biz_code":5,"biz_msg":"Лимит"}}"#, 200, "Лимит", true),
            (r#"{"code":40003,"msg":"INVALID_TOKEN","data":null}"#, 200, "INVALID_TOKEN", true),
            ("", 429, "http 429", true),
            ("<html>", 502, "http 502", false),
            ("", 0, "http 0", false),
        ] {
            assert_eq!(outcome(text, status), (Some(error.to_owned()), refused), "{text}");
            let chat = heard(0, json!([turn(text, false, status)])).chat();
            assert_eq!((chat.error.as_deref(), chat.refused), (Some(error), refused));
        }
    }

    #[test]
    fn table_a_patch_reaches_the_last_item_and_a_path_to_nowhere_changes_nothing() {
        for (mut root, path, op, value, expected) in [
            (json!({"a":[{"t":"x"},{"t":"y"}]}), "a/-1/t", "APPEND", json!("z"), json!({"a":[{"t":"x"},{"t":"yz"}]})),
            (json!({"a":{}}), "a", "BATCH", json!([{"p":"b","v":1},{"p":"c","v":2}]), json!({"a":{"b":1,"c":2}})),
            (json!({"a":1}), "b/c", "SET", json!(2), json!({"a":1})),
            (json!({"a":[]}), "a/-1/t", "SET", json!(2), json!({"a":[]})),
            (json!({}), "", "SET", json!({"b":1}), json!({"b":1})),
        ] {
            patch(&mut root, path, op, &value);
            assert_eq!(root, expected);
        }
    }
}
