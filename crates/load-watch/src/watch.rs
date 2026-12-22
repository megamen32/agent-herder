//! The loop: snapshot, charge, remember, write a line now and then.

use crate::classify::{label, Facts, Label};
use crate::delta::{used_between, Snapshot};
use crate::record::{Bucket, Record};
use crate::store::{now_ms, Store};
#[cfg(target_os = "linux")]
use crate::linux::Host;
#[cfg(target_os = "macos")]
use crate::macos::Host;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_secs(60);
const LINE_SECS: f64 = 300.0;
const KEEP_DAYS: i64 = 14;

struct Known {
    start: u64,
    comm: String,
    facts: Facts,
}

/// Processes to inspect again: new ones, and those that now run another program. Pure.
fn unknown<'a>(known: impl Fn(i32) -> Option<(u64, &'a str)>, now: &Snapshot) -> Vec<i32> {
    now.iter().filter(|(pid, p)| known(**pid) != Some((p.start, p.comm.as_str()))).map(|(pid, _)| *pid).collect()
}

fn learn(host: &mut Host, known: &mut HashMap<i32, Known>, now: &Snapshot) {
    known.retain(|pid, _| now.contains_key(pid));
    for pid in unknown(|pid| known.get(&pid).map(|k| (k.start, k.comm.as_str())), now) {
        let p = &now[&pid];
        known.insert(pid, Known { start: p.start, comm: p.comm.clone(), facts: host.facts(pid, &p.comm, p.ppid) });
    }
}

fn chain(known: &HashMap<i32, Known>, now: &Snapshot, pid: i32) -> Vec<Facts> {
    let mut out = Vec::new();
    let mut at = pid;
    while let (Some(Known { facts, .. }), true) = (known.get(&at), out.len() < 32) {
        out.push(facts.clone());
        match now.get(&at) {
            Some(p) if p.ppid > 0 => at = p.ppid,
            _ => break,
        }
    }
    out
}

/// CPUs of the machine. The allowance of this service is far smaller.
fn cores() -> u32 {
    // SAFETY: sysconf has no preconditions.
    unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as u32
}

struct Meter {
    host: Host,
    known: HashMap<i32, Known>,
    before: Snapshot,
    at: Instant,
    busy: Option<u64>,
    bucket: Bucket,
}

impl Meter {
    fn start() -> Self {
        let mut host = Host::default();
        let mut known = HashMap::new();
        let before = host.snapshot();
        learn(&mut host, &mut known, &before);
        let (at, busy) = (Instant::now(), host.busy_us());
        Meter { host, known, before, at, busy, bucket: Bucket::default() }
    }

    fn tick(&mut self) {
        let now = self.host.snapshot();
        learn(&mut self.host, &mut self.known, &now);
        let (at, busy) = (Instant::now(), self.host.busy_us());
        let loads: Vec<(Label, _, u64)> = used_between(&self.before, &now)
            .into_iter()
            .filter_map(|(pid, used)| {
                let chain = chain(&self.known, &now, pid);
                (!chain.is_empty()).then(|| (label(&chain), used, now[&pid].mem))
            })
            .collect();
        let busy_s = self.busy.zip(busy).map(|(a, b)| b.saturating_sub(a) as f64 / 1e6);
        self.bucket.add((at - self.at).as_secs_f64(), busy_s, loads);
        (self.before, self.at, self.busy) = (now, at, busy);
    }

    fn record(&mut self) -> Record {
        std::mem::take(&mut self.bucket).finish(now_ms(), cores())
    }
}

/// One record of what happened while `wait` ran.
pub fn sample(wait: impl FnOnce()) -> Record {
    let mut meter = Meter::start();
    wait();
    meter.tick();
    meter.record()
}

pub fn run(store: &Store) -> ! {
    let mut meter = Meter::start();
    loop {
        std::thread::sleep(TICK);
        meter.tick();
        if meter.bucket.secs() >= LINE_SECS {
            // A full disk must not stop the watch: the next line may fit again.
            if let Err(e) = store.append(&meter.record()).and_then(|()| store.forget_older_than(KEEP_DAYS)) {
                eprintln!("loadwatch: не записал замер: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delta::Proc;

    #[test]
    fn only_new_and_changed_processes_are_inspected_again() {
        let p = |start, comm: &str| Proc { start, comm: comm.into(), ..Proc::default() };
        let now: Snapshot = [(1, p(5, "same")), (2, p(6, "reused")), (3, p(7, "after-exec")), (4, p(8, "new"))].into();
        let known = |pid| match pid {
            1 => Some((5, "same")),
            2 => Some((1, "reused")),
            3 => Some((7, "bash")),
            _ => None,
        };
        let mut again = unknown(known, &now);
        again.sort();
        assert_eq!(again, vec![2, 3, 4]);
    }
}
