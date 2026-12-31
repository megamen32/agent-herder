//! Black-box checks of the actual arch-guard executable against tiny,
//! isolated Git histories. No repository configuration or CI is modified.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "arch-guard-boundary-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("fictional directory: {error}"),
            }
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Fictional Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_lines(path: &Path, count: usize, label: &str) {
    fs::write(
        path,
        (0..count)
            .map(|i| format!("// {label} {i}\n"))
            .collect::<String>(),
    )
    .unwrap();
}

fn guard(base: Option<usize>, head: usize) -> Output {
    let fixture = Fixture::new();
    let dir = &fixture.0;
    git(dir, &["init", "-q"]);
    fs::create_dir_all(dir.join("scripts/arch-guard")).unwrap();
    fs::write(dir.join("scripts/arch-guard/allowlist.txt"), "").unwrap();
    fs::create_dir_all(dir.join("other")).unwrap();
    let file = dir.join("other/fixture.rs");
    if let Some(base) = base {
        write_lines(&file, base, "old");
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "fixture baseline"]);
    git(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    write_lines(&file, head, "new");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "fixture candidate"]);
    Command::new(env!("CARGO_BIN_EXE_arch-guard"))
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap()
}

fn expect(base: Option<usize>, head: usize, allowed: bool) {
    let output = guard(base, head);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.success(),
        allowed,
        "{base:?} -> {head}: {diagnostics}"
    );
    if !allowed {
        assert!(diagnostics.contains("other/fixture.rs"), "{diagnostics}");
        assert!(
            diagnostics.contains("architecture policy violated"),
            "{diagnostics}"
        );
    }
}

#[test]
fn accepts_new_or_modified_file_at_limit() {
    expect(None, 800, true);
    expect(Some(799), 800, true);
}
#[test]
fn rejects_growth_crossing_hard_limit() {
    expect(Some(800), 801, false);
    expect(Some(799), 801, false);
}
#[test]
fn refuses_growth_of_oversized_and_new_oversized_files() {
    expect(Some(801), 802, false);
    expect(None, 801, false);
}
#[test]
fn allows_oversized_legacy_file_to_stay_or_shrink() {
    expect(Some(801), 801, true);
    expect(Some(802), 801, true);
}
