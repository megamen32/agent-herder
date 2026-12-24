//! One reading tab per profile, kept between open-tab reads: a read of an unmounted chat navigates it
//! instead of opening (and later closing) a tab of its own, which is ~4.5 s of the ~10 s a read takes.
//! The tab is closed again once it has been idle for `IDLE`, so it never lingers.
use super::super::super::port::Page;
use std::{collections::HashSet, sync::Mutex, time::Duration};

pub(super) const IDLE: Duration = Duration::from_secs(60);

/// Holds at most one value; each stored value gets a generation so a timer can expire exactly its own.
pub(super) struct Slot<T> {
    held: Option<(String, T, u64)>,
    next: u64,
}

impl<T> Slot<T> {
    pub(super) const fn new() -> Self {
        Self { held: None, next: 0 }
    }
    /// The held value, when it belongs to `owner`.
    pub(super) fn take(&mut self, owner: &str) -> Option<T> {
        match self.held.take() {
            Some((o, value, _)) if o == owner => Some(value),
            other => {
                self.held = other;
                None
            }
        }
    }
    /// Keep `value`, or give it back when the slot is already taken (the caller closes it).
    pub(super) fn put(&mut self, owner: &str, value: T) -> Result<u64, T> {
        if self.held.is_some() {
            return Err(value);
        }
        self.next += 1;
        self.held = Some((owner.to_owned(), value, self.next));
        Ok(self.next)
    }
    /// The value stored under `generation`, if it is still there untouched.
    pub(super) fn expire(&mut self, generation: u64) -> Option<T> {
        match self.held.take() {
            Some((_, value, g)) if g == generation => Some(value),
            other => {
                self.held = other;
                None
            }
        }
    }
}

static SLOT: Mutex<Slot<Page>> = Mutex::new(Slot::new());

pub(super) fn take(owner: &str) -> Option<Page> {
    SLOT.lock().unwrap_or_else(|e| e.into_inner()).take(owner)
}

/// What becomes of a reading tab.
#[derive(Debug, PartialEq)]
enum Fate {
    /// It stays open on its chat, without a lease of ours.
    Leave,
    /// It waits for the next read, which takes it to another chat.
    Hold,
    Close,
}

/// Pure: the tab of a chat a caller works through (`tab_pins`) stays; any other is held until it was idle for `IDLE`.
fn fate(chat: &str, pinned: &HashSet<String>, idle: bool) -> Fate {
    match (pinned.contains(chat), idle) {
        (true, _) => Fate::Leave,
        (false, false) => Fate::Hold,
        (false, true) => Fate::Close,
    }
}

fn pinned(owner: &str) -> HashSet<String> {
    super::super::super::tab_pins::current(owner, chrono::Utc::now().timestamp_millis().max(0) as u64)
}

async fn let_go(fate: Fate, page: Page) {
    match fate {
        Fate::Leave => page.release().await,
        Fate::Hold | Fate::Close => page.close_created().await,
    }
}

/// Keep a tab that read fine for the next read; let it go when the slot is busy or after `IDLE`.
pub(super) async fn keep(owner: &str, chat: &str, page: Page) {
    let fate_now = fate(chat, &pinned(owner), false);
    if fate_now == Fate::Leave {
        return let_go(fate_now, page).await;
    }
    let stored = SLOT.lock().unwrap_or_else(|e| e.into_inner()).put(owner, page);
    match stored {
        Ok(generation) => {
            let (owner, chat) = (owner.to_owned(), chat.to_owned());
            tokio::spawn(async move {
                tokio::time::sleep(IDLE).await;
                let page = SLOT.lock().unwrap_or_else(|e| e.into_inner()).expire(generation);
                if let Some(page) = page {
                    let_go(fate(&chat, &pinned(&owner), true), page).await;
                }
            });
        }
        Err(page) => let_go(Fate::Close, page).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_tab_of_a_pinned_chat_stays_and_any_other_is_held_then_closed() {
        let pinned = HashSet::from(["work".to_owned()]);
        for (chat, pins, idle, expected) in [
            ("work", &pinned, false, Fate::Leave),
            ("work", &pinned, true, Fate::Leave),
            ("other", &pinned, false, Fate::Hold),
            ("other", &pinned, true, Fate::Close),
            // The published set ran out: it holds nothing.
            ("work", &HashSet::new(), true, Fate::Close),
        ] {
            assert_eq!(fate(chat, pins, idle), expected, "{chat} idle={idle}");
        }
    }

    #[test]
    fn a_stored_value_is_handed_back_once_and_only_to_its_owner() {
        let mut slot = Slot::new();
        assert_eq!(slot.put("a", 1), Ok(1));
        assert_eq!(slot.take("b"), None);
        assert_eq!(slot.take("a"), Some(1));
        assert_eq!(slot.take("a"), None);
    }

    #[test]
    fn a_busy_slot_rejects_the_second_value_and_keeps_the_first() {
        let mut slot = Slot::new();
        assert_eq!(slot.put("a", 1), Ok(1));
        assert_eq!(slot.put("a", 2), Err(2));
        assert_eq!(slot.take("a"), Some(1));
    }

    #[test]
    fn table_a_timer_expires_only_the_value_it_was_started_for() {
        let mut slot = Slot::new();
        let first = slot.put("a", 1).unwrap();
        assert_eq!(slot.take("a"), Some(1));
        let second = slot.put("a", 2).unwrap();
        assert_ne!(first, second);
        assert_eq!(slot.expire(first), None, "the old timer must not close the new tab");
        assert_eq!(slot.expire(second), Some(2));
        assert_eq!(slot.expire(second), None);
    }
}
