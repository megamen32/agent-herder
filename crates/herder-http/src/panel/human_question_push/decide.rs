//! Pure decision: which pending questions get a first-sighting time, which
//! sources take their one baseline, and which sources are silent. No store,
//! no clock, no network: the caller passes the read, the memory and `now`.
use std::collections::{BTreeMap, BTreeSet};

/// A source that has not answered this long is shown on the page.
pub(super) const SILENT_SECONDS: i64 = 15 * 60;

/// One look at all sources. `origin` is the source key of each row, the same
/// name as in `failed_sources` (for example `codex:server-100:codex-local`).
#[derive(Debug, Default, Clone)]
pub(super) struct Read {
    pub rows: Vec<(String, String)>,
    pub sources: BTreeSet<String>,
    pub failed: BTreeSet<String>,
}

/// What the store remembers between looks and restarts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Memory {
    /// Sources whose baseline is already taken.
    pub baselines: BTreeSet<String>,
    /// Failing source -> when it first failed.
    pub failing: BTreeMap<String, i64>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Decision {
    /// Question id -> first-sighting time. 0 means "already waiting when the
    /// baseline was taken": it never rings. The store keeps the first value.
    pub sightings: Vec<(String, i64)>,
    /// Sources that take their baseline now (once, kept for ever).
    pub baselines: BTreeSet<String>,
    /// The full new set of failing sources with their start time.
    pub failing: BTreeMap<String, i64>,
}

pub(super) fn decide(read: &Read, memory: &Memory, now: i64) -> Decision {
    let failed: BTreeSet<&String> = read.failed.iter().collect();
    let baselines: BTreeSet<String> = read
        .sources
        .iter()
        .filter(|s| !failed.contains(s) && !memory.baselines.contains(*s))
        .cloned()
        .collect();
    let sightings = read
        .rows
        .iter()
        .filter_map(|(id, origin)| {
            if memory.baselines.contains(origin) {
                Some((id.clone(), now))
            } else if baselines.contains(origin) {
                Some((id.clone(), 0))
            } else {
                // No baseline yet and the read was not complete: wait.
                None
            }
        })
        .collect();
    let failing = read
        .failed
        .iter()
        .map(|s| (s.clone(), memory.failing.get(s).copied().unwrap_or(now)))
        .collect();
    Decision { sightings, baselines, failing }
}

/// Sources silent for at least [`SILENT_SECONDS`], oldest first.
pub(super) fn silent(failing: &BTreeMap<String, i64>, now: i64) -> Vec<(String, i64)> {
    let mut rows: Vec<_> = failing
        .iter()
        .filter(|(_, since)| now.saturating_sub(**since) >= SILENT_SECONDS)
        .map(|(s, since)| (s.clone(), *since))
        .collect();
    rows.sort_by_key(|(s, since)| (*since, s.clone()));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }
    fn read(rows: &[(&str, &str)], sources: &[&str], failed: &[&str]) -> Read {
        Read {
            rows: rows.iter().map(|(i, o)| ((*i).to_owned(), (*o).to_owned())).collect(),
            sources: set(sources),
            failed: set(failed),
        }
    }
    fn memory(baselines: &[&str], failing: &[(&str, i64)]) -> Memory {
        Memory {
            baselines: set(baselines),
            failing: failing.iter().map(|(s, t)| ((*s).to_owned(), *t)).collect(),
        }
    }
    fn sightings(items: &[(&str, i64)]) -> Vec<(String, i64)> {
        items.iter().map(|(i, t)| ((*i).to_owned(), *t)).collect()
    }

    #[test]
    fn table() {
        const C: &str = "codex:h:codex-local";
        struct Case {
            name: &'static str,
            read: Read,
            memory: Memory,
            sightings: Vec<(String, i64)>,
            baselines: BTreeSet<String>,
            failing: Vec<(&'static str, i64)>,
        }
        let cases = [
            Case {
                name: "first complete read takes the baseline: what waits never rings",
                read: read(&[("goal:a", "goal"), ("workflow:r:q", "workflow")], &["goal", "workflow"], &[]),
                memory: memory(&[], &[]),
                sightings: sightings(&[("goal:a", 0), ("workflow:r:q", 0)]),
                baselines: set(&["goal", "workflow"]),
                failing: vec![],
            },
            Case {
                name: "a source that fails for ever does not hold up a new question of another",
                read: read(&[("goal:new", "goal")], &["goal", C], &[C]),
                memory: memory(&["goal"], &[(C, 10)]),
                sightings: sightings(&[("goal:new", 1000)]),
                baselines: set(&[]),
                failing: vec![(C, 10)],
            },
            Case {
                name: "after a restart the stored baseline stays: a question asked while down is new",
                read: read(&[("goal:old", "goal"), ("goal:while-down", "goal")], &["goal"], &[]),
                memory: memory(&["goal"], &[]),
                sightings: sightings(&[("goal:old", 1000), ("goal:while-down", 1000)]),
                baselines: set(&[]),
                failing: vec![],
            },
            Case {
                name: "a source answering for the first time later takes its own baseline then",
                read: read(&[("codex:x", C), ("goal:b", "goal")], &["goal", C], &[]),
                memory: memory(&["goal"], &[(C, 10)]),
                sightings: sightings(&[("codex:x", 0), ("goal:b", 1000)]),
                baselines: set(&[C]),
                failing: vec![],
            },
            Case {
                name: "partial rows of a source without baseline wait; with baseline they count",
                read: read(&[("codex:x", C), ("goal:b", "goal")], &["goal", C], &[C, "goal"]),
                memory: memory(&["goal"], &[]),
                sightings: sightings(&[("goal:b", 1000)]),
                baselines: set(&[]),
                failing: vec![(C, 1000), ("goal", 1000)],
            },
            Case {
                name: "a slow source (timed out) is failed and holds up only itself",
                read: read(&[("workflow:r:n", "workflow")], &["workflow", "opencode:h:i"], &["opencode:h:i"]),
                memory: memory(&["workflow", "opencode:h:i"], &[]),
                sightings: sightings(&[("workflow:r:n", 1000)]),
                baselines: set(&[]),
                failing: vec![("opencode:h:i", 1000)],
            },
        ];
        for case in cases {
            let decision = decide(&case.read, &case.memory, 1000);
            assert_eq!(decision.sightings, case.sightings, "{}", case.name);
            assert_eq!(decision.baselines, case.baselines, "{}", case.name);
            let failing: BTreeMap<_, _> = case.failing.iter().map(|(s, t)| ((*s).to_owned(), *t)).collect();
            assert_eq!(decision.failing, failing, "{}", case.name);
        }
    }

    #[test]
    fn silent_line_appears_after_fifteen_minutes_and_goes_away_on_answer() {
        const C: &str = "codex:h:codex-local";
        let mut mem = memory(&["goal"], &[]);
        let failing_read = read(&[], &["goal", C], &[C]);
        let mut steps = Vec::new();
        for now in [100, 100 + SILENT_SECONDS - 1, 100 + SILENT_SECONDS] {
            let d = decide(&failing_read, &mem, now);
            mem.failing = d.failing;
            mem.baselines.extend(d.baselines);
            steps.push(silent(&mem.failing, now));
        }
        assert_eq!(steps[0], vec![]);
        assert_eq!(steps[1], vec![]);
        assert_eq!(steps[2], vec![(C.to_owned(), 100)]);
        let d = decide(&read(&[], &["goal", C], &[]), &mem, 2000);
        assert!(d.failing.is_empty());
        assert_eq!(silent(&d.failing, 2000), vec![]);
    }
}
