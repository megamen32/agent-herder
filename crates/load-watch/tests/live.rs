//! The real program on the real machine: a process that burns CPU and writes to
//! disk must be found with the right numbers, though it is gone by the second snapshot.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

const BURNER: &str = "dd if=/dev/zero of=$1/x bs=1M count=64 conv=fsync 2>/dev/null
for ((i = 0; i < 400000; i++)); do :; done
awk '{print ($14 + $15) / 100}' /proc/$$/stat";

#[test]
fn a_burner_is_found_with_its_cpu_and_its_writes() {
    let dir = std::env::temp_dir().join(format!("loadwatch-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut watch = Command::new(env!("CARGO_BIN_EXE_loadwatch"))
        .args(["sample", "--until-eof"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(watch.stderr.take().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");

    let burner = Command::new("bash").args(["-c", BURNER, "burner"]).arg(&dir).output().unwrap();
    drop(watch.stdin.take());
    let out = watch.wait_with_output().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let burnt: f64 = String::from_utf8(burner.stdout).unwrap().trim().parse().unwrap();
    let record: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // Under `cargo test` the burner is a part of the tests of this project.
    let mine = record["rows"].as_array().unwrap().iter().filter(|r| r["what"].as_str().unwrap().contains("cargo · "));
    let (cpu_s, written) = mine.fold((0.0, 0), |(c, w), r| (c + r["cpu_s"].as_f64().unwrap(), w + r["written"].as_u64().unwrap()));
    // The sampler itself and `dd` add a little to the loop.
    assert!(burnt > 0.2 && cpu_s >= burnt * 0.9 && cpu_s < burnt + 1.5, "{burnt} {record}");
    assert!((60 << 20..80 << 20).contains(&written), "{record}");
}
