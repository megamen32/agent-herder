//! The loop: snapshot, charge, remember, write a line now and then.

use crate::classify::{label, Facts, Label};
use crate::delta::{used_between, Snapshot};
use crate::record::Bucket;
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

/// A process keeps its facts until it runs another program.
type Known = HashMap<i32, (u64, String, Facts)>;

fn learn(host: &mut Host, known: &mut Known, now: &Snapshot) {
    known.retain(|pid, (start, comm, _)| now.get(pid).is_some_and(|p| p.start == *start && p.comm == *comm));
    for (pid, p) in now {
        if !known.contains_key(pid) {
            known.insert(*pid, (p.start, p.comm.clone(), host.facts(*pid, &p.comm, p.ppid)));
        }
    }
}

fn chain(known: &Known, now: &Snapshot, pid: i32) -> Vec<Facts> {
    let mut out = Vec::new();
    let mut at = pid;
    while let (Some((_, _, facts)), true) = (known.get(&at), out.len() < 32) {
        out.push(facts.clone());
        match now.get(&at) {
            Some(p) if p.ppid > 0 => at = p.ppid,
            _ => break,
        }
    }
    out
}

fn cores() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

pub fn run(store: &Store, tick: Option<Duration>, once: bool) -> std::io::Result<()> {
    let tick = tick.unwrap_or(TICK);
    let mut host = Host::default();
    let mut known = Known::new();
    let mut before = host.snapshot();
    learn(&mut host, &mut known, &before);
    let (mut at, mut busy) = (Instant::now(), host.busy_us());
    let mut bucket = Bucket::default();
    loop {
        std::thread::sleep(tick);
        let now = host.snapshot();
        learn(&mut host, &mut known, &now);
        let (at_now, busy_now) = (Instant::now(), host.busy_us());
        let used = used_between(&before, &now);
        let loads: Vec<(Label, _, u64)> = used
            .into_iter()
            .filter(|(pid, u)| u.cpu_us + u.read + u.written > 0 || now[pid].mem > 0)
            .filter_map(|(pid, u)| {
                let chain = chain(&known, &now, pid);
                (!chain.is_empty()).then(|| (label(&chain), u, now[&pid].mem))
            })
            .collect();
        let busy_s = busy.zip(busy_now).map(|(a, b)| b.saturating_sub(a) as f64 / 1e6);
        bucket.add((at_now - at).as_secs_f64(), busy_s, loads);
        (before, at, busy) = (now, at_now, busy_now);
        if bucket.secs() >= LINE_SECS || once {
            let record = std::mem::take(&mut bucket).finish(now_ms(), cores());
            if once {
                println!("{}", serde_json::to_string(&record)?);
                return Ok(());
            }
            // A full disk must not stop the watch: the next line may fit again.
            if let Err(e) = store.append(&record).and_then(|()| store.forget_older_than(KEEP_DAYS)) {
                eprintln!("loadwatch: не записал замер: {e}");
            }
        }
    }
}
