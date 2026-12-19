use std::{
    fs::File,
    io::{Read, Seek, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    time::SystemTime,
};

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

fn delay(header: Option<&str>, now: u64) -> u64 {
    let value = header.unwrap_or_default().trim();
    value
        .parse()
        .unwrap_or_else(|_| {
            chrono::DateTime::parse_from_rfc2822(value)
                .map(|date| (date.timestamp().max(0) as u64).saturating_sub(now))
                .unwrap_or_default()
        })
        .max(600)
}

fn backoff(attempt: u8, entropy: u64, header: Option<&str>, time: u64) -> u64 {
    let base = 600_u64 << attempt.min(4);
    (base + entropy % (base / 4))
        .min(9600)
        .max(delay(header, time))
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

#[cfg(not(test))]
fn shared_root() -> Option<std::path::PathBuf> {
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

// AHAP workers are separate processes. Keep the lock across the provider call.
#[cfg(test)]
async fn acquire(profile: &str) -> Option<File> {
    admission(profile).await.flatten()
}

// None means unavailable; only Some(None) proves a persisted cooldown.
pub(super) async fn admission(profile: &str) -> Option<Option<File>> {
    #[cfg(test)]
    let root = {
        thread_local! { static HOME: tempfile::TempDir = tempfile::tempdir().unwrap(); }
        HOME.with(|dir| dir.path().to_owned())
    };
    #[cfg(not(test))]
    let root = std::path::PathBuf::from(std::env::var_os("HOME")?);
    use sha2::{Digest, Sha256};
    let key: String = Sha256::digest(profile.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = root.join(format!(".herder-read-{key}"));
    // Native workers have private HOME directories; autopilot runs in the HTTP process.
    #[cfg(not(test))]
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
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .ok()?;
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
    if file.metadata().ok()?.permissions().mode() & 0o200 == 0 {
        return None;
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let until = state(&text)?.0;
    Some(read_allowed(now(), until).then_some(file))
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
    file.set_permissions(std::fs::Permissions::from_mode(0o400))?;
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
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.sync_all()?;
    Ok(until.saturating_sub(time).saturating_mul(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(backoff(0, 0, None, 0), 600);
        assert_eq!(backoff(1, 0, None, 0), 1200);
        assert!(backoff(1, 42, None, 0) > 1200);
        assert_eq!(backoff(255, u64::MAX, None, 0), 9600);
        assert_eq!(backoff(2, 0, Some("12000"), 0), 12000);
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
    fn retry_after_has_a_ten_minute_floor_and_accepts_http_dates() {
        for (header, expected) in [
            (None, 600),
            (Some("0"), 600),
            (Some("20"), 600),
            (Some("1200"), 1200),
            (Some("invalid"), 600),
            (Some("Thu, 01 Jan 1970 00:20:00 GMT"), 1200),
        ] {
            assert_eq!(delay(header, 0), expected);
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
