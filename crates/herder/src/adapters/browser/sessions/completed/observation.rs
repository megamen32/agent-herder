
pub(super) const READ: &str = r#"(() => {
 const last = [...document.querySelectorAll('[data-message-id],[data-user-message-bubble],[data-chatgpt-selection-conversation-id][data-chatgpt-selection-message-id]')].at(-1);
 return {href:location.href, marker:sessionStorage.getItem('herder.reserved'),
   user:last?.hasAttribute('data-user-message-bubble'), role:last?.dataset.messageAuthorRole, id:last?.dataset.messageId,
   conversation:last?.dataset.chatgptSelectionConversationId, selection:last?.dataset.chatgptSelectionMessageId,
   editors:[...document.querySelectorAll('[contenteditable=true],textarea')].map(e=>(e.value||e.textContent||'').length),
   files:[...document.querySelectorAll('input[type=file]')].reduce((n,e)=>n+e.files.length,0),
   busy:!!document.querySelector('[data-testid=stop-button],[data-testid=stop-generating-button],.result-streaming,[data-testid*=attachment-preview],[data-testid*=remove-file],[aria-label="Stop generating"],[aria-label="Остановить генерацию"]')}
})()"#;

#[test]
fn page_probe_reads_only_the_marked_state() {
    // The busy selector must stay closed: #449 shipped it truncated, which made
    // every probe a SyntaxError and silently vetoed every eviction.
    for selector in ["[aria-label=\"Stop generating\"]", "[aria-label=\"Остановить генерацию\"]"] {
        assert!(READ.contains(selector), "{selector}");
    }
        // Balance: the object brace must close on the busy line before `})()`.
    let (opens, closes) = (READ.matches('{').count(), READ.matches('}').count());
    assert_eq!((opens, closes), (2, 2), "the probe object is unbalanced");
    // The probe must stay free of keys, requests and writes: it only reads what a close decision needs.
    for (needle, wanted) in [("sessionStorage.getItem", true), ("fetch(", false), ("setItem", false), ("localStorage", false)] {
        assert_eq!(READ.contains(needle), wanted, "{needle}");
    }
    for field in ["href", "marker", "editors", "files", "busy"] {
        assert!(READ.contains(field), "{field}");
    }
}
