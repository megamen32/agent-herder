use super::*;

pub(in crate::application::scoped_stop) const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;

pub(in crate::application::scoped_stop) fn private_json<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> io::Result<T> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let state = file.metadata()?;
    if !state.is_file() || state.uid() != unsafe { libc::geteuid() } || state.mode() & 0o022 != 0 {
        return Err(io::Error::other("untrusted recovery state"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(io::Error::other("recovery state exceeds the read bound"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
