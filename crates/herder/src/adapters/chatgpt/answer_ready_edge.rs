use super::answer_ready::{self, AnswerReady, EVENT_NAME, SCRIPT_NAME, SCRIPT_SOURCE};
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use serde_json::{Value, json};

pub fn script_save_args(browser_id: &str) -> Value {
    json!({"name": SCRIPT_NAME, "code": SCRIPT_SOURCE, "matches": ["https://chatgpt.com/*"], "runAt": "document_idle", "profiles": [browser_id]})
}

pub fn user_scripts_available(status: &Value, browser_id: &str) -> bool {
    status
        .get("structuredContent")
        .unwrap_or(status)
        .get("browsers")
        .and_then(Value::as_array)
        .is_some_and(|browsers| {
            browsers.iter().any(|browser| {
                browser.get("browserId").and_then(Value::as_str) == Some(browser_id)
                    && browser.get("userScripts").and_then(Value::as_str) == Some("available")
            })
        })
}

pub fn events_args(browser_id: &str, cursor: u64, wait_ms: u64) -> Value {
    json!({"browserId": browser_id, "script": SCRIPT_NAME, "name": EVENT_NAME, "since": cursor, "waitMs": wait_ms.min(60000), "limit": 100})
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ensure {
    Ready,
    Unavailable(&'static str),
}

pub fn ensure_script(mcp: &dyn BrowserMcp, browser_id: &str) -> Result<Ensure, ParentSinkError> {
    let status = mcp.call("browser_status", json!({}))?;
    if !user_scripts_available(&status, browser_id) {
        return Ok(Ensure::Unavailable("user_scripts_not_available"));
    }
    mcp.call("browser_script_save", script_save_args(browser_id))?;
    Ok(Ensure::Ready)
}

pub fn poll_events(
    mcp: &dyn BrowserMcp,
    browser_id: &str,
    cursor: u64,
    wait_ms: u64,
) -> Result<(Vec<AnswerReady>, u64), ParentSinkError> {
    let result = mcp.call(
        "browser_script_events",
        events_args(browser_id, cursor, wait_ms),
    )?;
    let (events, next) = answer_ready::parse_events(&result);
    let cursor = answer_ready::advance_cursor(cursor, next, &events);
    Ok((events, cursor))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{cell::RefCell, collections::VecDeque};

    struct Fake {
        calls: RefCell<Vec<(String, Value)>>,
        responses: RefCell<VecDeque<Result<Value, ParentSinkError>>>,
    }
    impl Fake {
        fn new(responses: Vec<Result<Value, ParentSinkError>>) -> Self {
            Self {
                calls: RefCell::new(vec![]),
                responses: RefCell::new(responses.into()),
            }
        }
    }
    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.borrow_mut().push((tool.into(), args));
            self.responses.borrow_mut().pop_front().unwrap()
        }
    }

    #[test]
    fn availability_and_args() {
        let status = json!({"browsers": [{"browserId":"other", "userScripts":"available"}, {"browserId":"b", "userScripts":"available"}]});
        assert!(user_scripts_available(&status, "b"));
        assert!(user_scripts_available(
            &json!({"structuredContent": status}),
            "b"
        ));
        assert!(!user_scripts_available(
            &json!({"browsers":[{"browserId":"b","userScripts":"unavailable"}]}),
            "b"
        ));
        assert!(!user_scripts_available(&json!(null), "b"));
        assert_eq!(
            script_save_args("b"),
            json!({"name": SCRIPT_NAME, "code": SCRIPT_SOURCE, "matches":["https://chatgpt.com/*"], "runAt":"document_idle", "profiles":["b"]})
        );
        assert_eq!(
            events_args("b", 4, 70000),
            json!({"browserId":"b", "script":SCRIPT_NAME, "name":EVENT_NAME, "since":4, "waitMs":60000, "limit":100})
        );
    }
    #[test]
    fn ensure_unavailable_does_not_save() {
        let mcp = Fake::new(vec![Ok(json!({"browsers":[]}))]);
        assert!(matches!(
            ensure_script(&mcp, "b").unwrap(),
            Ensure::Unavailable("user_scripts_not_available")
        ));
        assert_eq!(
            *mcp.calls.borrow(),
            vec![("browser_status".into(), json!({}))]
        );
    }
    #[test]
    fn ensure_ready_saves_once() {
        let mcp = Fake::new(vec![
            Ok(
                json!({"structuredContent":{"browsers":[{"browserId":"b","userScripts":"available"}]}}),
            ),
            Ok(json!({})),
        ]);
        assert!(matches!(ensure_script(&mcp, "b").unwrap(), Ensure::Ready));
        assert_eq!(
            *mcp.calls.borrow(),
            vec![
                ("browser_status".into(), json!({})),
                ("browser_script_save".into(), script_save_args("b"))
            ]
        );
    }
    #[test]
    fn poll_parses_and_advances_through_garbage() {
        let mcp = Fake::new(vec![Ok(
            json!({"next":9,"events":[null, {}, {"seq":8,"name":EVENT_NAME,"script":SCRIPT_NAME,"data":{"conversationId":"c","messageId":"m","ts":2}}]}),
        )]);
        let (events, cursor) = poll_events(&mcp, "b", 4, 1200).unwrap();
        assert_eq!(
            events,
            vec![AnswerReady {
                seq: 8,
                conversation_id: "c".into(),
                message_id: Some("m".into()),
                ts: 2
            }]
        );
        assert_eq!(cursor, 9);
        assert_eq!(
            *mcp.calls.borrow(),
            vec![("browser_script_events".into(), events_args("b", 4, 1200))]
        );
        let mcp = Fake::new(vec![Ok(json!(null))]);
        assert_eq!(poll_events(&mcp, "b", 4, 0).unwrap(), (vec![], 4));
    }
    #[test]
    fn errors_propagate() {
        let mcp = Fake::new(vec![Err(ParentSinkError::unknown("failed"))]);
        assert_eq!(ensure_script(&mcp, "b").unwrap_err().code, "failed");
        let mcp = Fake::new(vec![
            Ok(json!({"browsers":[{"browserId":"b","userScripts":"available"}]})),
            Err(ParentSinkError::unknown("save_failed")),
        ]);
        assert_eq!(ensure_script(&mcp, "b").unwrap_err().code, "save_failed");
        let mcp = Fake::new(vec![Err(ParentSinkError::unknown("poll_failed"))]);
        assert_eq!(
            poll_events(&mcp, "b", 0, 0).unwrap_err().code,
            "poll_failed"
        );
    }
}
