//! A tab whose page no longer adds new turns to its own copy of the chat (live 23.12: old messages while the answer was
//! there) shows them after it loads the chat again. One reload of the tab, then a few looks at its rows.
use super::*;

/// Pauses before each look after the reload; together they fit into the owner's response deadline.
const LOOKS_MS: [u64; 4] = [1_000, 1_500, 2_500, 4_000];

/// The rows of `chat` after its tab was loaded again, once `shown` accepts them. `None`: no free tab shows the chat, or
/// the page still does not have what was asked for.
pub(in crate::adapters::browser) async fn reread(config: &Config, chat: &str, session: &str, limit: usize, shown: impl Fn(&Value) -> bool) -> Option<Value> {
    if crate::adapters::chatgpt::dots::is_session(chat) {
        return None; // The rows of a Dot come from its room's history, not from a copy on the page.
    }
    let mut page = completed::attach_showing(config, chat).await?;
    let mut found = None;
    if let Page::ChatGpt(reader) = &mut page {
        // A tab that reads the answer of a turn that goes on is not loaded again (see `chatgpt::reload`).
        if !reader.reload_page("settle: the copy of the chat was old").await {
            page.release().await;
            return None;
        }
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
