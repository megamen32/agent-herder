use std::{
    fs::File,
    io::{Read, Seek, Write},
    time::SystemTime,
};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
#[cfg(windows)]
#[path = "throttle/windows_marker.rs"]
mod windows_marker;

#[cfg(unix)]
fn failure_marked(file:&File)->std::io::Result<bool>{
    Ok(file.metadata()?.permissions().mode() & 0o200 == 0)
}
#[cfg(windows)]
fn failure_marked(file:&File)->std::io::Result<bool>{windows_marker::marked(file)}

#[cfg(unix)]
fn set_failure_marker(file:&File,marked:bool)->std::io::Result<()>{
    file.set_permissions(std::fs::Permissions::from_mode(if marked{0o400}else{0o600}))
}
#[cfg(windows)]
fn set_failure_marker(file:&File,marked:bool)->std::io::Result<()>{windows_marker::set_marked(file,marked)}

pub(super) fn needs_gate(op: &str, recovery: bool) -> bool {
    provider_read(op) && (op != "click" || recovery)
}

pub(super) fn provider_read(op: &str) -> bool {
    matches!(
        op,
        "list"
            | "read"
            | "activity"
            | "recovery"
            | "baseline"
            | "download"
            | "receipt"
            | "cancel"
            | "click"
    )
}

/// What the server asked for, in seconds (a number or an HTTP date); 0 when absent or unreadable.
fn server_secs(header: Option<&str>, now: u64) -> u64 {
    let value = header.unwrap_or_default().trim();
    value.parse().unwrap_or_else(|_| {
        chrono::DateTime::parse_from_rfc2822(value)
            .map(|date| (date.timestamp().max(0) as u64).saturating_sub(now))
            .unwrap_or_default()
    })
}

/// Where the exponential starts: a short server window (up to a minute) is honoured as it is, with a
/// floor of 30 s; no header or a long one starts at two minutes.
fn start(server: u64) -> u64 {
    if (1..=60).contains(&server) { server.max(30) } else { 120 }
}

/// What a 429 without a long server window parks the profile for, at most: five minutes. (Ten minutes
/// doubling to 160 turned four limits in a day into a 90 minute outage of every read.)
const CAP_SECS: u64 = 300;

fn backoff(attempt: u8, entropy: u64, header: Option<&str>, time: u64) -> u64 {
    let server = server_secs(header, time);
    let base = start(server) << attempt.min(4);
    (base + entropy % (base / 4)).min(CAP_SECS).max(server)
}

fn read_allowed(now: u64, until: u64) -> bool {
    now >= until
}

fn deadline_value(text: &str) -> Option<u64> {
    match text.len() {
        0 => Some(0),
        20 if text.bytes().all(|b| b.is_ascii_digit()) => text.parse().ok(),
        _ => None,
    }
}

fn now() -> u64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}

#[cfg(all(unix,not(test)))]
pub(crate) fn shared_root() -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let uid = unsafe { libc::geteuid() };
    let runtime = std::path::PathBuf::from(format!("/run/user/{uid}"));
    if runtime.try_exists().ok()? {
        return Some(runtime);
    }
    // macOS and headless workers can lack a runtime directory. HOME is per worker.
    let mut entry = std::mem::MaybeUninit::uninit();
    let mut buffer = [0u8; 16384];
    let mut result = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes into our buffers. Copy pw_dir before they expire.
    let bytes = unsafe {
        if libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        ) != 0
            || result.is_null()
            || (*result).pw_dir.is_null()
        {
            return None;
        }
        std::ffi::CStr::from_ptr((*result).pw_dir).to_bytes()
    };
    let home = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
    home.is_absolute().then_some(home)
}

// Windows has no verified owner-private shared anchor/create path yet. A
// per-process temp directory, arbitrary HOME or readonly file attribute alone
// cannot establish the shared gate or permit a provider request.
#[cfg(windows)]
pub(crate) fn shared_root()->Option<std::path::PathBuf>{None}

// AHAP workers are separate processes. Keep the lock across the provider call.
#[cfg(test)]
async fn acquire(profile: &str) -> Option<File> {
    admission(profile).await.flatten()
}

