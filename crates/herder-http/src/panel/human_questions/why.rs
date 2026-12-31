//! Why a question source was not read whole, said once in the log when it changes.
use rmcp::model::CallToolResult;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex};

pub(super) const UNREADABLE_ROW: &str = "a row herder cannot read";

/// The rows of one adapter's answer and, when it cannot be taken whole, why.
pub(super) fn rows(result: Option<&CallToolResult>) -> (Vec<Value>, Option<String>) {
    let Some(result) = result else {
        return (vec![], Some("no answer in time".into()));
    };
    let data = result.structured_content.clone().unwrap_or_default();
    let code = data["code"].as_str().filter(|c| c.len() <= 80);
    if result.is_error == Some(true) {
        return (vec![], Some(code.unwrap_or("error without a code").into()));
    }
    let Some(rows) = data["questions"].as_array() else {
        return (vec![], Some("a reply without questions".into()));
    };
    let why = (data["partial"] == true).then(|| code.unwrap_or("the list is partial").into());
    (rows.clone(), why)
}

/// The log line when a source starts to fail, fails differently or reads again.
fn news(source: &str, before: Option<&str>, now: Option<&str>) -> Option<String> {
    match now {
        _ if before == now => None,
        Some(why) => Some(format!("question source {source} is not read: {why}")),
        None => Some(format!("question source {source} is read again")),
    }
}

pub(super) fn note(source: &str, why: Option<&str>) {
    static LAST: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(line) = news(source, last.get(source).map(String::as_str), why) {
        herder::qlog!("{line}");
    }
    match why {
        Some(why) => last.insert(source.into(), why.into()),
        None => last.remove(source),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_source_not_read_whole_says_why() {
        let ok = |data| CallToolResult::structured(data);
        let failed = CallToolResult::structured_error(json!({"code":"codex_question_source_busy"}));
        for (result, count, why) in [
            (None, 0, Some("no answer in time")),
            (Some(failed), 0, Some("codex_question_source_busy")),
            (Some(ok(json!({}))), 0, Some("a reply without questions")),
            (Some(ok(json!({"questions":[1],"partial":true}))), 1, Some("the list is partial")),
            (Some(ok(json!({"questions":[1],"partial":false}))), 1, None),
        ] {
            let (rows, said) = rows(result.as_ref());
            assert_eq!((rows.len(), said.as_deref()), (count, why));
        }
    }

    #[test]
    fn only_a_change_is_logged() {
        assert_eq!(news("s", None, None), None);
        assert_eq!(news("s", Some("a"), Some("a")), None);
        assert_eq!(news("s", None, Some("a")).unwrap(), "question source s is not read: a");
        assert_eq!(news("s", Some("a"), None).unwrap(), "question source s is read again");
    }
}
