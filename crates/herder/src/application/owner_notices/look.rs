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
pub struct Memory<F = i64> {
    pub last_full: Option<i64>,
    /// Folder -> fingerprint of its sessions at the last successful read.
    pub seen: BTreeMap<String, F>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look {
    /// Read every folder's questions.
    Full,
    /// Read only these folders; the rest stay as in the shared snapshot.
    Folders(Vec<String>),
}

/// A full look is due even when the cheap listing has not changed.
pub fn full_due(last_full: Option<i64>, now: i64) -> bool {
    last_full.is_none_or(|t| !(0..FULL_EVERY_SECONDS).contains(&now.saturating_sub(t)))
}

/// Reread a folder when its session fingerprint is new or different.
pub fn plan<F: PartialEq>(moved: &BTreeMap<String, F>, memory: &Memory<F>, now: i64) -> Look {
    if full_due(memory.last_full, now) {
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
pub fn remember<F: Clone>(memory: &Memory<F>, look: &Look, moved: &BTreeMap<String, F>, now: i64) -> Memory<F> {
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
    fn full_due_and_remember_table() {
        for (last, now, want) in [(None, 10, true), (Some(10), 9, true),
            (Some(10), 10, false), (Some(10), 310, true)] {
            assert_eq!(full_due(last, now), want);
        }
        let memory = Memory { last_full: Some(10), seen: moved(&[("a", 1)]) };
        let observed = moved(&[("b", 2)]);
        for (look, at) in [(Look::Full, 20), (Look::Folders(vec!["b".into()]), 10)] {
            assert_eq!(remember(&memory, &look, &observed, 20),
                Memory { last_full: Some(at), seen: observed.clone() });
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
