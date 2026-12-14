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
    let until = deadline_value(&text)?;
    Some(read_allowed(now(), until).then_some(file))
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

pub(super) fn block(mut file: File, header: Option<&str>) -> std::io::Result<()> {
    let time = now();
    // Keep a cross-process failure marker even if the disk accepts zero bytes.
    file.set_permissions(std::fs::Permissions::from_mode(0o400))?;
    file.rewind()?;
    file.write_all(format!("{:020}", time.saturating_add(delay(header, time))).as_bytes())?;
    file.sync_all()?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(block(readonly, None).is_err());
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
        block(gate, Some("1200")).unwrap();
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
    fn profile_cooldown_does_not_authorize_an_early_read() {
        for (now, until, allowed) in [(0, 0, true), (99, 100, false), (100, 100, true)] {
            assert_eq!(read_allowed(now, until), allowed);
        }
    }
}
