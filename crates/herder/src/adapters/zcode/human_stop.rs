//! Human-stop hold for the ZCode Writer, read from the TypeScript store file
//! (`src/human-stop-store.ts`, `HumanStopStore.isHeld`). The pure part mirrors
//! `parseHumanStopFile` and `isHeld`: the whole file must parse, and the first
//! record for (harness, id) decides. The edge reads the file on every check;
//! there is no cache, so a stop written by another process applies at once.
use serde_json::Value;
use std::{fs, io, path::PathBuf};

const HARNESSES: &[&str] = &[
    "opencode",
    "claude",
    "codex",
    "qoder",
    "hermes",
    "zcode",
    "fast-agent",
    "chatgpt",
    "zai",
    "browser-chat",
    "minimax-code",
];
const MAX_ID: usize = 512;
const MAX_TITLE: usize = 500;
const MAX_REASON: usize = 1000;
/// `parseHumanStopFile` keeps only the last 128 generated-input records.
const MAX_GENERATED: usize = 128;

/// Reason shown to the operator when the store cannot be trusted. The TS adapter
/// throws here and sends nothing, so the Rust Writer refuses the send.
pub const INVALID: &str =
    "Файл остановок человека повреждён: статус чата неизвестен, отправка запрещена";
/// Reason when the file exists but cannot be read at all.
pub const UNREADABLE: &str =
    "Файл остановок человека не читается: отправка запрещена, пока статус чата неизвестен";

/// Hold source for one process: `Ok(true)` held, `Ok(false)` free, `Err` refuses.
pub type Hold = Box<dyn Fn(&str) -> Result<bool, String>>;

/// One validated store record, reduced to the fields the hold decision reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub harness: String,
    pub id: String,
    pub active: bool,
}

/// Pure decision: `content` is the file text, `None` when the file is absent.
/// An absent file holds nothing (as in TS, where ENOENT yields an empty store).
pub fn held(content: Option<&str>, harness: &str, id: &str) -> Result<bool, &'static str> {
    let Some(content) = content else {
        return Ok(false);
    };
    let entries = parse(content)?;
    Ok(entries
        .iter()
        .find(|e| e.harness == harness && e.id == id)
        .is_some_and(|e| e.active))
}

/// Strict parse of the whole file, record by record, as `parseHumanStopFile` does.
pub fn parse(content: &str) -> Result<Vec<Entry>, &'static str> {
    let value: Value = serde_json::from_str(content).map_err(|_| INVALID)?;
    let file = value.as_object().ok_or(INVALID)?;
    if file.get("version").and_then(Value::as_f64) != Some(1.0) {
        return Err(INVALID);
    }
    let sessions = file
        .get("sessions")
        .and_then(Value::as_array)
        .ok_or(INVALID)?;
    let entries = sessions.iter().map(record).collect::<Result<Vec<_>, _>>()?;
    if let Some(generated) = file.get("generatedInputs") {
        let generated = generated.as_array().ok_or(INVALID)?;
        let kept = generated.len().saturating_sub(MAX_GENERATED);
        generated[kept..].iter().try_for_each(generated_record)?;
    }
    Ok(entries)
}

fn record(value: &Value) -> Result<Entry, &'static str> {
    let input = value.as_object().ok_or(INVALID)?;
    let active = input
        .get("active")
        .and_then(Value::as_bool)
        .ok_or(INVALID)?;
    let ignored = string_array(input.get("ignoredStopIds")).ok_or(INVALID)?;
    if let Some(released) = input.get("releasedOwnerStopIds") {
        string_array(Some(released)).ok_or(INVALID)?;
    }
    let harness = harness(input.get("harness"))?;
    let id = bounded(input.get("id"), MAX_ID).ok_or(INVALID)?;
    let stop = input.get("stop").ok_or(INVALID)?;
    let stop_id = stop_evidence(stop)?;
    if let Some(title) = input.get("title").filter(|v| v.is_string()) {
        bounded(Some(title), MAX_TITLE).ok_or(INVALID)?;
    }
    if let Some(cleared) = input.get("clearedAt").filter(|v| v.is_string()) {
        iso(Some(cleared)).ok_or(INVALID)?;
    }
    if active && ignored.iter().any(|item| *item == stop_id) {
        return Err(INVALID);
    }
    Ok(Entry {
        harness,
        id,
        active,
    })
}

