//! The script that runs a block on its host at most once. The host itself keeps the outcome under the key of the block
//! (the id of the answer): the first run takes a lock directory and writes the output and the exit code beside it; any
//! later run of the same script only reads them, waiting a little while the block still runs. A block over its limit
//! (`LIMIT_S`) is stopped with its whole process group and ends with exit 124. So herder may send the same
//! script again after a lost answer or a restart, and the block never runs twice.

/// Where the host keeps the outcomes, under the home of the user that runs them.
pub const DIR: &str = ".cache/herder-run";
/// How many bytes of each stream come back; the whole output stays in the files.
pub const TAIL_OUT: usize = 20_000;
pub const TAIL_ERR: usize = 6_000;
/// How long a reading run waits for a block that still runs, in seconds; below the 25 s of one wait of herder.
const READ_WAIT: u32 = 20;
/// The last line of the output: the exit code (or `running`) and the sizes of both streams.
const TRAILER: &str = "\u{1f}herder-run ";
/// How long a block may run, in seconds: above the usual `sleep 900` of a CI wait, below the 30 minutes after which the
/// autopilot gives a silent chat up. Then the wrapper stops the process group of the block, and only it, with exit 124.
pub const LIMIT_S: u64 = 1_200;
/// The shell variable that sets another limit (`limited`); the stand uses it to make the limit short.
const LIMIT_VAR: &str = "herder_limit_s";
/// How long a stopped block has to end after TERM before it gets KILL, in seconds.
const KILL_AFTER: u32 = 5;
/// The plain line added to the stderr of a stopped block; `%s` is the limit, as `20 minutes`.
const STOPPED: &str = "herder stopped the block after %s: narrow the command, or put a long wait in shorter pieces.";

/// A key that is safe in a file name.
pub fn key(answer_id: &str) -> String {
    answer_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(80).collect()
}

pub(super) fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The path of the whole output of a block, as the model can read it on the host.
pub fn output_path(key: &str) -> String {
    format!("~/{DIR}/{key}.out")
}

/// The bash text sent to the host for the block `script` of the answer with `key`, to run in `folder`.
pub fn script(script: &str, folder: &str, key: &str) -> String {
    let (folder, key) = (quoted(folder), quoted(key));
    format!(
        r#"d="$HOME/{DIR}"; k={key}; l=${{{LIMIT_VAR}:-{LIMIT_S}}}; mkdir -p -m 700 "$d" && chmod 700 "$d" || exit 96
report() {{ c=$(cat "$d/$k.exit" 2>/dev/null || echo running); tail -c {TAIL_OUT} "$d/$k.out" 2>/dev/null; tail -c {TAIL_ERR} "$d/$k.err" >&2 2>/dev/null
printf '\n\037herder-run %s %s %s\n' "$c" "$(wc -c <"$d/$k.out" 2>/dev/null || echo 0)" "$(wc -c <"$d/$k.err" 2>/dev/null || echo 0)"; }}
if ! mkdir "$d/$k.lock" 2>/dev/null; then i=0; while [ ! -e "$d/$k.exit" ] && [ $i -lt {READ_WAIT} ]; do sleep 1; i=$((i+1)); done; report; exit 0; fi
find "$d" -maxdepth 1 -type f \( -name '*.out' -o -name '*.err' -o -name '*.exit' \) -mmin +10080 -delete
cd -- {folder} 2>"$d/$k.err" || {{ : >"$d/$k.out"; echo 97 >"$d/$k.exit"; report; exit 0; }}
exec 3>&2 2>/dev/null; set -m
(
{script}
) >"$d/$k.out" 2>"$d/$k.err" </dev/null 3>&- & p=$!
( sleep "$l"; : >"$d/$k.lock/stopped"; kill -TERM -- -$p; i=0
while kill -0 -- -$p && [ $i -lt {KILL_AFTER} ]; do sleep 1; i=$((i+1)); done; kill -KILL -- -$p ) </dev/null >/dev/null 2>&1 3>&- & w=$!
set +m; wait $p 2>/dev/null; c=$?
if [ -e "$d/$k.lock/stopped" ]; then wait $w; c=124; [ $((l % 60)) -eq 0 ] && t="$((l / 60)) minutes" || t="$l seconds"
printf '{STOPPED}\n' "$t" >>"$d/$k.err"; else kill -- -$w; wait $w 2>/dev/null; fi
exec 2>&3 3>&-; echo $c >"$d/$k.exit"
report"#,
    )
}

/// The script with the time limit of its block set to `limit_s` seconds instead of `LIMIT_S`.
pub fn limited(wrapped: &str, limit_s: u64) -> String {
    format!("{LIMIT_VAR}={limit_s}\n{wrapped}")
}

/// What a run of the script told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Told<'a> {
    /// None while the block still runs.
    pub exit: Option<i64>,
    pub stdout: &'a str,
    pub out_bytes: usize,
    pub err_bytes: usize,
}

