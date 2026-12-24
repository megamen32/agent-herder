//! The one place that loads a ChatGPT tab again. A reload ends the answer stream the page's script reads (live 24.12: the end
//! and the answer of a turn with tools were lost): no tab is loaded again while its script says that a stream is open.
//! Every caller goes through `reload_page` (readers) or `PageConnection::reload_guarded` (the script version check).

/// What the page's script says: how many answer streams it reads now; `null` for a page without the script.
pub(crate) const STREAMS_JS: &str = "typeof globalThis.__bezbrowserChatgptNetworkStreams === 'number' ? globalThis.__bezbrowserChatgptNetworkStreams : null";

/// The load itself (it destroys the evaluation context, so it is started from a timer and the call returns first).
pub(crate) const RELOAD_JS: &str = "(()=>{setTimeout(()=>location.reload(),0);return true})()";

/// Pure: a page may be loaded again unless its script says that an answer stream is open.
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
