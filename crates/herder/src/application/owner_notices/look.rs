//! Keep the standing cost of the question look small. One snapshot is
//! shared between the notice loop and open pages; a look rereads only the
//! folders whose sessions moved since the last look, with a full look every
//! few minutes. Pure: the caller passes the listing, the memory and `now`.
use std::collections::BTreeMap;

/// A full look at least this often, even when nothing seems to move.
pub const FULL_EVERY_SECONDS: i64 = 5 * 60;
/// A snapshot younger than this is handed to a page as it is.
pub const SHARE_SECONDS: i64 = 15;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory<T = i64> {
    pub last_full: Option<i64>,
    /// Folder -> the session changes seen in it at the last look.
    pub seen: BTreeMap<String, T>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look {
    /// Read every folder's questions.
    Full,
    /// Read only these folders; the rest stay as in the shared snapshot.
    Folders(Vec<String>),
}

/// `moved` is folder -> the session change signature from the cheap listing.
/// A folder rereads when it is new or its signature changed.
pub fn plan<T: PartialEq>(moved: &BTreeMap<String, T>, memory: &Memory<T>, now: i64) -> Look {
    let due = memory
        .last_full
        .is_none_or(|t| now.saturating_sub(t) >= FULL_EVERY_SECONDS);
    if due {
        return Look::Full;
    }
    Look::Folders(
        moved
            .iter()
            .filter(|(folder, at)| memory.seen.get(*folder) != Some(*at))
            .map(|(folder, _)| folder.clone())
            .collect(),
    )
}

/// The memory after a look of `look` with the listing `moved`.
pub fn remember<T: Clone>(memory: &Memory<T>, look: &Look, moved: &BTreeMap<String, T>, now: i64) -> Memory<T> {
    Memory {
        last_full: if *look == Look::Full {
            Some(now)
        } else {
            memory.last_full
        },
        seen: moved.clone(),
    }
}

/// A page takes the shared snapshot when it is young enough.
pub fn share(snapshot_at: Option<i64>, now: i64) -> bool {
    snapshot_at.is_some_and(|t| now.saturating_sub(t) < SHARE_SECONDS && now >= t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(items: &[(&str, i64)]) -> BTreeMap<String, i64> {
        items.iter().map(|(f, t)| ((*f).to_owned(), *t)).collect()
    }

    #[test]
    fn plan_table() {
        let full = Memory {
            last_full: Some(1000),
            seen: moved(&[("a", 10), ("b", 20)]),
        };
        for (case, listing, memory, now, want) in [
            (
                "first look is full",
                moved(&[("a", 10)]),
                Memory::default(),
                1000,
                Look::Full,
            ),
            (
                "nothing moved: no folder",
                moved(&[("a", 10), ("b", 20)]),
                full.clone(),
                1020,
                Look::Folders(vec![]),
            ),
            (
                "one folder moved",
                moved(&[("a", 11), ("b", 20)]),
                full.clone(),
                1020,
                Look::Folders(vec!["a".into()]),
            ),
            (
                "a new folder",
                moved(&[("a", 10), ("b", 20), ("c", 1)]),
                full.clone(),
                1020,
                Look::Folders(vec!["c".into()]),
            ),
            (
                "a full look every few minutes",
                moved(&[("a", 10)]),
                full.clone(),
                1000 + FULL_EVERY_SECONDS,
                Look::Full,
            ),
        ] {
            assert_eq!(plan(&listing, &memory, now), want, "{case}");
        }
    }

    #[test]
    fn share_table() {
        for (case, at, now, want) in [
            ("no snapshot", None, 100, false),
            ("young", Some(95), 100, true),
            ("old", Some(100 - SHARE_SECONDS), 100, false),
            ("from the future", Some(101), 100, false),
        ] {
            assert_eq!(share(at, now), want, "{case}");
        }
    }

    /// One idle minute, a look every 20 s, 14 folders, 5 listing pages.
    /// Before: every look read every page and every folder's form. After: the
    /// pages once per look and no folder, since nothing moved.
    #[test]
    fn an_idle_minute_costs_few_requests() {
        const PAGES: usize = 5;
        let listing: BTreeMap<String, i64> =
            (0..14).map(|i| (format!("folder-{i}"), 100)).collect();
        let before = (0..3).map(|_| PAGES + listing.len()).sum::<usize>();
        let mut memory = remember(&Memory::default(), &Look::Full, &listing, 1000);
        let mut after = 0;
        for now in [1020, 1040, 1060] {
            let look = plan(&listing, &memory, now);
            after += PAGES
                + match &look {
                    Look::Full => listing.len(),
                    Look::Folders(f) => f.len(),
                };
            memory = remember(&memory, &look, &listing, now);
        }
        assert_eq!(before, 57);
        assert_eq!(after, 15);
        // A page opened in that minute takes the snapshot of the last look.
        assert!(share(Some(1060), 1070));
    }
}
