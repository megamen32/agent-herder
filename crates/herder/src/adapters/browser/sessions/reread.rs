//! A tab whose page no longer adds new turns to its own copy of the chat (live 23.12: old messages while the answer was
//! there) shows them after it loads the chat again. One reload of the tab, then a few looks at its rows.
use super::*;

/// Pauses before each look after the reload; together they fit into the owner's response deadline.
const LOOKS_MS: [u64; 4] = [1_000, 1_500, 2_500, 4_000];

/// The rows of `chat` after its tab was loaded again, once `shown` accepts them. `None`: no free tab shows the chat, or
/// the page still does not have what was asked for.
pub(in crate::adapters::browser) async fn reread(config: &Config, chat: &str, session: &str, limit: usize, shown: impl Fn(&Value) -> bool) -> Option<Value> {
    let mut page = completed::attach_showing(config, chat).await?;
    let mut found = None;
    if let Page::ChatGpt(reader) = &mut page {
        // The tab reads the answer of a turn that goes on: loading the page again would end that stream for good (live 24.12:
        // the end and the answer of a turn were lost this way).
        if !reload_allowed(reader.network_streams_open().await) {
            page.release().await;
            crate::adapters::chatgpt::diag_emit("chatgpt chat not loaded again: its page is reading an answer stream");
            return None;
        }
        reader.reload_page().await;
        for pause in LOOKS_MS {
            tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
            found = page.messages(chat, session, limit).await.ok().filter(&shown);
            if found.is_some() {
                break;
            }
        }
    }
    page.release().await;
    crate::adapters::chatgpt::diag_emit(&format!("chatgpt chat loaded again: its copy was old; the turn shown={}", found.is_some()));
    found
}

/// Pure: a page may be loaded again unless its script says that an answer stream is open.
fn reload_allowed(streams_open: Option<u64>) -> bool {
    streams_open.is_none_or(|open| open == 0)
}

#[test]
fn table_a_page_with_an_open_answer_stream_is_not_loaded_again() {
    for (streams, expected) in [(None, true), (Some(0), true), (Some(1), false), (Some(3), false)] {
        assert_eq!(reload_allowed(streams), expected, "{streams:?}");
    }
}
