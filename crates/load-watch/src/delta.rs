//! What each process used between two snapshots. Pure.
//!
//! A parent's counters absorb those of a child it has waited for. That keeps the
//! work of processes too short for any snapshot, but the part of a child that was
//! already charged while it lived must not be charged to the parent again.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Disk {
    pub read: u64,
    pub written: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proc {
    pub ppid: i32,
    /// Tells apart two processes that had the same pid.
    pub start: u64,
    pub cpu_us: u64,
    /// CPU of children already waited for.
    pub kids_cpu_us: u64,
    /// Includes children already waited for. `None`: the kernel refused to say.
    pub disk: Option<Disk>,
    pub mem: u64,
    pub comm: String,
}

pub type Snapshot = HashMap<i32, Proc>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Used {
    pub cpu_us: u64,
    pub read: u64,
    pub written: u64,
}

fn alive<'a>(snapshot: &'a Snapshot, pid: i32, start: u64) -> Option<&'a Proc> {
    snapshot.get(&pid).filter(|p| p.start == start)
}

/// The closest ancestor of a vanished process that is still running: it is the
/// one whose counters may have absorbed the process.
fn surviving_ancestor(prev: &Snapshot, cur: &Snapshot, pid: i32) -> Option<i32> {
    let mut at = prev.get(&pid)?.ppid;
    for _ in 0..64 {
        let parent = prev.get(&at)?;
        if alive(cur, at, parent.start).is_some() {
            return Some(at);
        }
        at = parent.ppid;
    }
    None
}

pub fn used_between(prev: &Snapshot, cur: &Snapshot) -> HashMap<i32, Used> {
    let mut already_charged: HashMap<i32, Used> = HashMap::new();
    for (pid, gone) in prev {
        if alive(cur, *pid, gone.start).is_some() {
            continue;
        }
        if let Some(ancestor) = surviving_ancestor(prev, cur, *pid) {
            let disk = gone.disk.unwrap_or_default();
            let sum = already_charged.entry(ancestor).or_default();
            sum.cpu_us += gone.cpu_us + gone.kids_cpu_us;
            sum.read += disk.read;
            sum.written += disk.written;
        }
    }
    cur.iter()
        .map(|(pid, now)| {
            let before = alive(prev, *pid, now.start);
            let absorbed = already_charged.get(pid).copied().unwrap_or_default();
            let own = now.cpu_us.saturating_sub(before.map_or(0, |b| b.cpu_us));
            let kids = now
                .kids_cpu_us
                .saturating_sub(before.map_or(0, |b| b.kids_cpu_us))
                .saturating_sub(absorbed.cpu_us);
            let base = match before {
                None => Some(Disk::default()),
                Some(b) => b.disk,
            };
            let (read, written) = match (base, now.disk) {
                (Some(b), Some(n)) => (
                    n.read.saturating_sub(b.read).saturating_sub(absorbed.read),
                    n.written.saturating_sub(b.written).saturating_sub(absorbed.written),
                ),
                _ => (0, 0),
            };
            (*pid, Used { cpu_us: own + kids, read, written })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(ppid: i32, start: u64, cpu: u64, kids: u64, written: u64) -> Proc {
        Proc {
            ppid,
            start,
            cpu_us: cpu,
            kids_cpu_us: kids,
            disk: Some(Disk { read: 0, written }),
            ..Proc::default()
        }
    }

    fn snap(rows: Vec<(i32, Proc)>) -> Snapshot {
        rows.into_iter().collect()
    }

    #[test]
    fn a_running_process_is_charged_the_difference_and_a_new_one_everything() {
        let prev = snap(vec![(10, p(1, 5, 100, 0, 1000))]);
        let cur = snap(vec![(10, p(1, 5, 130, 0, 1500)), (11, p(10, 9, 7, 0, 20))]);
        let used = used_between(&prev, &cur);
        assert_eq!(used[&10], Used { cpu_us: 30, read: 0, written: 500 });
        assert_eq!(used[&11], Used { cpu_us: 7, read: 0, written: 20 });
    }

    #[test]
    fn a_reused_pid_is_a_new_process() {
        let prev = snap(vec![(10, p(1, 5, 1000, 0, 1000))]);
        let cur = snap(vec![(10, p(1, 6, 3, 0, 4))]);
        assert_eq!(used_between(&prev, &cur)[&10], Used { cpu_us: 3, read: 0, written: 4 });
    }

    #[test]
    fn a_finished_child_is_not_charged_to_its_parent_twice() {
        // 900 of the child's CPU was charged while it lived; it used 50 more before it ended.
        let prev = snap(vec![(10, p(1, 5, 10, 0, 0)), (11, p(10, 6, 900, 0, 7000))]);
        let cur = snap(vec![(10, p(1, 5, 10, 950, 7100))]);
        assert_eq!(used_between(&prev, &cur)[&10], Used { cpu_us: 50, read: 0, written: 100 });
    }

    #[test]
    fn a_child_too_short_for_any_snapshot_is_charged_to_its_parent() {
        let prev = snap(vec![(10, p(1, 5, 10, 0, 0))]);
        let cur = snap(vec![(10, p(1, 5, 12, 400, 64))]);
        assert_eq!(used_between(&prev, &cur)[&10], Used { cpu_us: 402, read: 0, written: 64 });
    }

    #[test]
    fn a_whole_finished_branch_is_settled_with_the_surviving_grandparent() {
        let prev = snap(vec![
            (10, p(1, 5, 0, 0, 0)),
            (11, p(10, 6, 20, 0, 30)),
            (12, p(11, 7, 300, 0, 400)),
        ]);
        let cur = snap(vec![(10, p(1, 5, 0, 325, 435))]);
        assert_eq!(used_between(&prev, &cur)[&10], Used { cpu_us: 5, read: 0, written: 5 });
    }

    #[test]
    fn a_child_nobody_waited_for_does_not_hide_the_own_cpu_of_the_parent() {
        let prev = snap(vec![(10, p(1, 5, 10, 0, 0)), (11, p(10, 6, 9000, 0, 0))]);
        let cur = snap(vec![(10, p(1, 5, 60, 0, 0))]);
        assert_eq!(used_between(&prev, &cur)[&10].cpu_us, 50);
    }

    #[test]
    fn disk_counters_that_just_became_readable_are_not_a_burst() {
        let mut before = p(1, 5, 0, 0, 0);
        before.disk = None;
        let cur = snap(vec![(10, p(1, 5, 0, 0, 1 << 40))]);
        assert_eq!(used_between(&snap(vec![(10, before)]), &cur)[&10].written, 0);
    }
}
