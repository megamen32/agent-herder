//! The runner of written commands and a page that stayed empty (`application::text_commands::blank` decides when it is
//! loaded again). Live 30.12: the site refused a chat to its reloaded page with 429, and nobody loaded it again for hours.
use super::*;
use crate::application::text_commands::blank;

/// Since when the reads of a chat give nothing.
pub(super) struct Blank {
    /// The first such look, or the last reload.
    since: Instant,
    loads: u32,
}

impl Sessions {
    /// A look at `remote` gave no message: once that lasts, its tab is loaded again if its page is really empty.
    pub(super) async fn step_blank_page(&mut self, config: &Config, stall_s: u64, remote: &str) {
        let Some(run) = self.text_runs.get_mut(remote) else { return };
        let seen = run.blank.get_or_insert_with(|| Blank { since: Instant::now(), loads: 0 });
        let cooling = config.browser_id.as_deref().and_then(crate::adapters::chatgpt::cooldown_remaining).is_some();
        if !blank::load_due(stall_s, seen.loads, seen.since.elapsed().as_secs(), cooling) {
            return;
        }
        seen.since = Instant::now();
        let loads = seen.loads + 1;
        let Some(mut page) = completed::attach_showing(config, remote).await else { return };
        let loaded = match &mut page {
            Page::ChatGpt(reader) => super::super::page::settling(reader.reload_empty(remote)).await,
            _ => false,
        };
        page.release().await;
        if loaded {
            crate::adapters::chatgpt::diag_emit(&format!("text commands: chat {remote}: its page shows no message, loaded again ({loads})"));
            if let Some(seen) = self.text_runs.get_mut(remote).and_then(|run| run.blank.as_mut()) {
                seen.loads = loads;
            }
        }
    }
}