// None means unavailable; only Some(None) proves a persisted cooldown.
pub(super) async fn admission(profile: &str) -> Option<Option<File>> {
    admission_with(profile, false).await
}

/// `admission` for a provider read of `op`: reads of conversations are also spaced `READ_GAP_MS` apart
/// across every process of the profile (a refused one gets the same answer as a cooldown: no request).
pub(super) async fn read_admission(profile: &str, op: &str) -> Option<Option<File>> {
    admission_with(profile, matches!(op, "read" | "list" | "activity")).await
}

/// A conversation read through a browser profile never makes a request of its own: the site answers
/// our own `GET conversations/<id>` with 429 (a `Retry-After` of ~20 s on every one), while the page's
/// own load of the same chat passes. It takes what the page has already loaded and otherwise misses.
pub(super) fn read_cache_only(op: &str, watchdog_cache_only: bool, bezbrowser: bool) -> bool {
    op == "read" && (watchdog_cache_only || bezbrowser)
}

/// The page itself saw a 429 on its answer stream: back our own reads off like after one of ours.
/// Does nothing while a cooldown is already running (the answer is `Some(None)` then).
pub(super) async fn page_rate_limited(profile: &str) {
    if let Some(Some(file)) = admission(profile).await {
        let _ = block(file, None, "page");
    }
}

/// Minimum time between two network reads of one profile, whatever process makes them. ChatGPT
/// answers a burst of conversation fetches with 429; a sweep over many chats must not look like one.
const READ_GAP_MS: u64 = 15_000;

/// Milliseconds to wait before the next network read may start; 0 when it may start now.
fn gap_wait_ms(last_ms: Option<u64>, now_ms: u64) -> u64 {
    last_ms.map_or(0, |at| (at + READ_GAP_MS).saturating_sub(now_ms))
}

/// Book a read now unless the last one was too recent. Fails open: an unreadable stamp allows it.
fn book_gap(path: &std::path::Path) -> bool {
    let now_ms = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u64;
    let last = std::fs::metadata(path).and_then(|m| m.modified()).ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
    if gap_wait_ms(last, now_ms) > 0 {
        return false;
    }
    if let Ok(stamp) = File::create(path) {
        let _ = stamp.set_modified(SystemTime::now());
    }
    true
}

#[cfg(all(windows,not(test)))]
async fn admission_with(_profile:&str,_gapped:bool)->Option<Option<File>> {
    // Unavailable is distinct from a known persisted cooldown.
    None
}

#[cfg(any(unix,test))]
async fn admission_with(profile: &str, gapped: bool) -> Option<Option<File>> {
    #[cfg(test)]
    let root = {
        thread_local! { static HOME: tempfile::TempDir = tempfile::tempdir().unwrap(); }
        HOME.with(|dir| dir.path().to_owned())
    };
    #[cfg(all(unix,not(test)))]
    let root = std::path::PathBuf::from(std::env::var_os("HOME")?);
    use sha2::{Digest, Sha256};
    let key: String = Sha256::digest(profile.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = root.join(format!(".herder-read-{key}"));
    // Native workers have private HOME directories; autopilot runs in the HTTP process.
    #[cfg(all(unix,not(test)))]
    let path = {
        let shared = shared_root()?.join(path.file_name()?);
        if shared != path && path.try_exists().ok()? {
            let old = std::fs::read_to_string(&path).ok()?;
            if !read_allowed(now(), state(&old)?.0)
                || path.metadata().ok()?.permissions().mode() & 0o200 == 0
            {
                return None;
            }
        }
        shared
    };
    let gap_path = path.with_file_name(format!("{}-gap", path.file_name()?.to_str()?));
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    // Windows reaches this open only in a disposable test fixture.
    let mut file=options.open(path).ok()?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await
            }
            Err(_) => return None,
        }
    }
    // A waiter may have opened this file before the previous writer failed.
    if failure_marked(&file).ok()? {
        return None;
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let until = state(&text)?.0;
    let allowed = read_allowed(now(), until) && (!gapped || book_gap(&gap_path));
    Some(allowed.then_some(file))
}

