use serde_json::Value;

/// Facts about the page: `stop` holds one entry per busy marker, `true` when that
/// marker is visible. A hidden stop button left in a finished chat's DOM is not busy.
pub(super) const READ: &str = r#"(() => {
 const visible = e => e.checkVisibility ? e.checkVisibility({checkVisibilityCSS:true}) : e.getClientRects().length > 0;
 const last = [...document.querySelectorAll('[data-message-id],[data-user-message-bubble],[data-chatgpt-selection-conversation-id][data-chatgpt-selection-message-id]')].at(-1);
 return {href:location.href, marker:sessionStorage.getItem('herder.reserved'),
   user:last?.hasAttribute('data-user-message-bubble'), role:last?.dataset.messageAuthorRole, id:last?.dataset.messageId,
   conversation:last?.dataset.chatgptSelectionConversationId, selection:last?.dataset.chatgptSelectionMessageId,
   editors:[...document.querySelectorAll('[contenteditable=true],textarea')].map(e=>(e.value||e.textContent||'').length),
   files:[...document.querySelectorAll('input[type=file]')].reduce((n,e)=>n+e.files.length,0),
   stop:[...document.querySelectorAll('[data-testid=stop-button],[data-testid=stop-generating-button],.result-streaming,[data-testid*=attachment-preview],[data-testid*=remove-file],[aria-label="Stop"],[aria-label="Stop generating"],[aria-label="Остановить генерацию"]')].map(visible)}
})()"#;

/// Busy when a visible busy marker is on the page. A probe without the marker
/// list is unknown, and unknown counts as busy so that nothing is closed on a guess.
pub(super) fn busy(probe: &Value) -> bool {
    match probe["stop"].as_array() {
        None => true,
        Some(marks) => marks.iter().any(|mark| mark.as_bool() == Some(true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_busy_counts_only_visible_markers() {
        for (probe, expected) in [
            (json!({"stop": []}), false),
            (json!({"stop": [false]}), false),
            (json!({"stop": [false, false]}), false),
            (json!({"stop": [true]}), true),
            (json!({"stop": [false, true]}), true),
            (json!({"stop": [true, false]}), true),
            (json!({"busy": false}), true),
            (json!({"stop": null}), true),
            (json!(null), true),
        ] {
            assert_eq!(busy(&probe), expected, "{probe}");
        }
    }

    #[test]
    fn page_probe_reads_only_the_marked_state() {
        // The busy selector must stay closed: #449 shipped it truncated, which made
        // every probe a SyntaxError and silently vetoed every eviction.
        for selector in ["[aria-label=\"Stop\"]", "[aria-label=\"Stop generating\"]", "[aria-label=\"Остановить генерацию\"]"] {
            assert!(READ.contains(selector), "{selector}");
        }
        // Balance: the object brace must close on the busy line before `})()`.
        let (opens, closes) = (READ.matches('{').count(), READ.matches('}').count());
        assert_eq!((opens, closes), (3, 3), "the probe object is unbalanced");
        // The probe must stay free of keys, requests and writes: it only reads what a close decision needs.
        for (needle, wanted) in [("sessionStorage.getItem", true), ("fetch(", false), ("setItem", false), ("localStorage", false)] {
            assert_eq!(READ.contains(needle), wanted, "{needle}");
        }
        for field in ["href", "marker", "editors", "files", "stop", "checkVisibility"] {
            assert!(READ.contains(field), "{field}");
        }
    }
}
