use super::*;
use crate::application::completion::ParentSinkError;
use serde_json::Value;
use std::sync::Mutex;

struct Missing(Mutex<Vec<String>>);
impl BrowserMcp for Missing {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        self.0
            .lock()
            .unwrap()
            .push(format!("{tool}:{}", args["action"]));
        Ok(json!({"tabs":[]}))
    }
}
struct Disappearing(Mutex<Vec<String>>);
impl BrowserMcp for Disappearing {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        self.0
            .lock()
            .unwrap()
            .push(format!("{tool}:{}", args["action"]));
        if tool == "browser_tabs" {
            Ok(json!({"tabs":[{"id":1,"url":"https://chatgpt.com/c/abc"}]}))
        } else {
            Err(ParentSinkError::unknown("gone"))
        }
    }
}
#[tokio::test]
async fn repeated_observation_never_creates_or_navigates() {
    let transport = Arc::new(Missing(Mutex::new(Vec::new())));
    let identity = CdpTargetIdentity {
        node_id: "node".into(),
        instance_id: "instance".into(),
        browser_context_id: "profile".into(),
        target_id: "unused".into(),
    };
    for _ in 0..3 {
        assert!(
            observe(
                transport.clone(),
                identity.clone(),
                "profile",
                "abc",
                "account"
            )
            .await
            .unwrap()
            .is_none()
        );
    }
    assert_eq!(
        *transport.0.lock().unwrap(),
        vec!["browser_tabs:\"list\""; 3]
    );
    let gone = Arc::new(Disappearing(Mutex::new(Vec::new())));
    assert!(
        observe(gone.clone(), identity, "profile", "abc", "account")
            .await
            .is_err()
    );
    assert_eq!(
        *gone.0.lock().unwrap(),
        vec!["browser_tabs:\"list\"", "browser_tab_claim:null"]
    );
}

fn tab(id: &str, profile: &str, url: &str) -> Target {
    Target {
        id: id.into(),
        profile: profile.into(),
        url: url.into(),
        account: "account".into(),
    }
}

#[test]
fn selects_only_one_exact_target_and_pinned_account() {
    let expected = Request {
        profile: "p",
        conversation: "abc",
        account: "account",
    };
    let good = tab("1", "p", "https://chatgpt.com/c/abc");
    assert_eq!(select_target(&[], &expected), Ok(None));
    assert_eq!(
        select_target(&[tab("1", "other", &good.url)], &expected),
        Ok(None)
    );
    for url in [
        "https://evil.example/c/abc",
        "https://chatgpt.com/c/abc/extra",
        "https://chatgpt.com/c/abcd",
    ] {
        assert_eq!(select_target(&[tab("1", "p", url)], &expected), Ok(None));
    }
    assert_eq!(
        select_target(&[good.clone()], &expected),
        Ok(Some("1".into()))
    );
    assert_eq!(
        select_target(&[tab("bezbrowser-tab-9", "p", &good.url), tab("bezbrowser-tab-12", "p", &good.url)], &expected),
        Ok(Some("bezbrowser-tab-12".into()))
    );
    assert_eq!(
        select_target(
            &[
                tab("1", "p", "https://chatgpt.com/c/abc"),
                tab("2", "p", "https://chatgpt.com/c/abc?x=1")
            ],
            &expected
        ),
        Ok(Some("1".into()))
    );
    let mut changed = tab("1", "p", "https://chatgpt.com/c/abc");
    changed.account = "other".into();
    assert_eq!(
        select_target(&[changed], &expected),
        Err(SelectError::AccountChanged)
    );
}
#[test]
fn account_pin_is_lowercase_for_reading_after_selection() {
    for pin in ["ABCDEF", "abcdef"] {
        let request = Request {
            profile: "p",
            conversation: "abc",
            account: pin,
        };
        let mut target = tab("1", "p", "https://chatgpt.com/c/abc");
        target.account = pin.into();
        assert_eq!(select_target(&[target], &request), Ok(Some("1".into())));
        assert_eq!(read_account_pin(pin), "abcdef");
    }
}
#[test]
fn read_errors_are_classified() {
    assert_eq!(
        classify_read_error(&ChatGptReadError::WrongOrigin),
        PassiveError::AccountChanged
    );
    assert_eq!(
        classify_read_error(&ChatGptReadError::AccountMismatch),
        PassiveError::AccountChanged
    );
    assert_eq!(
        classify_read_error(&ChatGptReadError::InvalidResponse),
        PassiveError::NoData
    );
    assert_eq!(
        classify_read_error(&ChatGptReadError::ProviderStatus(500)),
        PassiveError::Transport
    );
    assert_eq!(
        classify_read_error(&ChatGptReadError::ProviderStatus(429)),
        PassiveError::RateLimited(None)
    );
    assert_eq!(
        classify_read_error(&ChatGptReadError::RateLimited(240_000)),
        PassiveError::RateLimited(Some(240_000))
    );
}
#[test]
fn autopilot_passive_bridge_error_keeps_only_a_named_retry_as_a_cooldown() {
    use crate::application::completion::ParentSinkError;
    let cases = [
        (ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: Some(240_000), message: "owner_read_cooling_down".into() }, PassiveError::RateLimited(Some(240_000))),
        (ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: "owner_read_cooling_down".into() }, PassiveError::Transport),
        (ParentSinkError::unknown("browser_chat_unreachable"), PassiveError::Transport),
    ];
    for (error, expected) in cases {
        assert_eq!(bridge_error(&error), expected, "{error:?}");
    }
}