fn generated_record(value: &Value) -> Result<(), &'static str> {
    let input = value.as_object().ok_or(INVALID)?;
    let digest = input.get("digest").and_then(Value::as_str).ok_or(INVALID)?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(INVALID);
    }
    harness(input.get("harness"))?;
    bounded(input.get("id"), MAX_ID).ok_or(INVALID)?;
    if let Some(turn) = input
        .get("turnId")
        .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
    {
        bounded(Some(turn), MAX_ID).ok_or(INVALID)?;
    }
    iso(input.get("expiresAt")).ok_or(INVALID)?;
    Ok(())
}

/// Validates `normalizeStopEvidence` and returns the trimmed stop id.
fn stop_evidence(value: &Value) -> Result<String, &'static str> {
    let input = value.as_object().ok_or(INVALID)?;
    let id = bounded(input.get("id"), MAX_ID).ok_or(INVALID)?;
    iso(input.get("at")).ok_or(INVALID)?;
    bounded(input.get("reason"), MAX_REASON).ok_or(INVALID)?;
    if let Some(turn) = input
        .get("turnId")
        .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
    {
        bounded(Some(turn), MAX_ID).ok_or(INVALID)?;
    }
    Ok(id)
}

fn harness(value: Option<&Value>) -> Result<String, &'static str> {
    let name = bounded(value, MAX_ID).ok_or(INVALID)?;
    HARNESSES
        .contains(&name.as_str())
        .then_some(name)
        .ok_or(INVALID)
}

/// `bounded` in TS: a non-empty string after trim, no longer than `max` UTF-16 units.
fn bounded(value: Option<&Value>, max: usize) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty() && text.encode_utf16().count() <= max).then(|| text.to_owned())
}

fn string_array(value: Option<&Value>) -> Option<Vec<String>> {
    value?
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// RFC 3339 only. JS `Date.parse` is more lenient; a stricter reader refuses
/// more files, which fails closed and never lets a stop through unseen.
fn iso(value: Option<&Value>) -> Option<()> {
    chrono::DateTime::parse_from_rfc3339(value?.as_str()?)
        .ok()
        .map(|_| ())
}

/// What one read of the store file observed. The edge produces it; the rest is pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    Absent,
    Failed,
    Text(String),
}

/// Pure classification of a raw read: only a missing file is `Absent`.
pub fn observed(raw: Result<String, io::ErrorKind>) -> Read {
    match raw {
        Ok(text) => Read::Text(text),
        Err(io::ErrorKind::NotFound) => Read::Absent,
        Err(_) => Read::Failed,
    }
}

/// Pure decision for one session from one observed read.
pub fn decide(read: &Read, harness: &str, id: &str) -> Result<bool, &'static str> {
    match read {
        Read::Absent => held(None, harness, id),
        Read::Failed => Err(UNREADABLE),
        Read::Text(text) => held(Some(text), harness, id),
    }
}

/// Fail closed: only an explicit "not held" lets a send through.
pub fn blocks(decision: &Result<bool, String>) -> bool {
    !matches!(decision, Ok(false))
}

