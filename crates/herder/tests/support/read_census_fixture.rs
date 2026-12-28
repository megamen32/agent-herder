//! Run a synthetic native-read fixture in its own test process, so the
//! process-wide census cannot be polluted by unrelated concurrent tests.
use std::{collections::BTreeMap, io::{BufRead, BufReader, Read, Write}, process::{Command, Stdio}, sync::mpsc, time::Duration};

const CHILD: &str = "HERDER_READ_CENSUS_FIXTURE_CHILD";
const END: &str = "read-census-fixture-end";
const EXPECTED: &str = "read-census-fixture-expected ";

/// Returns true in the parent after verifying the isolated fixture's census.
/// The child executes the same actual fixture, then calls finish().
pub fn parent(module: &str, test: &str) -> bool {
    let module = module.split_once("::").expect("test module").1;
    let name = format!("{module}::{test}");
    if std::env::var(CHILD).ok().as_deref() == Some(name.as_str()) { return false; }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD, &name)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut lines = Vec::new();
        let mut stream = BufReader::new(stderr).lines();
        while let Some(line) = stream.next() {
            let line = line.unwrap();
            let end = line == END;
            lines.push(line);
            if end {
                let _ = tx.send(std::mem::take(&mut lines));
                // Keep draining after the ACK so a late diagnostic cannot
                // hit a closed stderr pipe during child teardown.
                for _ in stream {}
                return;
            }
        }
        let _ = tx.send(lines);
    });
    let lines = match rx.recv_timeout(Duration::from_secs(90)) {
        Ok(lines) => lines,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            panic!("isolated census fixture did not finish: {name}: {error}");
        }
    };
    let ended = lines.last().is_some_and(|line| line == END);
    if ended {
        child.stdin.take().unwrap().write_all(b"1").unwrap();
    }
    let status = child.wait().unwrap();
    let _ = reader.join();
    assert!(status.success() && ended, "fixture {name} did not reach census assertion: {lines:?}");
    let mut actual = BTreeMap::<String, u32>::new();
    let mut expected = BTreeMap::<String, u32>::new();
    for line in &lines {
        let target = if line.starts_with("reads: ") { &mut actual }
            else if line.starts_with(EXPECTED) { &mut expected }
            else { continue };
        for token in line.split_whitespace() {
            if let Some((origin, count)) = token.split_once('=')
                && let Ok(count) = count.parse::<u32>() {
                *target.entry(origin.into()).or_default() += count;
            }
        }
    }
    assert!(!expected.is_empty(), "fixture {name} supplied no oracle");
    for (origin, count) in expected {
        assert_eq!(actual.get(&origin).copied().unwrap_or(0), count,
            "fixture {name}: census origin {origin}, native attempted reads={count}; {actual:?}");
    }
    true
}

/// Flush the current minute using the existing public census boundary. The
/// queued sentinel comes AFTER any earlier minute lines; the parent sends an
/// ACK only after reading it, avoiding wall-minute races or arbitrary sleeps.
pub fn finish(expected: &[(&str, usize)]) {
    if let Some(line) = herder::application::read_census::record("fixture:end", u64::MAX) {
        eprintln!("{line}");
    }
    let expected: Vec<_> = expected.iter().map(|(origin, count)| format!("{origin}={count}")).collect();
    eprintln!("{EXPECTED}{}", expected.join(" "));
    herder::application::log_queue::line(END);
    std::io::stdin().read_exact(&mut [0]).unwrap();
}
