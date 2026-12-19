//! Pure rules for `qodercli` process output: running-session detection from `pgrep -af` and the stdout size cap.
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};

/// TS `execFile` default `maxBuffer` (1 MiB). Qoder sync output above it fails, as it does in TS.
pub(crate) const MAX_QODER_OUTPUT: usize = 1024 * 1024;

/// Stdout cap of the shared CLI runner, kept for the Claude route and Codex callers.
pub(crate) const LEGACY_OUTPUT: usize = 64 * 1024;

static RUNNING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d+)\s+.*(?:--resume|--remote-control)\s+(\S+)").expect("static regex is valid")
});

/// Session id to pid for `qodercli` processes started with `--resume <id>` or `--remote-control <id>`.
pub(crate) fn running_from_pgrep(stdout: &str) -> HashMap<String, u32> {
    stdout
        .lines()
        .filter_map(|line| {
            let caps = RUNNING.captures(line)?;
            Some((caps[2].to_owned(), caps[1].parse().ok()?))
        })
        .collect()
}

/// Whether `len` bytes of stdout fit under `cap`.
pub(crate) fn within_cap(len: usize, cap: usize) -> bool {
    len <= cap
}

/// Bytes to read from stdout: one past the cap, so an oversized output is detectable.
pub(crate) fn read_limit(cap: usize) -> u64 {
    cap as u64 + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgrep_lines_map_resume_and_remote_control_ids_to_pids() {
        let cases = [
            (
                "1234 /usr/bin/qodercli -p hi --resume qs_abc --output-format json",
                vec![("qs_abc", 1234)],
            ),
            ("99 qodercli --remote-control qs_x", vec![("qs_x", 99)]),
            ("5 qodercli --version", vec![]),
            ("garbage line", vec![]),
            ("", vec![]),
            (
                "7 qodercli --resume qs_a\n8 qodercli --resume qs_a",
                vec![("qs_a", 8)],
            ),
        ];
        for (raw, want) in cases {
            let got: HashMap<String, u32> = want.iter().map(|(k, v)| (k.to_string(), *v)).collect();
            assert_eq!(running_from_pgrep(raw), got, "pgrep output {raw:?}");
        }
    }

    #[test]
    fn output_cap_allows_exactly_cap_bytes() {
        let cases = [
            (0, 10, true),
            (10, 10, true),
            (11, 10, false),
            (MAX_QODER_OUTPUT, MAX_QODER_OUTPUT, true),
        ];
        for (len, cap, want) in cases {
            assert_eq!(within_cap(len, cap), want, "len {len} cap {cap}");
        }
    }

    #[test]
    fn read_limit_is_one_past_cap() {
        assert_eq!(read_limit(LEGACY_OUTPUT), LEGACY_OUTPUT as u64 + 1);
        assert_eq!(read_limit(MAX_QODER_OUTPUT), MAX_QODER_OUTPUT as u64 + 1);
    }
}