/// Edge: reads the store file on every call and applies the pure decision.
pub fn source(path: PathBuf) -> Hold {
    Box::new(move |id: &str| {
        let raw = fs::read_to_string(&path).map_err(|error| error.kind());
        decide(&observed(raw), "zcode", id).map_err(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AT: &str = "2026-12-22T10:00:00Z";

    fn stop(id: &str) -> Value {
        json!({"id": id, "at": AT, "reason": "explicit-stop"})
    }

    fn rec(harness: &str, id: &str, active: bool) -> Value {
        json!({"harness": harness, "id": id, "active": active, "stop": stop("explicit-stop:1"), "ignoredStopIds": []})
    }

    fn file(sessions: Vec<Value>) -> String {
        json!({"version": 1, "sessions": sessions}).to_string()
    }

    #[test]
    fn hold_table() {
        let digest = "a".repeat(64);
        let generated = |digest: &str| json!({"harness": "zcode", "id": "s1", "digest": digest, "expiresAt": AT});
        let many: Vec<Value> = (0..=MAX_GENERATED)
            .map(|i| generated(if i == 0 { "bad" } else { digest.as_str() }))
            .collect();
        let mut ignored_stop = rec("zcode", "s1", true);
        ignored_stop["ignoredStopIds"] = json!(["explicit-stop:1"]);
        let cases: Vec<(&str, Option<String>, &str, &str, Result<bool, &str>)> = vec![
            ("no file is free", None, "zcode", "s1", Ok(false)),
            ("empty store", Some(file(vec![])), "zcode", "s1", Ok(false)),
            ("active record holds", Some(file(vec![rec("zcode", "s1", true)])), "zcode", "s1", Ok(true)),
            ("inactive record is free", Some(file(vec![rec("zcode", "s1", false)])), "zcode", "s1", Ok(false)),
            ("other session is free", Some(file(vec![rec("zcode", "s2", true)])), "zcode", "s1", Ok(false)),
            ("other harness is free", Some(file(vec![rec("codex", "s1", true)])), "zcode", "s1", Ok(false)),
            ("first match decides", Some(file(vec![rec("zcode", "s1", false), rec("zcode", "s1", true)])), "zcode", "s1", Ok(false)),
            ("record id is trimmed", Some(file(vec![rec("zcode", " s1 ", true)])), "zcode", "s1", Ok(true)),
            ("input id is not trimmed", Some(file(vec![rec("zcode", "s1", true)])), "zcode", " s1 ", Ok(false)),
            ("broken json refuses", Some("{".into()), "zcode", "s1", Err(INVALID)),
            ("version 2 refuses", Some(json!({"version": 2, "sessions": []}).to_string()), "zcode", "s1", Err(INVALID)),
            ("sessions not array refuses", Some(json!({"version": 1, "sessions": {}}).to_string()), "zcode", "s1", Err(INVALID)),
            ("one bad record refuses the whole file", Some(file(vec![rec("zcode", "s2", true), json!({"harness": "zcode"})])), "zcode", "s1", Err(INVALID)),
            ("unknown harness refuses", Some(file(vec![rec("nope", "s2", false)])), "zcode", "s1", Err(INVALID)),
            ("blank title refuses", Some(file(vec![{ let mut r = rec("zcode", "s2", false); r["title"] = json!("  "); r }])), "zcode", "s1", Err(INVALID)),
            ("bad clearedAt refuses", Some(file(vec![{ let mut r = rec("zcode", "s2", false); r["clearedAt"] = json!("soon"); r }])), "zcode", "s1", Err(INVALID)),
            ("active and already ignored refuses", Some(file(vec![ignored_stop])), "zcode", "s1", Err(INVALID)),
            ("bad generated digest refuses", Some(json!({"version": 1, "sessions": [], "generatedInputs": [generated("XY")]}).to_string()), "zcode", "s1", Err(INVALID)),
            ("generatedInputs not array refuses", Some(json!({"version": 1, "sessions": [], "generatedInputs": null}).to_string()), "zcode", "s1", Err(INVALID)),
            ("only last 128 generated inputs are read", Some(json!({"version": 1, "sessions": [rec("zcode", "s1", true)], "generatedInputs": many}).to_string()), "zcode", "s1", Ok(true)),
        ];
        for (name, content, harness, id, expected) in cases {
            assert_eq!(held(content.as_deref(), harness, id), expected, "{name}");
        }
    }

    #[test]
    fn observed_reads_classify_only_a_missing_file_as_absent() {
        assert_eq!(observed(Err(io::ErrorKind::NotFound)), Read::Absent);
        assert_eq!(observed(Err(io::ErrorKind::PermissionDenied)), Read::Failed);
        assert_eq!(observed(Err(io::ErrorKind::IsADirectory)), Read::Failed);
        assert_eq!(observed(Ok("{}".into())), Read::Text("{}".into()));
    }

    #[test]
    fn decisions_follow_the_observed_read() {
        let active = file(vec![rec("zcode", "s1", true)]);
        let cases = [
            (Read::Absent, Ok(false)),
            (Read::Failed, Err(UNREADABLE)),
            (Read::Text("{".into()), Err(INVALID)),
            (Read::Text(active.clone()), Ok(true)),
        ];
        for (read, expected) in cases {
            assert_eq!(decide(&read, "zcode", "s1"), expected, "{read:?}");
        }
        assert_eq!(decide(&Read::Text(active), "zcode", "other"), Ok(false));
    }

    #[test]
    fn an_undecided_hold_blocks_the_send() {
        let cases: [(Result<bool, String>, bool); 3] = [
            (Ok(true), true),
            (Ok(false), false),
            (Err(UNREADABLE.to_owned()), true),
        ];
        for (decision, blocked) in cases {
            assert_eq!(blocks(&decision), blocked, "{decision:?}");
        }
    }

    #[test]
    fn parse_returns_every_validated_record() {
        let entries = parse(&file(vec![
            rec("zcode", "s1", true),
            rec("codex", "c9", false),
        ]))
        .unwrap();
        assert_eq!(
            entries,
            vec![
                Entry {
                    harness: "zcode".into(),
                    id: "s1".into(),
                    active: true
                },
                Entry {
                    harness: "codex".into(),
                    id: "c9".into(),
                    active: false
                },
            ]
        );
    }
}
