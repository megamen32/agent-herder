//! The sign-in against a fake `claude` that prints a link and reads a code,
//! in a unique temporary home. No real account is touched.
use super::*;
use std::{os::unix::fs::PermissionsExt, time::Duration};

const GOOD: &str = "fake-good#code-7f3a";
const SECRET: &str = "fake-secret-token-91c2";

/// Behaves like `claude auth login --claudeai`: prints the link, asks for the
/// code, writes credentials for the right one and refuses any other.
fn fake_cli(root: &Path) -> PathBuf {
    let cli = root.join("claude");
    let script = format!(
        "#!/bin/sh\n\
         [ \"$*\" = \"auth login --claudeai\" ] || exit 9\n\
         echo $$ > \"$CLAUDE_CONFIG_DIR/pid\"\n\
         echo 'Opening browser to sign in'\n\
         echo \"If the browser didn't open, visit:\"\n\
         printf '\\033[1mhttps://claude.ai/oauth/authorize?code=true&state=fake\\033[0m\\n'\n\
         printf 'Paste code here if prompted > '\n\
         read code\n\
         if [ \"$code\" = '{GOOD}' ]; then\n\
           printf '{{\"claudeAiOauth\":{{\"accessToken\":\"{SECRET}\",\"refreshToken\":\"{SECRET}\",\"expiresAt\":1,\"refreshTokenExpiresAt\":99999999999999}}}}' > \"$CLAUDE_CONFIG_DIR/.credentials.json\"\n\
           echo 'Login successful.'\n\
           exit 0\n\
         fi\n\
         echo 'OAuth error: Invalid code'\n\
         exit 1\n"
    );
    let source = root.join("claude.source");
    std::fs::write(&source, script).unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Copied, not renamed: a file still open for writing cannot be executed.
    std::fs::copy(&source, &cli).unwrap();
    std::fs::remove_file(source).unwrap();
    cli
}

