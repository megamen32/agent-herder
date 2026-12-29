//! The script that runs a block on its host at most once. The host itself keeps the outcome under the key of the block
//! (the id of the answer): the first run takes a lock directory and writes the output and the exit code beside it; any
//! later run of the same script only reads them, waiting a little while the block still runs. So herder may send the same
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

/// A key that is safe in a file name.
pub fn key(answer_id: &str) -> String {
    answer_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(80).collect()
}

fn quoted(text: &str) -> String {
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
        r#"d="$HOME/{DIR}"; k={key}; mkdir -p -m 700 "$d" && chmod 700 "$d" || exit 96
report() {{ c=$(cat "$d/$k.exit" 2>/dev/null || echo running); tail -c {TAIL_OUT} "$d/$k.out" 2>/dev/null; tail -c {TAIL_ERR} "$d/$k.err" >&2 2>/dev/null
printf '\n\037herder-run %s %s %s\n' "$c" "$(wc -c <"$d/$k.out" 2>/dev/null || echo 0)" "$(wc -c <"$d/$k.err" 2>/dev/null || echo 0)"; }}
if ! mkdir "$d/$k.lock" 2>/dev/null; then i=0; while [ ! -e "$d/$k.exit" ] && [ $i -lt {READ_WAIT} ]; do sleep 1; i=$((i+1)); done; report; exit 0; fi
find "$d" -maxdepth 1 -type f \( -name '*.out' -o -name '*.err' -o -name '*.exit' \) -mmin +10080 -delete
cd -- {folder} 2>"$d/$k.err" || {{ : >"$d/$k.out"; echo 97 >"$d/$k.exit"; report; exit 0; }}
(
{script}
) >"$d/$k.out" 2>"$d/$k.err" </dev/null; echo $? >"$d/$k.exit"
report"#,
    )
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
    #[cfg(unix)]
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
