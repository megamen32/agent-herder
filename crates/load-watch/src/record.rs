//! What is kept on disk: one line per few minutes, and sums over a window. Pure.

use crate::classify::Label;
use crate::delta::Used;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub who: String,
    pub what: String,
    pub cpu_s: f64,
    pub read: u64,
    pub written: u64,
    /// Average over the record.
    pub mem: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub end_ms: i64,
    pub secs: f64,
    pub cores: u32,
    /// Busy CPU of the whole machine, if known: shows how much was not attributed.
    pub busy_s: Option<f64>,
    pub rows: Vec<Row>,
}

/// Sums ticks in memory until the next line is written.
#[derive(Debug, Default)]
pub struct Bucket {
    secs: f64,
    busy_s: Option<f64>,
    sums: BTreeMap<Label, (Used, f64)>,
}

impl Bucket {
    pub fn secs(&self) -> f64 {
        self.secs
    }

    pub fn add(&mut self, secs: f64, busy_s: Option<f64>, loads: impl IntoIterator<Item = (Label, Used, u64)>) {
        self.secs += secs;
        if let Some(busy) = busy_s {
            *self.busy_s.get_or_insert(0.0) += busy;
        }
        for (label, used, mem) in loads {
            let (sum, mem_secs) = self.sums.entry(label).or_default();
            sum.cpu_us += used.cpu_us;
            sum.read += used.read;
            sum.written += used.written;
            *mem_secs += mem as f64 * secs;
        }
    }

    /// Loads too small to matter alone are kept as one row per owner.
    pub fn finish(self, end_ms: i64, cores: u32) -> Record {
        let secs = self.secs.max(1.0);
        let mut rows: BTreeMap<(String, String), Row> = BTreeMap::new();
        for (label, (used, mem_secs)) in self.sums {
            let cpu_s = used.cpu_us as f64 / 1e6;
            let mem = (mem_secs / secs) as u64;
            let matters = cpu_s >= secs * 0.01 || used.read + used.written >= 10 << 20 || mem >= 200 << 20;
            let what = if matters { label.what } else { "прочее".to_string() };
            let row = rows.entry((label.who.clone(), what.clone())).or_insert(Row {
                who: label.who,
                what,
                cpu_s: 0.0,
                read: 0,
                written: 0,
                mem: 0,
            });
            row.cpu_s += cpu_s;
            row.read += used.read;
            row.written += used.written;
            row.mem += mem;
        }
        let round = |x: f64| (x * 100.0).round() / 100.0;
        let rows = rows
            .into_values()
            .map(|r| Row { cpu_s: round(r.cpu_s), ..r })
            .filter(|r| r.what != "прочее" || r.cpu_s >= 0.1 || r.read + r.written >= 1 << 20 || r.mem >= 50 << 20)
            .collect();
        Record { end_ms, secs: round(self.secs), cores, busy_s: self.busy_s.map(round), rows }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(who: &str, what: &str) -> Label {
        Label { who: who.into(), what: what.into() }
    }

    #[test]
    fn ticks_add_up_and_memory_is_averaged_over_time() {
        let mut b = Bucket::default();
        let used = Used { cpu_us: 30_000_000, read: 0, written: 5 << 20 };
        b.add(60.0, Some(40.0), vec![(l("a", "x"), used, 1 << 30)]);
        b.add(60.0, Some(50.0), vec![(l("a", "x"), used, 3 << 30)]);
        let r = b.finish(7, 8);
        assert_eq!((r.secs, r.busy_s, r.cores, r.end_ms), (120.0, Some(90.0), 8, 7));
        let want = Row { who: "a".into(), what: "x".into(), cpu_s: 60.0, read: 0, written: 10 << 20, mem: 2 << 30 };
        assert_eq!(r.rows, vec![want]);
    }

    #[test]
    fn many_small_loads_of_one_owner_are_kept_as_one_row_not_lost() {
        let mut b = Bucket::default();
        let used = Used { cpu_us: 200_000, read: 0, written: 0 };
        b.add(60.0, None, (0..5).map(|i| (l("a", &format!("job{i}")), used, 0)));
        b.add(0.0, None, vec![(l("idle", "x"), Used::default(), 1 << 20)]);
        let r = b.finish(0, 1);
        assert_eq!(r.rows.len(), 1);
        assert_eq!((r.rows[0].what.as_str(), r.rows[0].cpu_s), ("прочее", 1.0));
    }
}
