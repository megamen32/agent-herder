use super::activity::failed;
use axum::{Json, extract::Query, http::StatusCode};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Read,
    process::{Command, Stdio},
    sync::LazyLock,
    time::SystemTime,
};

const UNIT: &str = "agent-herder.service";

fn redact(message: &str) -> String {
    static ANSI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
        r"((?://|\b))[^/\s?#@:]+:[^/\s?#]*@",
        // Header values can contain arbitrary schemes, spaces and multiple cookies.
        r#"(?is)(\b(?:authorization|(?:set-)?cookie)\\?["']?\s*[:=]\s*).+"#,
        r#"(?i)(\bbearer\s+)[^\s,;]+"#,
        // Escaped JSON inside formatted log records has ambiguous quote boundaries.
        r#"(?is)((?:token|api[_-]?key|password|secret)\\["']\s*[:=]).+"#,
        r#"(?is)((?:\b(?:[\w-]*[_-])?(?:token|api[_-]?key|password|secret)|[?&](?:code|state))["']?\s*[:=]\s*)(?:"(?:\\.|[^"\\])*(?:"|$)|'(?:\\.|[^'\\])*(?:'|$)|[^\s&]+)"#,
        r"(?i)()(?:\bsk-|ghp_|github_pat_|xox[a-z]*-)[a-z0-9_./+=-]+",
        r"()eyJ[\w-]*\.[\w-]+\.[\w-]*",
    ].into_iter().map(|pattern| Regex::new(pattern).unwrap()).collect()
    });
    let mut text = ANSI.replace_all(message, "").into_owned();
    text.retain(|c| !c.is_control() || c.is_whitespace());
    for rule in RULES.iter() {
        if let std::borrow::Cow::Owned(masked) = rule.replace_all(&text, "${1}[REDACTED]") {
            text = masked;
        }
    }
    text = redact_long_values(&text);
    text.replace("\r\n", "\n")
        .chars()
        .take(2000)
        .map(|c| match c {
            '\n' | '\t' => c,
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

/// Masks long opaque values after `=`/`:`, except lowercase hex identifiers
/// under identifier-like keys (session:…, rule_ref=…, "request_id":"…"),
/// which the logs console needs for filtering by session.
fn redact_long_values(text: &str) -> String {
    static LONG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"([\w-]*)(["']?[=:]\s*["']?)([a-zA-Z0-9_+/-]{32,}=*)"#).unwrap()
    });
    static ID_KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:(?:^|[_-])(?:session|rule|ref|thread|turn|execution)|(?:^|_)(?:request|session|thread|turn|run|job|execution)_id)$").unwrap()
    });
    static HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{32,64}$").unwrap());
    LONG.replace_all(text, |c: &regex::Captures| {
        if ID_KEY.is_match(&c[1]) && HEX.is_match(&c[3]) {
            c[0].to_string()
        } else {
            format!("{}{}[REDACTED]", &c[1], &c[2])
        }
    })
    .into_owned()
}

fn single_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[derive(Serialize)]
struct LogEntry {
    time: String,
    priority: u8,
    level: &'static str,
    pid: Option<u32>,
    unit: &'static str,
    target: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

fn journal_cursor(e: &Value) -> Option<String> {
    e["__CURSOR"]
        .as_str()
        .filter(|c| valid_cursor(c))
        .map(str::to_owned)
}

fn valid_cursor(cursor: &str) -> bool {
    !cursor.is_empty()
        && cursor.len() <= 256
        && cursor
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b";=".contains(&c))
}

