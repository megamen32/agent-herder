//! The one place that loads a ChatGPT tab again. A reload ends the answer stream the page's script reads (live 24.12: the end
//! and the answer of a turn with tools were lost). A reload can also destroy a draft with no text, just an attachment.
//! A reload is scheduled only while the exact composer is known empty and the page is not reading an answer stream.
//! Every caller goes through `reload_page` (readers) or `PageConnection::reload_guarded` (the script version check).

/// What the page's script says: how many answer streams it reads now; `null` for a page without the script.
pub(crate) const STREAMS_JS: &str = "typeof globalThis.__bezbrowserChatgptNetworkStreams === 'number' ? globalThis.__bezbrowserChatgptNetworkStreams : null";

// Browser-boundary probe/effect only: the document must be observed and rechecked in the
// same page before the timer destroys it. Keep this source owned by the Rust adapter.
const RELOAD_GUARD_JS: &str = r#"// DOM observation for ChatGPT reloads only. Use the same composer scope and file markers
// as native.js / foreign-draft.js. Unknown observations never authorize destruction of a draft.
const draftEditorSelector = '[contenteditable="true"][role="textbox"][aria-label="Ask ChatGPT"],[contenteditable="true"][role="textbox"][data-composer-markdown],#prompt-textarea[contenteditable="true"],textarea#prompt-textarea';
const draftPreviewSelector = '[data-file-id],[data-attachment-id],[data-testid*="file-thumbnail"],[data-testid*="file-preview"],' +
  '[data-testid*="attachment-preview"],[data-testid*="file-pill"],[data-testid*="attachment-chip"],' +
  '.group\\/composer-attachment,[data-testid*="remove-file"],[aria-label^="Remove file" i],' +
  '[aria-label^="Remove attachment" i],[aria-label^="Remove image" i],[aria-label^="Удалить файл" i],' +
  '[aria-label^="Удалить вложение" i],[aria-label^="Удалить изображение" i]';

// Pure decision: every observation must affirm that this exact composer has no draft.
const emptyReloadDraft = ({oneEditor, hasForm, filesClear, previewsClear, embeddedClear, text}) =>
  oneEditor === true && hasForm === true && filesClear === true && previewsClear === true &&
  embeddedClear === true && text === '';

// Like foreign-draft.js's readable empty placeholder, but deliberately narrower:
// only no nodes, one BR, or one empty P / P with one BR. Structural line breaks
// and unsupported empty elements are drafts or unknown, even with empty textContent.
const canonicalEmptyContent = copy => {
  if (copy.textContent !== '') return false;
  const placeholderBr = node => node.tagName === 'BR' && node.childNodes.length === 0;
  const nodes = [...copy.childNodes];
  if (nodes.length === 0) return true;
  if (nodes.length !== 1) return false;
  const node = nodes[0];
  if (placeholderBr(node)) return true;
  if (node.tagName !== 'P') return false;
  const children = [...node.childNodes];
  return children.length === 0 || (children.length === 1 && placeholderBr(children[0]));
};

const observeEmptyReloadDraft = doc => {
  try {
    const editors = [...doc.querySelectorAll(draftEditorSelector)];
    if (editors.length !== 1) return false;
    const editor = editors[0], form = editor.closest('form');
    if (!form || editor.disabled || editor.readOnly || editor.getAttribute('aria-disabled') === 'true') return false;
    const filesClear = [...doc.querySelectorAll('input[type="file"]')].every(input => input.files?.length === 0);
    const previewsClear = !form.querySelector(draftPreviewSelector);
    const copy = editor.cloneNode(true);
    // These are the composer's own suggestion widgets, not the user's text.
    copy.querySelectorAll('.ProseMirror-widget,[data-cumberbatch],[inert]').forEach(node => node.remove());
    const embeddedClear = !editor.querySelector('img,video,audio,canvas,svg') &&
      !copy.querySelector('[contenteditable="false"]');
    const text = typeof editor.value === 'string' ? editor.value : canonicalEmptyContent(copy) ? '' : null;
    return emptyReloadDraft({oneEditor: true, hasForm: true, filesClear, previewsClear, embeddedClear, text});
  } catch {
    return false;
  }
};

// An absent stream counter (older/no script) retains the existing behavior. A known
// open or malformed counter does not authorize a reload.
const reloadStreamsClear = streams => streams === undefined || streams === null || streams === 0;

// Like the native composer's visible controls: a Stop retained in the DOM but
// positively hidden by layout does not mean an answer is running. Unknown layout
// is not evidence that a Stop is hidden.
const hiddenReloadStop = (doc, button) => {
  if (button.getClientRects?.()?.length === 0) return true;
  const visibility = doc.defaultView?.getComputedStyle?.(button)?.visibility;
  return visibility === 'hidden' || visibility === 'collapse';
};
const reloadPageClear = (doc, streams) => {
  try {
    return reloadStreamsClear(streams) && observeEmptyReloadDraft(doc) &&
      ![...doc.querySelectorAll('button')].some(button =>
        (button.getAttribute('data-testid') === 'stop-button' ||
          /^(Stop$|Stop generating|Stop response|Остановить)/i.test(button.getAttribute('aria-label') || '')) &&
        !hiddenReloadStop(doc, button));
  } catch {
    return false;
  }
};

// The CDP evaluation returns before the document is destroyed. Recheck at the actual
// timer effect, because the owner may type, select a file or start an answer in the gap.
const scheduleGuardedReload = (safe, defer, reload) => {
  if (!safe()) return false;
  defer(() => { if (safe()) reload(); }, 0);
  return true;
};
"#;

