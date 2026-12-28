//! Pinned file, JSON value and hash checks for reconciliation evidence.
use super::*;

pub(super) fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(super) fn file_bytes(pin: &FilePin, private: bool, limit: u64) -> Result<Vec<u8>> {
    if !valid_hash(&pin.sha256) {
        return Err(invalid());
    }
    canonical_path(&pin.path).map_err(unavailable)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&pin.path)
        .map_err(unavailable)?;
    let before = file.metadata().map_err(unavailable)?;
    let named = fs::symlink_metadata(&pin.path).map_err(unavailable)?;
    if !before.is_file()
        || before.uid() != unsafe { libc::geteuid() }
        || before.mode() & (if private { 0o077 } else { 0o022 }) != 0
        || before.nlink() != 1
        || before.len() > limit
        || (before.dev(), before.ino()) != (named.dev(), named.ino())
    {
        return Err(fail("evidence_file_invalid"));
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(unavailable)?;
    let after = file.metadata().map_err(unavailable)?;
    let named_after = fs::symlink_metadata(&pin.path).map_err(unavailable)?;
    let stable = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    if bytes.len() as u64 > limit
        || stable(&before) != stable(&after)
        || stable(&after) != stable(&named_after)
        || hex(&Sha256::digest(&bytes)) != pin.sha256
    {
        return Err(fail("evidence_changed"));
    }
    Ok(bytes)
}
pub(super) fn json_pin<T: DeserializeOwned>(pin: &FilePin) -> Result<T> {
    serde_json::from_slice(&file_bytes(pin, true, MAX_FILE)?).map_err(|_| fail("evidence_invalid"))
}
pub(super) fn expected_file(path: &Path, sha: &str) -> Result<()> {
    file_bytes(
        &FilePin {
            path: path.into(),
            sha256: sha.into(),
        },
        true,
        MAX_FILE,
    )
    .map(|_| ())
}
pub(super) fn artifact_pin(pin: &FilePin) -> Result<()> {
    file_bytes(pin, false, 256 * 1024 * 1024).map(|_| ())
}
pub(super) fn text_at<'a>(value: &'a Value, pointer: &str) -> Result<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| fail("evidence_invalid"))
}
pub(super) fn equal(value: &Value, pointer: &str, expected: Value) -> Result<()> {
    if value.pointer(pointer) != Some(&expected) {
        return Err(fail("evidence_mismatch"));
    }
    Ok(())
}
pub(super) fn value_pin(value: &Value, pointer: &str) -> Result<FilePin> {
    serde_json::from_value(
        value
            .pointer(pointer)
            .cloned()
            .ok_or_else(|| fail("evidence_invalid"))?,
    )
    .map_err(|_| fail("evidence_invalid"))
}
pub(super) fn pinned_value(value: &Value, pointer: &str) -> Result<Value> {
    json_pin(&value_pin(value, pointer)?)
}
pub(super) fn unsigned_at(value: &Value, pointer: &str) -> Result<u64> {
    value
        .pointer(pointer)
        .and_then(Value::as_u64)
        .ok_or_else(|| fail("evidence_invalid"))
}
pub(super) fn bounded_id(value: &Value, pointer: &str) -> Result<()> {
    let text = text_at(value, pointer)?;
    if text.is_empty() || text.len() > 256 || text.chars().any(char::is_control) {
        return Err(fail("evidence_invalid"));
    }
    Ok(())
}
