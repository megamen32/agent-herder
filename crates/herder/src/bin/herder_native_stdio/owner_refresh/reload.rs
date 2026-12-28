//! Pure: what the watch keeps from a reload of the list. A profile that could not be read keeps
//! the facts it had, is read again after a while, and is named in the status document.
use super::{merge, plan::Wanted};
use std::path::{Path, PathBuf};

/// Instance, wanted facts and profile path of one served profile.
pub type Entry = (String, Wanted, PathBuf);

/// When a profile whose gate was busy is read again. A gate is held for one short write.
pub const BUSY_RETRY_MS: u64 = 5_000;
/// When a profile that could not be used is read again. An edit of it is noticed at once.
pub const FAILED_RETRY_MS: u64 = 60_000;

/// Why a listed profile was not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    Busy,
    Failed(String),
}

impl Unread {
    pub fn reason(&self) -> &str {
        match self {
            Self::Busy => "profile gate is busy",
            Self::Failed(reason) => reason,
        }
    }
}

/// Pure: when the list is read again although no file changed. None when every profile was read.
pub fn retry_at(unread: &[(PathBuf, Unread)], now_ms: u64) -> Option<u64> {
    unread
        .iter()
        .map(|(_, why)| match why {
            Unread::Busy => BUSY_RETRY_MS,
            Unread::Failed(_) => FAILED_RETRY_MS,
        })
        .min()
        .map(|wait| now_ms.saturating_add(wait))
}

/// Pure: the wanted profiles, with the arguments first and listed ones replacing or following.
pub fn effective(base: &[Entry], listed: &[Entry]) -> Vec<Entry> {
    let pair = |(name, want, path): &Entry| (name.clone(), (want.clone(), path.clone()));
    merge::effective(base.iter().map(pair).collect(), listed.iter().map(pair).collect())
        .into_iter()
        .map(|(name, (want, path))| (name, want, path))
        .collect()
}

/// Pure: the listed facts after a reload. A path that did not open keeps the facts it had, so a
/// busy gate cannot make a running owner look removed (and its runner reverted).
pub fn carried(paths: &[PathBuf], opened: &[Entry], previous: &[Entry]) -> Vec<Entry> {
    let of = |entries: &[Entry], path: &Path| entries.iter().find(|(_, _, p)| p == path).cloned();
    paths
        .iter()
        .filter_map(|path| of(opened, path).or_else(|| of(previous, path)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(instance: &str, path: &str, fingerprint: &str) -> Entry {
        (
            instance.to_owned(),
            Wanted {
                instance: instance.to_owned(),
                principal: "p".into(),
                fingerprint: fingerprint.into(),
                launch: None,
                needs_claim: false,
            },
            PathBuf::from(path),
        )
    }

    fn facts(entries: Vec<Entry>) -> Vec<(String, String)> {
        entries.into_iter().map(|(instance, want, _)| (instance, want.fingerprint)).collect()
    }

    #[test]
    fn unopened_paths_keep_their_previous_facts() {
        let previous = [entry("a", "/l/a.json", "old"), entry("b", "/l/b.json", "old-b")];
        let a = [PathBuf::from("/l/a.json")];
        let cases: [(&str, &[PathBuf], Vec<Entry>, Vec<(String, String)>); 4] = [
            ("opened: the new facts", &a, vec![entry("a", "/l/a.json", "new")], vec![("a".into(), "new".into())]),
            ("not opened: the old facts", &a, vec![], vec![("a".into(), "old".into())]),
            ("gone from the list: nothing", &[], vec![], vec![]),
            ("never read before: nothing", &[PathBuf::from("/l/z.json")], vec![], vec![]),
        ];
        for (name, paths, opened, want) in cases {
            assert_eq!(facts(carried(paths, &opened, &previous)), want, "{name}");
        }
    }

    // The first pass after a start knows what the process started with. A gate that is busy at
    // that moment must not turn the listed runner back into the one from the arguments.
    #[test]
    fn a_busy_gate_on_the_first_pass_keeps_the_listed_profile() {
        let base = [entry("a", "/args/a.json", "from-arguments")];
        let started = effective(&base, &[entry("a", "/l/a.json", "from-list")]);
        let listed = carried(&[PathBuf::from("/l/a.json")], &[], &started);
        assert_eq!(facts(effective(&base, &listed)), [("a".to_owned(), "from-list".to_owned())]);
    }

    #[test]
    fn unread_profiles_are_read_again_and_the_soonest_wins() {
        let row = |why: Unread| (PathBuf::from("/l/a.json"), why);
        let failed = || Unread::Failed("denied".into());
        for (unread, want) in [
            (vec![], None),
            (vec![row(Unread::Busy)], Some(100 + BUSY_RETRY_MS)),
            (vec![row(failed())], Some(100 + FAILED_RETRY_MS)),
            (vec![row(failed()), row(Unread::Busy)], Some(100 + BUSY_RETRY_MS)),
        ] {
            assert_eq!(retry_at(&unread, 100), want, "{unread:?}");
        }
    }
}
