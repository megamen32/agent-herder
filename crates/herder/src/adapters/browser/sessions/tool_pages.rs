//! The tabs in which a model works with tools. Its calls are pressed between two requests, also in a tab whose chat is
//! not the one written to now: such a tab stays with the runner until the model is done.

use super::{Page, Sessions};

impl Sessions {
    fn pages(&mut self) -> impl Iterator<Item = &mut Page> {
        std::iter::once(&mut self.anchor).chain(self.writer.iter_mut().map(|(_, page)| page)).chain(self.at_tools.iter_mut())
    }

    pub(in crate::adapters::browser) fn tools_run(&self) -> bool {
        self.anchor.tools_run() || self.writer.iter().any(|(_, page)| page.tools_run()) || !self.at_tools.is_empty()
    }

    pub(in crate::adapters::browser) async fn press_tools(&mut self) {
        for page in self.pages().filter(|page| page.tools_run()) {
            page.press_tool().await;
        }
        let (running, done) = std::mem::take(&mut self.at_tools).into_iter().partition(Page::tools_run);
        self.at_tools = running;
        let done: Vec<Page> = done;
        for page in done {
            page.release().await;
        }
    }
}
