//! Process identity capture and liveness checks for reconciliation.
use super::*;

pub(super) fn process_from_value(value: &Value) -> Result<ProcessIdentity> {
    let pid = value
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 1)
        .ok_or_else(|| fail("process_identity_invalid"))?;
    let boot_id = value
        .get("boot_id")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && v.len() <= 64)
        .ok_or_else(|| fail("process_identity_invalid"))?
        .to_string();
    let raw = value
        .get("start_ticks")
        .ok_or_else(|| fail("process_identity_invalid"))?;
    let start_ticks = raw
        .as_u64()
        .or_else(|| {
            raw.as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
        })
        .filter(|v| *v > 0)
        .ok_or_else(|| fail("process_identity_invalid"))?;
    Ok(ProcessIdentity {
        pid,
        boot_id,
        start_ticks,
    })
}
pub(super) fn process_live(expected: &ProcessIdentity) -> Result<bool> {
    if expected.pid <= 1 || expected.start_ticks == 0 || expected.boot_id.is_empty() {
        return Err(fail("process_identity_invalid"));
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(unavailable)?;
    if boot.trim() != expected.boot_id {
        return Ok(false);
    }
    let stat = match fs::read_to_string(format!("/proc/{}/stat", expected.pid)) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(fail("process_state_unknown")),
    };
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .ok_or_else(|| fail("process_state_unknown"))?
        .1
        .split_whitespace()
        .collect();
    if fields.len() < 20 {
        return Err(fail("process_state_unknown"));
    }
    let birth: u64 = fields[19]
        .parse()
        .map_err(|_| fail("process_state_unknown"))?;
    Ok(birth == expected.start_ticks && !matches!(fields[0], "Z" | "X" | "x"))
}
pub(super) fn require_dead(identity: &ProcessIdentity) -> Result<()> {
    if process_live(identity)? {
        Err(fail("coordinator_still_live"))
    } else {
        Ok(())
    }
}
