use super::*;

pub(super) fn verify_marker_program(policy: &ScratchPolicy) -> io::Result<()> {
    let path = &policy.marker_program;
    let metadata = fs::symlink_metadata(path)?;
    if fs::canonicalize(path)? != *path
        || !metadata.is_file()
        || metadata.mode() & 0o022 != 0
        || ![0, unsafe { libc::geteuid() }].contains(&metadata.uid())
        || hex(&Sha256::digest(fs::read(path)?)) != policy.marker_sha256
    {
        return Err(invalid("installed marker finalizer identity changed"));
    }
    Ok(())
}

pub(super) struct Marker {
    pub(super) sha256: String,
    pub(super) delete_after_unix_ms: u64,
    pub(super) modified_at_unix_ms: u64,
}
pub(super) fn read_marker(path: &Path, marker_owner: &str) -> io::Result<Option<Marker>> {
    let mut file = match open_private(&path.join(".cleanup.json"), false, false) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    let modified_at_unix_ms = file
        .metadata()?
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| invalid(e.to_string()))?
        .as_millis()
        .try_into()
        .map_err(|_| invalid("marker time overflow"))?;
    (&mut file).take(16_385).read_to_end(&mut bytes)?;
    if bytes.len() > 16_384 {
        return Err(invalid("scratch marker is too large"));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
    if !valid_marker(&value, marker_owner) {
        return Err(invalid(
            "existing scratch marker does not match this finished execution",
        ));
    }
    let delete_after_unix_ms = chrono::DateTime::parse_from_rfc3339(
        value["delete_after"].as_str().expect("validated marker"),
    )
    .map_err(|e| invalid(e.to_string()))?
    .timestamp_millis()
    .try_into()
    .map_err(|_| invalid("marker deadline predates Unix epoch"))?;
    Ok(Some(Marker {
        sha256: hex(&Sha256::digest(bytes)),
        delete_after_unix_ms,
        modified_at_unix_ms,
    }))
}
pub(super) fn valid_marker(value: &serde_json::Value, execution_ref: &str) -> bool {
    value["version"] == 1
        && value["owner"].as_str() == Some(execution_ref)
        && value["state"] == "finished"
        && value["reproducible"] == true
        && value["delete_after"]
            .as_str()
            .is_some_and(|v| chrono::DateTime::parse_from_rfc3339(v).is_ok())
        && value.as_object().is_some_and(|v| {
            v.keys().all(|k| {
                [
                    "version",
                    "owner",
                    "state",
                    "reproducible",
                    "delete_after",
                    "reason",
                ]
                .contains(&k.as_str())
            })
        })
}
pub(super) fn marker_matches_attempt(
    marker: &Marker,
    attempt: &MarkerAttempt,
    completed_at_unix_ms: u64,
) -> bool {
    // The existing CLI computes now + hours. Bound its launch/rounding skew;
    // another or stale marker is never repaired by overwriting its deadline.
    marker.modified_at_unix_ms >= attempt.started_at_unix_ms.saturating_sub(1000)
        && marker.modified_at_unix_ms >= completed_at_unix_ms.saturating_sub(1000)
        && marker.delete_after_unix_ms >= attempt.expected_delete_after_unix_ms.saturating_sub(1000)
        && marker.delete_after_unix_ms
            <= attempt.expected_delete_after_unix_ms.saturating_add(60_000)
}