fn parse_journal_line(line: &[u8]) -> Option<LogEntry> {
    let e: Value = serde_json::from_slice(line).ok()?;
    let ts = e["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
    let time = chrono::DateTime::from_timestamp_micros(ts)?.to_rfc3339();
    let priority = e["PRIORITY"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|p| *p <= 7)
        .unwrap_or(6);
    let level = match priority {
        0..=3 => "error",
        4 => "warn",
        7 => "debug",
        _ => "info",
    };
    let pid = e["_PID"].as_str().and_then(|s| s.parse().ok());
    let target = ["TARGET", "CODE_FILE", "SYSLOG_IDENTIFIER", "_COMM"]
        .iter()
        .filter_map(|key| e[*key].as_str())
        .find(|s| !s.is_empty())
        .unwrap_or(UNIT);
    let message = match &e["MESSAGE"] {
        Value::String(s) => redact(s),
        Value::Array(values) => {
            let bytes = values
                .iter()
                .map(|v| u8::try_from(v.as_u64()?).ok())
                .collect::<Option<Vec<_>>>()?;
            redact(&String::from_utf8_lossy(&bytes))
        }
        _ => return None,
    };
    Some(LogEntry {
        time,
        priority,
        level,
        pid,
        unit: UNIT,
        target: single_line(&redact(target)),
        message,
        cursor: journal_cursor(&e),
    })
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    first: LogEntry,
    last_time: String,
    count: usize,
}

fn collapse(entries: impl Iterator<Item = LogEntry>) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for entry in entries {
        if let Some(row) = rows.last_mut()
            && row.first.level == entry.level
            && row.first.target == entry.target
            && row.first.message == entry.message
        {
            row.count += 1;
            row.last_time = entry.time;
            row.first.cursor = entry.cursor.or(row.first.cursor.take());
        } else {
            rows.push(Row {
                last_time: entry.time.clone(),
                first: entry,
                count: 1,
            });
        }
    }
    rows
}

#[derive(Deserialize)]
pub(super) struct LogQuery {
    lines: Option<String>,
    since: Option<String>,
    level: Option<String>,
    after: Option<String>,
}

impl LogQuery {
    fn limit(&self) -> usize {
        self.lines
            .as_deref()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(400)
            .min(2000)
    }
    /// Journal cursor of the last row the client already has: only newer
    /// records are read, so live polling stays cheap on large journals.
    fn after(&self) -> Option<&str> {
        self.after.as_deref().filter(|c| valid_cursor(c))
    }
    fn since(&self) -> Option<&str> {
        self.since.as_deref().filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b" :.-".contains(&c))
        })
    }
}

fn response(input: &[u8], q: &LogQuery, at: &str) -> Value {
    let max_priority = match q.level.as_deref() {
        Some("error") => 3,
        Some("warn") => 4,
        Some("info") => 6,
        _ => 7,
    };
    let records = input.split(|c| *c == b'\n').filter(|s| !s.is_empty());
    let truncated = records.clone().count() >= q.limit();
    let entries: Vec<_> = records.filter_map(parse_journal_line).collect();
    let cursor = entries
        .iter()
        .rev()
        .find_map(|e| e.cursor.clone())
        .or_else(|| q.after().map(str::to_owned));
    let rows = collapse(entries.into_iter().filter(|e| e.priority <= max_priority));
    let lines: Vec<_> = rows
        .iter()
        .map(|row| {
            let e = &row.first;
            let mut line = format!("{} {} {}", e.time, e.level.to_ascii_uppercase(), e.unit,);
            if e.target != e.unit {
                line.push(' ');
                line.push_str(&e.target);
            }
            line.push(' ');
            line.push_str(&single_line(&e.message));
            if row.count > 1 {
                line.push_str(&format!(" ×{}", row.count));
            }
            line
        })
        .collect();
    json!({"at":at,"unit":UNIT,"truncated":truncated,"since":q.since(),"cursor":cursor,"lines":lines,"rows":rows})
}