fn profile(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn settings(cli: PathBuf, total: Duration) -> Settings {
    Settings { cli, total, after_code: Duration::from_secs(10) }
}

async fn until(signins: &Signins, dir: &Path, want: impl Fn(&Phase) -> bool) -> Phase {
    for _ in 0..200 {
        if let Some(phase) = signins.phase(dir).filter(|phase| want(phase)) {
            return phase;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("phase never came; last {:?}", signins.phase(dir));
}

fn waiting(phase: &Phase) -> bool {
    matches!(phase, Phase::WaitingForCode { .. })
}

fn done(phase: &Phase) -> bool {
    matches!(phase, Phase::Done { .. })
}

fn alive(dir: &Path) -> bool {
    let pid = std::fs::read_to_string(dir.join("pid")).unwrap();
    std::process::Command::new("kill").args(["-0", pid.trim()]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

async fn gone(dir: &Path) -> bool {
    for _ in 0..60 {
        if !alive(dir) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Nothing the page or a log could get carries the code or the token.
fn assert_no_secret(seen: &str) {
    assert!(!seen.contains(GOOD) && !seen.contains(SECRET) && !seen.contains("fake-good"), "secret leaked: {seen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_link_is_shown_and_the_right_code_signs_in() {
    let home = tempfile::tempdir().unwrap();
    let dir = profile(home.path(), ".claude-one");
    let signins = Signins::new(settings(fake_cli(home.path()), Duration::from_secs(30)));
    assert_eq!(read_standing(&dir, 5), Standing::NeedsSignIn { ended_by_time: false });

    signins.start(&dir).unwrap();
    assert_eq!(signins.start(&dir), Err(StartError::Busy), "one sign-in per profile at a time");
    let phase = until(&signins, &dir, waiting).await;
    assert_eq!(phase, Phase::WaitingForCode { link: "https://claude.ai/oauth/authorize?code=true&state=fake".into() });

    signins.send_code(&dir, &format!("  {GOOD}\n")).await.unwrap();
    assert_eq!(until(&signins, &dir, done).await, Phase::Done { outcome: Outcome::SignedIn });
    // The access token of the fake has long expired: still signed in.
    assert_eq!(read_standing(&dir, 5), Standing::SignedIn { until: Some(99_999_999_999_999) });
    assert!(gone(&dir).await);

    let listed = profiles(&signins, std::slice::from_ref(&dir), &Journal::default(), 5);
    assert_eq!(listed[0].limits, Some(Limits { last: None }), "signed in, limits not known right now");
    let view = serde_json::to_string(&listed).unwrap();
    assert_no_secret(&view);
    assert_no_secret(&format!("{:?}", signins.phase(&dir)));
    // A finished attempt lets a new one start.
    signins.start(&dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_code_is_told_and_nothing_is_written() {
    let home = tempfile::tempdir().unwrap();
    let dir = profile(home.path(), ".claude-two");
    let signins = Signins::new(settings(fake_cli(home.path()), Duration::from_secs(30)));
    assert_eq!(signins.send_code(&dir, "x").await, Err(CodeError::NotWaiting));
    signins.start(&dir).unwrap();
    until(&signins, &dir, waiting).await;
    assert_eq!(signins.send_code(&dir, "two\nlines").await, Err(CodeError::BadCode));
    signins.send_code(&dir, "wrong-code").await.unwrap();
    assert_eq!(signins.send_code(&dir, "again").await, Err(CodeError::NotWaiting));
    assert_eq!(until(&signins, &dir, done).await, Phase::Done { outcome: Outcome::WrongCode });
    assert!(!dir.join(".credentials.json").exists());
    assert!(gone(&dir).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unanswered_sign_in_ends_by_itself() {
    let home = tempfile::tempdir().unwrap();
    let dir = profile(home.path(), ".claude-three");
    let signins = Signins::new(settings(fake_cli(home.path()), Duration::from_millis(1500)));
    signins.start(&dir).unwrap();
    until(&signins, &dir, waiting).await;
    assert_eq!(until(&signins, &dir, done).await, Phase::Done { outcome: Outcome::TimedOut });
    assert!(gone(&dir).await, "the CLI is killed when time is up");
}

/// A herder restart drops its sign-ins: the CLI must not stay behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_leaves_no_process_behind() {
    let home = tempfile::tempdir().unwrap();
    let dir = profile(home.path(), ".claude-four");
    let signins = Signins::new(settings(fake_cli(home.path()), Duration::from_secs(60)));
    signins.start(&dir).unwrap();
    until(&signins, &dir, waiting).await;
    assert!(alive(&dir));
    drop(signins);
    assert!(gone(&dir).await, "the CLI outlived the herder");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stops_the_cli() {
    let home = tempfile::tempdir().unwrap();
    let dir = profile(home.path(), ".claude-five");
    let signins = Signins::new(settings(fake_cli(home.path()), Duration::from_secs(60)));
    signins.start(&dir).unwrap();
    until(&signins, &dir, waiting).await;
    signins.cancel(&dir);
    assert_eq!(signins.phase(&dir), Some(Phase::Done { outcome: Outcome::Cancelled }));
    assert!(gone(&dir).await);
}

#[test]
fn only_known_folders_can_be_named() {
    let dirs = distinct(vec!["/h/.claude".into(), "/h/.claude-rc2".into(), "/h/.claude".into(), "/other/.claude-rc2".into(), "/".into()]);
    assert_eq!(dirs, [PathBuf::from("/h/.claude"), PathBuf::from("/h/.claude-rc2")]);
    assert_eq!(find_dir(&dirs, ".claude-rc2"), Some(Path::new("/h/.claude-rc2")));
    assert_eq!(find_dir(&dirs, "../etc"), None);
    assert_eq!(find_dir(&dirs, ""), None);
}

/// Holds a sign-in open in a separate process, for the test below.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "helper process of herder_killed_leaves_no_process_behind"]
async fn helper_holds_a_sign_in() {
    let Some(home) = std::env::var_os("HERDER_SIGNIN_HELPER_HOME").map(PathBuf::from) else { return };
    let dir = home.join(".claude-six");
    let signins = Signins::new(settings(home.join("claude"), Duration::from_secs(120)));
    signins.start(&dir).unwrap();
    until(&signins, &dir, waiting).await;
    std::fs::write(home.join("ready"), "").unwrap();
    tokio::time::sleep(Duration::from_secs(120)).await;
}

/// The herder process dies at once (kill -9, OOM, crash): the CLI dies too.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn herder_killed_leaves_no_process_behind() {
    let home = tempfile::tempdir().unwrap();
    let dir = profile(home.path(), ".claude-six");
    fake_cli(home.path());
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "adapters::claude::signin::tests::helper_holds_a_sign_in", "--ignored", "--nocapture"])
        .env("HERDER_SIGNIN_HELPER_HOME", home.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if home.path().join("ready").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(alive(&dir), "the helper did not start the CLI");
    helper.kill().unwrap();
    helper.wait().unwrap();
    assert!(gone(&dir).await, "the CLI outlived a killed herder");
}

#[test]
fn the_last_figures_of_a_profile_come_from_the_limit_journal() {
    use crate::application::limit_resets::{journal::Account, usage::{Look, Meter, Usage}};
    let usage = Usage { weekly: Some(Meter { used: 40., resets_at_ms: None }), session: None };
    let look = Look::after(&Look::after(&Look::default(), Ok(usage.clone()), 7), Err("access_renewing".into()), 9);
    let mut journal = Journal::default();
    for (id, provider, label) in [("a", "claude", "Claude (claude-web)"), ("b", "codex", "Claude (claude-rc2)")] {
        let account = Account { provider: provider.into(), label: label.into(), look: look.clone(), ..Account::default() };
        journal.accounts.insert(id.into(), account);
    }
    assert_eq!(last_known(&journal, ".claude-web"), Some(Known { at_ms: 7, usage }));
    assert_eq!(last_known(&journal, ".claude-rc2"), None, "another provider");
    assert_eq!(last_known(&journal, ".claude"), None);
}
