use serde_json::Value;

pub(super) const READ: &str = r#"(() => {
 const last = [...document.querySelectorAll('[data-message-id],[data-user-message-bubble],[data-chatgpt-selection-conversation-id][data-chatgpt-selection-message-id]')].at(-1);
 return {href:location.href, marker:sessionStorage.getItem('herder.reserved'),
   user:last?.hasAttribute('data-user-message-bubble'), role:last?.dataset.messageAuthorRole, id:last?.dataset.messageId,
   conversation:last?.dataset.chatgptSelectionConversationId, selection:last?.dataset.chatgptSelectionMessageId,
   editors:[...document.querySelectorAll('[contenteditable=true],textarea')].map(e=>(e.value||e.textContent||'').length),
   files:[...document.querySelectorAll('input[type=file]')].reduce((n,e)=>n+e.files.length,0),
   busy:!!document.querySelector('[data-testid=stop-button],[data-testid=stop-generating-button],.result-streaming,[data-testid*=attachment-preview],[data-testid*=remove-file],[aria-label="Stop generating"],[aria-label="Остановить генерацию"]')};
})()"#;

pub(super) fn eligible(v: &Value, draft: &str, remote: &str, answer: &str) -> bool {
    let classic = v["role"] == "assistant" && v["id"] == answer;
    let selection = v["conversation"] == remote && v["selection"] == answer;
    let last = match (
        v.get("role").is_some() || v.get("id").is_some(),
        v.get("conversation").is_some() || v.get("selection").is_some(),
    ) {
        (true, true) => classic && selection,
        (true, false) => classic,
        (false, true) => selection,
        _ => false,
    };
    last && v["user"] == false
        && v["marker"] == draft
        && v["href"] == format!("https://chatgpt.com/c/{remote}")
        && v["files"] == 0
        && v["busy"] == false
        && v["editors"]
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(|n| *n == 0))
}

#[test]
fn exact_answer_in_either_dom_and_no_later_edits() {
    use serde_json::json;
    let base = json!({"marker":"draft:one","href":"https://chatgpt.com/c/chat","user":false,"files":0,"busy":false,"editors":[0]});
    for (change, want) in [
        (json!({"role":"assistant","id":"last"}), true),
        (json!({"conversation":"chat","selection":"last"}), true),
        (json!({"conversation":"other","selection":"last"}), false),
        (json!({"conversation":"chat","selection":"next"}), false),
        (
            json!({"conversation":"chat","selection":"last","role":"user"}),
            false,
        ),
        (json!({}), false),
    ] {
        let mut v = base.clone();
        v.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert_eq!(eligible(&v, "draft:one", "chat", "last"), want);
        for (key, value) in [
            ("user", json!(true)),
            ("marker", json!("other")),
            ("href", json!("other")),
            ("busy", json!(true)),
            ("files", json!(1)),
            ("editors", json!([0, 2])),
            ("editors", json!([])),
        ] {
            let mut edited = v.clone();
            edited[key] = value;
            assert!(!eligible(&edited, "draft:one", "chat", "last"));
        }
    }
}