fn journal(q: &LogQuery) -> Option<Vec<u8>> {
    const MAX: u64 = 4_194_304;
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.args([
        "-k",
        "1",
        // A cold page cache makes the first read of a large journal take
        // 10-20 s; 8 s turned every first visit into journal_unavailable.
        "25",
        "/usr/bin/journalctl",
        // --user limits the scan to the user journal files instead of
        // every system journal on the host.
        "--user",
        "--user-unit=agent-herder.service",
        "--no-pager",
        "--quiet",
        "--output=json",
        "--output-fields=MESSAGE,PRIORITY,_PID,SYSLOG_IDENTIFIER,_COMM,CODE_FILE,TARGET",
        "-n",
        &q.limit().to_string(),
    ]);
    if let Some(cursor) = q.after() {
        cmd.arg(format!("--after-cursor={cursor}"));
    } else if let Some(date) = q.since() {
        cmd.arg("--since").arg(date);
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = child.stdout.take()?.take(MAX + 1).read_to_end(&mut bytes);
    (child.wait().ok()?.success() && read.is_ok() && bytes.len() <= MAX as usize).then_some(bytes)
}

pub(super) async fn logs(
    Query(q): Query<LogQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    tokio::task::spawn_blocking(move || {
        let bytes = journal(&q)?;
        let now: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
        Some(Json(response(&bytes, &q, &now.to_rfc3339())))
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| failed("journal_unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_credentials_before_truncation() {
        for secret in [
            "Authorization: Basic hidden==",
            "bEaReR hidden",
            "token=hidden",
            "api_key: hidden",
            "password='two hidden words'",
            "client_secret=hidden",
            r#"{"secret":"escaped \" hidden"}"#,
            "Cookie: sid=123; csrf=hidden",
            "set-cookie=session=hidden; Path=/",
            "sk-proj-hidden",
            "ghp_hidden",
            "github_pat_hidden",
            "xoxb-hidden",
            "eyJabc.hidden.signature",
            "key: hidden01234567890123456789012345",
            "https://user:hidden@example.org/",
            "?access_token=hidden&code=hidden&state=hidden",
            "token=\"hidden",
            "\x1b[31mBearer\x1b[0m hidden",
            "api-key=hidden",
            "refresh_token=hidden",
            "token=Bearer hidden",
            "user:hidden@host",
            r#"{\"password\":\"two hidden words\"}"#,
            "password=abc;hidden",
            "Authorization: Bearer hidden",
            "key=0123456789abcdef0123456789abcdef",
        ] {
            let output = redact(secret);
            assert!(!output.contains("hidden"), "{secret} -> {output}");
            assert!(output.contains("[REDACTED]"));
        }
        for text in [
            "worker started",
            "код ответа code=200 state=ready",
            "token count: 40",
            "task-id=42",
            "https://host/path?a=b",
            "eyJoke",
            "mask-worker",
        ] {
            assert_eq!(redact(text), text);
        }
        assert_eq!(redact(&"я".repeat(2100)).chars().count(), 2000);
        assert!(!redact(&format!("{} key={}", "a".repeat(1980), "b".repeat(32))).contains('b'));
    }

    #[test]
    fn journal_fields_and_levels() {
        for (priority, level) in [
            "error", "error", "error", "error", "warn", "info", "info", "debug",
        ]
        .iter()
        .enumerate()
        {
            let data = json!({"PRIORITY":priority.to_string(),"_PID":"12","__REALTIME_TIMESTAMP":"0","TARGET":"core","_COMM":"fallback","MESSAGE":[104,105]});
            let entry = parse_journal_line(data.to_string().as_bytes()).unwrap();
            assert_eq!(entry.level, *level);
            assert_eq!(entry.pid, Some(12));
            assert_eq!(entry.target, "core");
            assert_eq!(entry.message, "hi");
        }
        for bad in [
            "invalid",
            "{}",
            r#"{"__REALTIME_TIMESTAMP":"1","MESSAGE":[256]}"#,
        ] {
            assert!(parse_journal_line(bad.as_bytes()).is_none());
        }
    }

    #[test]
    fn journal_response_preserves_text_unit_and_multiline_rows() {
        let input = [
            json!({
                "__REALTIME_TIMESTAMP": "0",
                "PRIORITY": "6",
                "_PID": "42",
                "SYSLOG_IDENTIFIER": "herder-http",
                "MESSAGE": "worker started\r\nnext step\tready",
            }),
            json!({
                "__REALTIME_TIMESTAMP": "1000000",
                "PRIORITY": "3",
                "_PID": "43",
                "MESSAGE": [111, 111, 112, 115, 10, 255],
            }),
            json!({
                "__REALTIME_TIMESTAMP": "2000000",
                "PRIORITY": "4",
                "SYSLOG_IDENTIFIER": "herder-http",
                "MESSAGE": "password=synthetic-value\nworker stopped",
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let q = LogQuery {
            lines: None,
            since: None,
            level: None,
            after: None,
        };
        let data = response(input.as_bytes(), &q, "now");
        assert_eq!(data["rows"][0]["unit"], UNIT);
        assert_eq!(data["rows"][0]["level"], "info");
        assert_eq!(data["rows"][0]["time"], "1970-01-01T00:00:00+00:00");
        assert_eq!(
            data["rows"][0]["message"],
            "worker started\nnext step\tready"
        );
        assert_eq!(
            data["lines"][0],
            "1970-01-01T00:00:00+00:00 INFO agent-herder.service herder-http worker started next step ready"
        );
        assert_eq!(data["rows"][1]["message"], "oops\n�");
        assert_eq!(
            data["lines"][1],
            "1970-01-01T00:00:01+00:00 ERROR agent-herder.service oops �"
        );
        assert_eq!(
            data["rows"][2]["message"],
            "password=[REDACTED]\nworker stopped"
        );
        assert!(!data.to_string().contains("synthetic-value"));
    }

    #[test]
    fn flattened_lines_keep_legacy_records_on_one_line() {
        for (input, expected) in [("plain", "plain"), ("a\nb\tc", "a b c"), ("a\r\nb", "a  b")] {
            assert_eq!(single_line(input), expected);
        }
    }

    #[test]
    fn response_groups_adjacent_entries_and_filters_by_severity() {
        let input = [("4","one"),("4","one"),("2","token=hidden"),("4","one"),("6","two"),("7","three")].iter().enumerate().map(|(i,(p,m))| json!({"__REALTIME_TIMESTAMP":i.to_string(),"PRIORITY":p,"SYSLOG_IDENTIFIER":"svc","MESSAGE":m}).to_string()).collect::<Vec<_>>().join("\n");
        for (level, expected) in [("debug", 5), ("info", 4), ("warn", 3), ("error", 1)] {
            let query = LogQuery {
                lines: Some("6".into()),
                since: Some("today".into()),
                level: Some(level.into()),
                after: None,
            };
            let data = response(input.as_bytes(), &query, "now");
            assert_eq!(data["rows"].as_array().unwrap().len(), expected);
            assert_eq!(data["truncated"], true);
            assert!(!data.to_string().contains("hidden"));
            if level == "warn" {
                assert_eq!(data["rows"][0]["count"], 2);
                assert_eq!(
                    data["rows"][0]["last_time"],
                    "1970-01-01T00:00:00.000001+00:00"
                );
                assert_eq!(
                    data["lines"][0],
                    "1970-01-01T00:00:00+00:00 WARN agent-herder.service svc one ×2"
                );
            }
        }
    }

    #[test]
    fn keeps_hex_identifiers_under_id_keys_and_masks_other_long_values() {
        let session = "3e40416c1ce7aadff0043cf672b9d7a6";
        for text in [
            format!("session:{session} stalled"),
            format!("rule_ref=wait-rule:{session}{session} reason=x"),
            format!(r#"{{"request_id":"{session}","status":200}}"#),
        ] {
            assert_eq!(redact(&text), text);
        }
        for secret in [
            format!("key={session}"),
            format!("session:{}", "A".repeat(40)),
            format!("value: {session}"),
            format!("digest={session}"),
            format!("id={session}"),
        ] {
            assert!(redact(&secret).contains("[REDACTED]"), "{secret}");
        }
    }

    #[test]
    fn response_returns_journal_cursor_for_incremental_polling() {
        let input = [
            ("s=a;i=1", "one"),
            ("s=a;i=2", "one"),
            ("bad cursor!", "two"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (c, m))| {
            json!({"__REALTIME_TIMESTAMP":i.to_string(),"__CURSOR":c,"PRIORITY":"6","MESSAGE":m})
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
        let mut q = LogQuery {
            lines: None,
            since: None,
            level: Some("info".into()),
            after: None,
        };
        let data = response(input.as_bytes(), &q, "now");
        assert_eq!(data["cursor"], "s=a;i=2");
        assert_eq!(data["rows"][0]["cursor"], "s=a;i=2");
        assert_eq!(data["rows"][0]["count"], 2);
        assert!(data["rows"][1].get("cursor").is_none());
        q.after = Some("s=a;i=9".into());
        assert_eq!(response(b"", &q, "now")["cursor"], "s=a;i=9");
        q.after = Some("--evil".into());
        assert!(q.after().is_none());
        assert!(response(b"", &q, "now")["cursor"].is_null());
    }
}
