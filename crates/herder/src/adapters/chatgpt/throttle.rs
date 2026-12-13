use std::{
    fs::File,
    io::{Read, Seek, Write},
    os::unix::fs::OpenOptionsExt,
    time::SystemTime,
};

pub(super) fn denied(op: &str) -> Result<serde_json::Value, super::ChatGptReadError> {
    if op == "click" {
        Ok(serde_json::Value::Bool(false))
    } else {
        Err(super::ChatGptReadError::InvalidResponse)
    }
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

fn now() -> u64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}

// AHAP workers are separate processes. Keep the lock across the provider call.
pub(super) async fn acquire(profile: &str) -> Option<File> {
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
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    let until = if text.is_empty() {
        0
    } else {
        text.parse().ok()?
    };
    read_allowed(now(), until).then_some(file)
}

pub(super) fn block(mut file: File, header: Option<&str>) -> std::io::Result<()> {
    let time = now();
    file.rewind()?;
    write!(file, "{:020}", time.saturating_add(delay(header, time)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_reads_include_attachment_lookup() {
        for op in [
            "list", "activity", "read", "recovery", "download", "baseline", "receipt", "cancel",
            "click",
        ] {
            assert!(provider_read(op));
        }
        assert!(!provider_read("clearDraft"));
        assert_eq!(denied("click"), Ok(serde_json::Value::Bool(false)));
        assert_eq!(
            denied("read"),
            Err(super::super::ChatGptReadError::InvalidResponse)
        );
    }

    #[tokio::test]
    async fn cooldown_survives_unlock_and_does_not_block_another_account() {
        let scope = "a".repeat(64);
        let gate = acquire(&scope).await.unwrap();
        let next = acquire(&scope);
        tokio::pin!(next);
        tokio::select! {
            biased;
            _ = &mut next => panic!("second read entered while locked"),
            _ = std::future::ready(()) => {}
        }
        block(gate, Some("1200")).unwrap();
        assert!(next.await.is_none());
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
