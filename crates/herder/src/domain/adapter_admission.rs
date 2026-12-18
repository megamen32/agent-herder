use crate::domain::address::SessionAddress;
use serde_json::Value;

/// A native receipt identifies the exact admission for subsequent readback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeReceipt {
    pub target: SessionAddress,
    pub native_id: String,
}

/// Admission is not proof that the message is present in the native turn.
/// A warning describes an ancillary failure, never invalidates admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    pub receipt: NativeReceipt,
    pub warning: Option<Value>,
}

impl From<NativeReceipt> for Admission {
    fn from(receipt: NativeReceipt) -> Self {
        Self {
            receipt,
            warning: None,
        }
    }
}

/// Only a correlated ChatGPT runner can return these draft warnings. Do not
/// accept arbitrary adapter metadata into the protected task result.
pub(crate) fn foreign_draft_warning(
    enabled: bool,
    harness: &str,
    input: &str,
    session: &str,
    result: &Value,
) -> Option<Value> {
    if !enabled
        || result["harness"] != harness
        || result["inputId"] != input
        || result["sessionId"] != session
    {
        return None;
    }
    filter_warning(&result["warning"], 0)
}

fn filter_warning(value: &Value, depth: usize) -> Option<Value> {
    let code = value["code"].as_str()?;
    if depth >= 8
        || !matches!(
            code,
            "chatgpt_foreign_draft_restore_failed"
                | "chatgpt_foreign_draft_restore_pending"
                | "chatgpt_foreign_draft_restore_unverified"
                | "chatgpt_foreign_draft_save_failed"
                | "chatgpt_foreign_draft_clear_failed"
                | "chatgpt_foreign_draft_attachments_discarded"
                | "chatgpt_foreign_draft_unreadable"
        )
    {
        return None;
    }
    let path = value["path"].as_str().filter(|s| s.len() <= 4096);
    let text = value["text"].as_str().filter(|s| s.len() <= 512 * 1024);
    let mut warning = serde_json::json!({"code":code,"path":path,"text":text});
    if let Some(previous) = filter_warning(&value["previous_warning"], depth + 1) {
        warning["previous_warning"] = previous;
    }
    Some(warning)
}

#[test]
fn correlated_warning_table() {
    let base = serde_json::json!({"harness":"chatgpt","inputId":"i","sessionId":"s",
        "warning":{"code":"chatgpt_foreign_draft_restore_failed","path":"/private/draft.json","text":"ёж"}});
    for (harness, input, session, code, expected) in [
        (
            "chatgpt",
            "i",
            "s",
            "chatgpt_foreign_draft_restore_failed",
            true,
        ),
        (
            "chatgpt",
            "i",
            "s",
            "chatgpt_foreign_draft_restore_unverified",
            true,
        ),
        ("chatgpt", "i", "s", "unreviewed", false),
        (
            "zai",
            "i",
            "s",
            "chatgpt_foreign_draft_restore_failed",
            false,
        ),
        (
            "chatgpt",
            "other",
            "s",
            "chatgpt_foreign_draft_restore_failed",
            false,
        ),
        (
            "chatgpt",
            "i",
            "other",
            "chatgpt_foreign_draft_restore_failed",
            false,
        ),
    ] {
        let mut value = base.clone();
        value["warning"]["code"] = code.into();
        assert!(foreign_draft_warning(false, harness, input, session, &value).is_none());
        let warning = foreign_draft_warning(true, harness, input, session, &value);
        assert_eq!(warning.is_some(), expected);
        if let Some(warning) = warning {
            assert_eq!(warning["text"], "ёж");
            assert_eq!(warning["path"], "/private/draft.json");
        }
    }
}