/// Seconds left of a persisted cooldown, `None` when the text says reads are allowed (or cannot be read).
fn remaining(text: &str, now: u64) -> Option<u64> {
    state(text)?.0.checked_sub(now).filter(|left| *left > 0)
}

/// How long the profile is in cooldown after a 429 (the file `admission` keeps), without taking
/// its lock. A caller that would open a tab just to read can refuse at once instead.
#[cfg(not(test))]
pub(crate) fn cooldown_remaining(profile: &str) -> Option<u64> {
    use sha2::{Digest, Sha256};
    let key: String = Sha256::digest(profile.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let path = shared_root()?.join(format!(".herder-read-{key}"));
    remaining(&std::fs::read_to_string(path).ok()?, now())
}

#[cfg(test)]
pub(crate) fn cooldown_remaining(_: &str) -> Option<u64> {
    None
}

fn state(text: &str) -> Option<(u64, u8)> {
    if let Some((deadline, attempt)) = text.split_once(':') {
        if !matches!(attempt.as_bytes(), [b'1'..=b'4']) {
            return None;
        }
        return Some((
            deadline_value(deadline).filter(|_| deadline.len() == 20)?,
            attempt.parse().ok()?,
        ));
    }
    Some((deadline_value(text)?, 0))
}

pub(super) fn success(file: File) -> std::io::Result<()> {
    if file.metadata()?.len() > 0 {
        file.set_len(0)?;
        file.sync_all()?;
    }
    Ok(())
}

pub(super) fn blocked_result(
    op: &str,
    before_click: bool,
    stored: bool,
) -> Result<bool, super::ChatGptReadError> {
    if op == "click" && before_click {
        return Ok(true);
    }
    stored
        .then_some(false)
        .ok_or(super::ChatGptReadError::InvalidResponse)
}

/// One diag line when a 429 arms the profile cooldown: which attempt, until when, what the server asked for.
fn armed_line(attempt: u8, until: u64, header: Option<&str>, via: &str) -> String {
    let header: String = header.unwrap_or("-").chars().filter(|c| c.is_ascii_graphic()).take(40).collect();
    let via: String = via.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(24).collect();
    format!("chatgpt cooldown armed attempt={} until={until} retry_after={header} via={via}", attempt.saturating_add(1).min(4))
}

pub(super) fn block(mut file: File, header: Option<&str>, via: &str) -> std::io::Result<u64> {
    let time = now();
    // Keep a cross-process failure marker even if the disk accepts zero bytes.
    set_failure_marker(&file,true)?;
    file.rewind()?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let (_, attempt) = state(&text).ok_or(std::io::ErrorKind::InvalidData)?;
    let entropy = SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .subsec_nanos();
    let until = time.saturating_add(backoff(attempt, entropy.into(), header, time));
    super::diag_emit(&armed_line(attempt, until, header, via));
    file.rewind()?;
    write!(file, "{until:020}:{}", attempt.saturating_add(1).min(4))?;
    let len = file.stream_position()?;
    file.set_len(len)?;
    file.sync_all()?;
    set_failure_marker(&file,false)?;
    file.sync_all()?;
    Ok(until.saturating_sub(time).saturating_mul(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn no_production_windows_shared_root_is_claimed_before_anchor_proof(){
        assert!(shared_root().is_none());
    }

    #[test]
    fn table_the_armed_line_names_attempt_end_and_server_hint_and_nothing_else() {
        for (attempt, header, via, expected) in [
            (0, None, "list", "chatgpt cooldown armed attempt=1 until=99 retry_after=- via=list"),
            (3, Some("120"), "account", "chatgpt cooldown armed attempt=4 until=99 retry_after=120 via=account"),
            (9, Some("a b\nc"), "x y", "chatgpt cooldown armed attempt=4 until=99 retry_after=abc via=xy"),
        ] {
            assert_eq!(armed_line(attempt, 99, header, via), expected);
        }
    }

    #[test]
    fn cooldown_formats_fail_closed_on_invalid_counters() {
        for (text, expected) in [
            ("", Some((0, 0))),
            ("00000000000000000015", Some((15, 0))),
            ("00000000000000000015:1", Some((15, 1))),
            ("00000000000000000015:4", Some((15, 4))),
            ("15:1", None),
            (":1", None),
            ("00000000000000000015:", None),
            ("00000000000000000015:0", None),
            ("00000000000000000015:5", None),
            ("00000000000000000015:01", None),
            ("00000000000000000015:+1", None),
            ("00000000000000000015:1:2", None),
            ("99999999999999999999:1", None),
        ] {
            assert_eq!(state(text), expected, "{text}");
        }
    }

    #[test]
    fn exponential_delay_caps_jitters_and_respects_longer_server_windows() {
        // No server window: two minutes, doubling, never above five (a 429 without Retry-After must not park the
        // profile for an hour: that is how four of them in a day became a 90 minute outage).
        assert_eq!(backoff(0, 0, None, 0), 120);
        assert_eq!(backoff(1, 0, None, 0), 240);
        assert_eq!(backoff(2, 0, None, 0), 300);
        assert!((120..150).contains(&backoff(0, 42, None, 0)));
        assert_eq!(backoff(255, u64::MAX, None, 0), 300);
        // A long window the server asked for is still honoured in full.
        assert_eq!(backoff(2, 0, Some("12000"), 0), 12000);
        assert_eq!(backoff(0, 0, Some("900"), 0), 900);
    }

    #[test]
    fn table_a_browser_read_of_a_conversation_never_fetches_by_itself() {
        for (op, watchdog, bezbrowser, expected) in [
            ("read", false, true, true),
            ("read", true, true, true),
            ("read", true, false, true),
            ("read", false, false, false),
            ("list", false, true, false),
            ("activity", false, true, false),
            ("baseline", false, true, false),
            ("receipt", false, true, false),
        ] {
            assert_eq!(read_cache_only(op, watchdog, bezbrowser), expected, "{op} {watchdog} {bezbrowser}");
        }
    }

    #[test]
    fn table_the_wait_before_the_next_network_read_of_a_profile() {
        for (last, now, expected) in [
            (None, 1_000, 0),
            (Some(1_000), 1_000, 15_000),
            (Some(1_000), 11_000, 5_000),
            (Some(1_000), 16_000, 0),
            (Some(1_000), 99_000, 0),
        ] {
            assert_eq!(gap_wait_ms(last, now), expected, "{last:?} {now}");
        }
    }

    #[tokio::test]
    async fn a_second_conversation_read_inside_the_gap_gets_no_gate_but_other_ops_and_later_reads_do() {
        let profile = "gap-profile";
        assert!(read_admission(profile, "read").await.unwrap().is_some());
        // the previous reader released its lock when it dropped the file
        assert!(read_admission(profile, "read").await.unwrap().is_none(), "inside the gap");
        assert!(read_admission(profile, "list").await.unwrap().is_none());
        assert!(read_admission(profile, "baseline").await.unwrap().is_some(), "sends are never spaced");
        assert!(admission(profile).await.unwrap().is_some());
    }

    #[test]
    fn booking_a_read_stamps_the_file_and_an_old_stamp_lets_the_next_one_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gap");
        assert!(book_gap(&path), "no stamp yet");
        assert!(!book_gap(&path), "just booked");
        File::options().write(true).open(&path).unwrap()
            .set_modified(SystemTime::now() - std::time::Duration::from_secs(20)).unwrap();
        assert!(book_gap(&path), "20 s old");
    }

    #[test]
    fn table_a_short_server_window_starts_the_exponential_low_and_it_still_doubles() {
        for (attempt, header, expected) in [
            (0, Some("22"), 30),
            (0, Some("45"), 45),
            (0, Some("60"), 60),
            (1, Some("22"), 60),
            (2, Some("22"), 120),
            (4, Some("22"), 300),
            (0, Some("61"), 120),
            (0, Some("0"), 120),
            (0, Some("junk"), 120),
            (0, None, 120),
        ] {
            assert_eq!(backoff(attempt, 0, header, 0), expected, "{attempt} {header:?}");
        }
        let jittered = backoff(0, 1_000_003, Some("22"), 0);
        assert!((30..38).contains(&jittered), "{jittered}");
    }

    #[tokio::test]
    async fn repeated_limits_persist_and_success_resets_the_counter() {
        let file = acquire("reset").await.unwrap();
        let mut observer = file.try_clone().unwrap();
        block(file, None, "t").unwrap();
        block(observer.try_clone().unwrap(), None, "t").unwrap();
        observer.rewind().unwrap();
        let mut value = String::new();
        observer.read_to_string(&mut value).unwrap();
        assert_eq!(state(&value).unwrap().1, 2);
        success(observer).unwrap();
        assert_eq!(acquire("reset").await.unwrap().metadata().unwrap().len(), 0);
    }

    #[test]
    fn proven_no_click_survives_storage_failure_or_direct_transport() {
        for (op, proof, stored, expected) in [
            ("click", true, false, Ok(true)),
            ("click", true, true, Ok(true)),
            ("click", false, true, Ok(false)),
            ("receipt", true, true, Ok(false)),
            (
                "read",
                false,
                false,
                Err(super::super::ChatGptReadError::InvalidResponse),
            ),
        ] {
            assert_eq!(blocked_result(op, proof, stored), expected);
        }
    }

    #[test]
    fn truncated_or_uncommitted_deadlines_never_allow_a_read() {
        for (text, expected) in [
            ("", Some(0)),
            ("00000000000000000015", Some(15)),
            ("0000000000", None),
            ("!00000000000000000000", None),
            ("!", None),
        ] {
            assert_eq!(deadline_value(text), expected);
        }
    }

    #[test]
    fn provider_reads_include_attachment_lookup() {
        for op in [
            "list", "activity", "read", "recovery", "download", "baseline", "receipt", "cancel",
            "click",
        ] {
            assert!(provider_read(op));
        }
        assert!(!provider_read("clearDraft"));
        assert!(needs_gate("click", true));
        assert!(!needs_gate("click", false));
        assert!(needs_gate("receipt", false));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn failed_write_blocks_even_a_previously_open_waiter() {
        let profile = "disk-failure";
        let gate = acquire(profile).await.unwrap();
        let readonly = File::open(format!(
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(&gate)
        ))
        .unwrap();
        let next = acquire(profile);
        tokio::pin!(next);
        tokio::select! {
            biased;
            _ = &mut next => panic!("second read entered while locked"),
            _ = std::future::ready(()) => {}
        }
        assert!(block(readonly, None, "t").is_err());
        drop(gate);
        assert!(next.await.is_none());
        assert!(admission(profile).await.is_none());
    }

    #[tokio::test]
    async fn cooldown_survives_unlock_and_does_not_block_another_account() {
        let scope = "a".repeat(64);
        let gate = acquire(&scope).await.unwrap();
        let next = admission(&scope);
        tokio::pin!(next);
        tokio::select! {
            biased;
            _ = &mut next => panic!("second read entered while locked"),
            _ = std::future::ready(()) => {}
        }
        block(gate, Some("1200"), "t").unwrap();
        assert!(matches!(next.await, Some(None)));
        assert!(acquire(&"b".repeat(64)).await.is_some());
    }

    #[test]
    fn retry_after_accepts_numbers_and_http_dates() {
        for (header, expected) in [
            (None, 0),
            (Some("0"), 0),
            (Some("20"), 20),
            (Some("1200"), 1200),
            (Some("invalid"), 0),
            (Some("Thu, 01 Jan 1970 00:20:00 GMT"), 1200),
        ] {
            assert_eq!(server_secs(header, 0), expected);
        }
    }

    #[test]
    fn table_the_time_left_of_a_cooldown() {
        for (text, now, expected) in [
            ("", 100, None),
            ("00000000000000000100:1", 99, Some(1)),
            ("00000000000000000100:1", 100, None),
            ("00000000000000000100:1", 101, None),
            ("00000000000000001100:4", 100, Some(1000)),
            ("garbage", 0, None),
            ("00000000000000000100:9", 0, None),
        ] {
            assert_eq!(remaining(text, now), expected, "{text} {now}");
        }
    }

    #[test]
    fn profile_cooldown_does_not_authorize_an_early_read() {
        for (now, until, allowed) in [(0, 0, true), (99, 100, false), (100, 100, true)] {
            assert_eq!(read_allowed(now, until), allowed);
        }
    }
}
