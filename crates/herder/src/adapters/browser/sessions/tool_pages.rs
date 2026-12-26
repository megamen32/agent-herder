//! The tabs in which a model works with tools. Its calls are pressed between two requests, also in a tab whose chat is
//! not the one written to now: such a tab stays with the runner until the model is done.

use super::{Config, Page, Sessions};

impl Sessions {
    pub(in crate::adapters::browser) fn tools_run(&self) -> bool {
        self.anchor.tools_run() || self.writer.iter().any(|(_, page)| page.tools_run()) || !self.at_tools.is_empty()
    }

    pub(in crate::adapters::browser) async fn press_tools(&mut self) {
        let held = self.writer.iter_mut().map(|(_, page)| page).chain(self.at_tools.values_mut());
        for page in std::iter::once(&mut self.anchor).chain(held).filter(|page| page.tools_run()) {
            page.press_tool().await;
        }
        let done: Vec<String> = self.at_tools.iter().filter(|(_, page)| !page.tools_run()).map(|(chat, _)| chat.clone()).collect();
        for chat in done {
            if let Some(page) = self.at_tools.remove(&chat) {
                page.release().await;
            }
        }
    }

    /// The tab kept for the tools of this chat becomes the writer again: only it knows of them and hears the answer.
    /// A tab that is gone or shows something else is let go, and the chat is read as any other.
    pub(super) async fn take_up(&mut self, config: &Config, remote: &str) {
        if self.writer.as_ref().is_some_and(|(route, _)| route == remote) {
            return;
        }
        let Some(mut page) = self.at_tools.remove(remote) else { return };
        if page.on_route(config.provider, remote).await.unwrap_or(false) {
            self.release_writer().await;
            self.writer = Some((remote.to_owned(), page));
        } else {
            page.release().await;
        }
    }
}
