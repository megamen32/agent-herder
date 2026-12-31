//! Recovery of a watched page whose history never arrived. \`blank\` decides when; this
//! adapter observes the document and uses the existing draft- and stream-guarded reload.
use super::*;
use crate::adapters::chatgpt::{cooldown_remaining, reload::TextPage};
use crate::application::text_commands::blank;

pub(super) struct Blank {
    /// The first look without messages, or the last guarded reload attempt.
    since: Instant,
    loads: u32,
}

impl Sessions {
    pub(super) async fn step_blank_page(&mut self, config: &Config, stall_s: u64, remote: &str) {
        let Some(run) = self.text_runs.get_mut(remote) else { return };
        let seen = run.blank.get_or_insert_with(|| Blank { since: Instant::now(), loads: 0 });
        let (since, loads) = (seen.since, seen.loads);
        let cooling = || config.browser_id.as_deref().and_then(cooldown_remaining).is_some();
        if !blank::load_due(stall_s, loads, since.elapsed().as_secs(), cooling(), 0) {
            return;
        }
        let Some(mut page) = completed::attach_showing(config, remote).await else { return };
        let mut reset = false;
        let mut attempted = None;
        if let Page::ChatGpt(reader) = &mut page {
            match reader.text_page().await {
                TextPage::HasMessages => reset = true,
                TextPage::Empty { retry_ms } if blank::load_due(stall_s, loads, since.elapsed().as_secs(), cooling(), retry_ms) => {
                    let why = format!("text commands: chat {remote}: page shows no message, reload {}", loads.saturating_add(1));
                    let loaded = super::super::page::settling(reader.reload_page(&why)).await;
                    attempted = Some(if loaded { loads.saturating_add(1) } else { loads });
                }
                _ => {}
            }
        }
        page.release().await;
        if let Some(run) = self.text_runs.get_mut(remote) {
            if reset {
                run.blank = None;
            } else if let Some(loads) = attempted {
                run.blank = Some(Blank { since: Instant::now(), loads });
            }
        }
    }
}