/// The stdout of a run, read: its trailer, or nothing when the output has none (the host never got to it).
pub fn told(stdout: &str) -> Option<Told<'_>> {
    let (body, trailer) = stdout.trim_end_matches('\n').rsplit_once(TRAILER)?;
    let mut parts = trailer.split_whitespace();
    let exit = match parts.next()? {
        "running" => None,
        code => Some(code.parse().ok()?),
    };
    let out_bytes = parts.next()?.parse().ok()?;
    let err_bytes = parts.next()?.parse().ok()?;
    Some(Told { exit, stdout: body.trim_end_matches('\n'), out_bytes, err_bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_a_key_is_safe_in_a_file_name() {
        for (id, expected) in [("1a2b-3c", "1a2b-3c"), ("../../x y", "xy"), ("a/b\nc", "abc")] {
            assert_eq!(key(id), expected, "{id:?}");
        }
    }

    #[test]
    fn only_the_lock_owner_expires_old_output_and_preserves_the_block_umask() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(DIR);
        let run = |key| {
            let text = script("umask", "/", key);
            let result = std::process::Command::new("bash").env("HOME", home.path())
                .args(["-c", &format!("umask 022\n{text}")]).output().unwrap();
            assert!(result.status.success());
            assert_eq!(std::fs::read_to_string(dir.join(format!("{key}.out"))).unwrap(), "0022\n");
        };
        run("one");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        for name in ["old.out", "old.err", "old.exit", "keep.txt"] {
            std::fs::File::create(dir.join(name)).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        }
        run("one");
        assert!(dir.join("old.out").exists());
        run("two");
        for name in ["old.out", "old.err", "old.exit"] {
            assert!(!dir.join(name).exists());
        }
        assert!(dir.join("one.out").exists() && dir.join("keep.txt").exists());
    }

    #[test]
    fn the_script_runs_the_block_in_its_folder_once() {
        let text = script("echo 'hi'\ngit status", "/home/u/it's", "k1");
        assert!(text.contains("cd -- '/home/u/it'\\''s'"), "{text}");
        assert!(text.contains("(\necho 'hi'\ngit status\n) >\"$d/$k.out\""), "{text}");
        assert!(text.contains("if ! mkdir \"$d/$k.lock\""), "a second run only reads: {text}");
        assert!(text.contains(r"printf '\n\037herder-run %s"), "{text}");
    }

    #[test]
    fn table_a_limit_goes_in_front_and_leaves_the_script_as_it_is() {
        for (text, limit, expected) in [("a", 5, "herder_limit_s=5\na"), ("a\nb 'c'\n", 60, "herder_limit_s=60\na\nb 'c'\n")] {
            assert_eq!(limited(text, limit), expected);
        }
    }

    #[test]
    fn table_a_block_over_its_limit_is_stopped_with_its_group_and_read_again_never_run_again() {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let run = |block: &str, key: &str, limit: Option<u64>| {
            let text = script(block, work.to_str().unwrap(), key);
            let text = limit.map_or_else(|| text.clone(), |s| limited(&text, s));
            let started = std::time::Instant::now();
            let result = std::process::Command::new("bash").env("HOME", home.path()).args(["-c", &text]).output().unwrap();
            let stdout = String::from_utf8(result.stdout).unwrap();
            let told = told(&stdout).map(|t| (t.exit, t.stdout.to_owned()));
            (told, String::from_utf8(result.stderr).unwrap(), started.elapsed().as_secs())
        };
        let hang = "echo ran >>runs.txt; echo partial; sleep 300 & echo $! >child.txt; trap '' TERM; sleep 300";
        for (block, key, limit, exit, out, line, most_s) in [
            ("echo fast; exit 3", "fast", None, 3, "fast", None, 3),
            ("sleep 60 & echo left", "left behind", None, 0, "left", None, 3),
            ("echo partial; sleep 300", "plain", Some(1), 124, "partial", Some("after 1 seconds:"), 4),
            (hang, "deaf", Some(1), 124, "partial", Some("after 1 seconds:"), 9),
        ] {
            let (told, stderr, took) = run(block, key, limit);
            assert_eq!(told, Some((Some(exit), out.to_owned())), "{key}: {stderr}");
            assert_eq!(line.is_some_and(|l| stderr.contains(l)), line.is_some(), "{key}: {stderr}");
            assert!(!stderr.contains("Terminated") && !stderr.contains("Killed"), "{key}: no job noise: {stderr}");
            assert!(took <= most_s, "{key}: took {took} s");
        }
        let child = std::fs::read_to_string(work.join("child.txt")).unwrap();
        // A killed orphan stays as a zombie until the first process of the machine collects it, which is not ours to time.
        let stat = format!("/proc/{}/stat", child.trim());
        let alive = || std::fs::read_to_string(&stat).is_ok_and(|text| !text.rsplit(')').next().unwrap().trim_start().starts_with(['Z', 'X']));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while alive() && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        assert!(!alive(), "the whole group of the block is gone");
        let first = std::fs::read_to_string(work.join("runs.txt")).unwrap();
        let (again, stderr, _) = run(hang, "deaf", Some(1));
        assert_eq!(again, Some((Some(124), "partial".to_owned())), "a later run only reads the outcome");
        assert!(stderr.contains("herder stopped the block after 1 seconds"), "{stderr}");
        assert_eq!(std::fs::read_to_string(work.join("runs.txt")).unwrap(), first, "the block did not run again");
        let text = script("x", "/", "k");
        assert!(text.contains("l=${herder_limit_s:-1200};"), "20 minutes unless the stand sets another: {text}");
        assert!(text.contains("t=\"$((l / 60)) minutes\""), "a whole number of minutes is told in minutes: {text}");
    }

    #[test]
    fn table_the_trailer_tells_the_outcome() {
        for (stdout, expected) in [
            ("a\nb\n\n\u{1f}herder-run 0 4 0\n", Some((Some(0), "a\nb", 4, 0))),
            ("\n\u{1f}herder-run 2 0 12\n", Some((Some(2), "", 0, 12))),
            ("part\n\u{1f}herder-run running 5 0", Some((None, "part", 5, 0))),
            ("no trailer", None),
            ("\u{1f}herder-run x 1 1", None),
        ] {
            let got = told(stdout).map(|t| (t.exit, t.stdout, t.out_bytes, t.err_bytes));
            assert_eq!(got, expected, "{stdout:?}");
        }
    }
}
