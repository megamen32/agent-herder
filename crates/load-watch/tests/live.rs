//! The real program on the real machine: a process that burns CPU and writes to
//! disk must be found, also when it ends before the second snapshot.
#![cfg(target_os = "linux")]

use std::process::Command;

fn row(record: &serde_json::Value, what: &str) -> Option<(f64, u64)> {
    let row = record["rows"].as_array()?.iter().find(|r| r["what"].as_str().is_some_and(|w| w.contains(what)))?;
    Some((row["cpu_s"].as_f64()?, row["written"].as_u64()?))
}

#[test]
fn a_burner_is_found_with_its_cpu_and_its_writes() {
    let dir = std::env::temp_dir().join(format!("loadwatch-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The script burns by itself for 3 s; its short-lived child writes 64 MB.
    let script = dir.join("burner.sh");
    let body = "sleep 1; dd if=/dev/zero of=$1/x bs=1M count=64 conv=fsync 2>/dev/null\n\
                end=$((SECONDS+3)); while [ $SECONDS -lt $end ]; do :; done; sleep 30\n";
    std::fs::write(&script, body).unwrap();
    let mut burner = Command::new("bash").arg(&script).arg(&dir).spawn().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_loadwatch")).arg("sample").output().unwrap();
    burner.kill().unwrap();
    burner.wait().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let record: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // Under `cargo test` the burner is a part of the tests of this project.
    let (cpu_s, written) = row(&record, "cargo · ").unwrap_or_else(|| panic!("{record}"));
    assert!((1.5..5.0).contains(&cpu_s), "{cpu_s}");
    assert!((60 << 20..80 << 20).contains(&written), "{written}");
}