/// The same page observation is used by the early calm check and the final reload effect.
pub(crate) fn page_clear_js() -> String {
    format!("(()=>{{{RELOAD_GUARD_JS}\nreturn reloadPageClear(document,globalThis.__bezbrowserChatgptNetworkStreams);}})()")
}

/// The load itself: return the scheduling receipt before the evaluation context is destroyed.
/// Recheck immediately before the actual timer effect; the page may have changed after a calm probe.
pub(crate) fn reload_js() -> String {
    format!("(()=>{{{RELOAD_GUARD_JS}\nreturn scheduleGuardedReload(() => reloadPageClear(document,globalThis.__bezbrowserChatgptNetworkStreams),setTimeout,() => location.reload());}})()")
}

/// A chat back from the archive: its page has no message box, so it holds no draft. A function of the chat's id that loads
/// that page again, unless a box or an answer stream appears before the timer.
pub(crate) fn boxless_reload_js() -> String {
    format!("(id=>{{{RELOAD_GUARD_JS}\nreturn scheduleGuardedReload(() => location.pathname==='/c/'+id && !document.querySelector('#prompt-textarea,'+draftEditorSelector) && reloadStreamsClear(globalThis.__bezbrowserChatgptNetworkStreams),setTimeout,() => location.reload());}})")
}

/// Document-start observation of the page's own history GET. Do not fetch, read its body,
/// or change the promise returned to the site. Retain only the 429 timing in this document.
pub(crate) const HISTORY_RETRY_JS: &str = r#"
      if (href && method.toUpperCase() === 'GET') {
        const url = new URL(href, location.href);
        const id = url.pathname.match(/^\/backend-api\/conversations?\/([\w-]{1,128})$/)?.[1];
        const path = location.pathname;
        if (url.origin === location.origin && id && path === '/c/' + id) {
          void promise.then(response => {
            if (response.status === 429 && !response.redirected && location.pathname === path) {
              window[Symbol.for('agent-herder.chatgpt.history-retry')] =
                {path, at: Date.now(), mono: performance.now(), header: response.headers.get('Retry-After')?.slice(0, 128)};
            }
          }).catch(() => {});
        }
      }
"#;

/// Take a display observation and the same document's Retry-After in one evaluation.
pub(super) const EMPTY_HISTORY_JS: &str = r#"(() => {
  const hasMessages = !!document.querySelector('main [data-message-id],main [data-message-author-role],main [data-user-message-bubble],main [data-response-body]');
  const retry = window[Symbol.for('agent-herder.chatgpt.history-retry')];
  return {hasMessages, retry: retry?.path === location.pathname ?
    {at: retry.at, elapsed: Math.floor(performance.now() - retry.mono), header: retry.header} : null};
})()"#;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TextPage {
    Unknown,
    HasMessages,
    Empty { retry_ms: u64 },
}

/// Interpret the page observation. Measure elapsed time in the browser so a skewed
/// runner clock cannot shorten a numeric Retry-After.
pub(super) fn text_page(value: &serde_json::Value) -> TextPage {
    match value["hasMessages"].as_bool() {
        Some(true) => TextPage::HasMessages,
        Some(false) => {
            let retry = &value["retry"];
            let at = retry["at"].as_u64().unwrap_or_default();
            let elapsed = retry["elapsed"].as_u64().unwrap_or_default();
            let seconds = super::throttle::server_secs(retry["header"].as_str(), at / 1000);
            let retry_ms = seconds.saturating_mul(1000).saturating_sub(elapsed);
            TextPage::Empty { retry_ms }
        }
        None => TextPage::Unknown,
    }
}

#[test]
fn table_the_history_retry_is_a_deadline_from_the_response() {
    use serde_json::json;
    for (observation, expected) in [
        (json!(null), TextPage::Unknown),
        (json!({"hasMessages":true}), TextPage::HasMessages),
        (json!({"hasMessages":false}), TextPage::Empty { retry_ms: 0 }),
        (json!({"hasMessages":false,"retry":{"at":1_123,"elapsed":877,"header":"60"}}), TextPage::Empty { retry_ms: 59_123 }),
        (json!({"hasMessages":false,"retry":{"at":1_123,"elapsed":60_000,"header":"60"}}), TextPage::Empty { retry_ms: 0 }),
        (json!({"hasMessages":false,"retry":{"at":1_123,"elapsed":877,"header":"Thu, 01 Jan 1970 00:01:00 GMT"}}), TextPage::Empty { retry_ms: 58_123 }),
    ] {
        assert_eq!(text_page(&observation), expected, "{observation}");
    }
}

/// Pure preliminary stream gate. The final page observation is still required before scheduling a reload.
pub(crate) fn allowed(streams_open: Option<u64>) -> bool {
    streams_open.is_none_or(|open| open == 0)
}

#[test]
fn table_a_page_with_an_open_answer_stream_is_not_loaded_again() {
    for (streams, expected) in [(None, true), (Some(0), true), (Some(1), false), (Some(3), false)] {
        assert_eq!(allowed(streams), expected, "{streams:?}");
    }
}

/// No source file loads a tab on its own: `location.reload` stands in this file only (the tests of fake pages name it in
/// their expressions and are left out).
#[test]
fn no_other_file_loads_a_page_than_this_one() {
    fn visit(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() { visit(&path, found); continue; }
            let name = path.to_string_lossy().into_owned();
            let test_file = name.contains("test") || name.ends_with("no_tab.rs");
            if name.ends_with(".rs") && !name.ends_with("chatgpt/reload.rs") && !test_file
                && std::fs::read_to_string(&path).unwrap().contains("location.reload") { found.push(name); }
        }
    }
    let mut found = Vec::new();
    visit(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
    assert!(found.is_empty(), "these load a page on their own: {found:?}");
}
