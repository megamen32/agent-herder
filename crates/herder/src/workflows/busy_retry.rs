//! A start refused at admission, before any worker session exists, sent nothing.
//! It is waited out and the same start is tried again; an unknown outcome is not.

use serde_json::Value;

/// Admission refusals of the MCP transport (`mcp/transport/admission.rs`, `dispatch.rs`).
const BUSY: [&str; 4] = ["node_busy", "owner_busy", "owner_queue_full", "scope_busy"];
/// How long a busy node is waited out, from the first try of the start.
pub(super) const WINDOW_MS: u64 = 5 * 60_000;
const FIRST_PAUSE_MS: u64 = 5_000;
const LONGEST_PAUSE_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Busy {
    /// Try the same start again after this pause.
    Wait(u64),
    /// Still busy after the window: nothing was sent, give the place up.
    GiveUp,
}

pub(super) fn code(error: &str) -> Option<String> {
    if let Some(rest) = error.strip_prefix("code: ") {
        return Some(rest.split(';').next().unwrap_or_default().trim().to_owned());
    }
    let reply: Value = serde_json::from_str(error.strip_prefix("deliver failed: ")?).ok()?;
    (reply["effect"] == "none").then(|| reply["code"].as_str().map(str::to_owned)).flatten()
}

/// `None` when the failure is not a busy refusal proven unsent: the ordinary rules decide.
/// `attempt` counts tries from 1; `base_ms` is the ask's `backoff_ms`, if any.
pub(super) fn busy_step(error: &str, proven_unsent: bool, attempt: u64, base_ms: Option<u64>, waited_ms: u64) -> Option<Busy> {
    if !proven_unsent || !code(error).is_some_and(|code| BUSY.contains(&code.as_str())) {
        return None;
    }
    let pause = base_ms
        .unwrap_or(FIRST_PAUSE_MS)
        .saturating_mul(1 << attempt.saturating_sub(1).min(30))
        .min(LONGEST_PAUSE_MS);
    Some(if waited_ms.saturating_add(pause) > WINDOW_MS { Busy::GiveUp } else { Busy::Wait(pause) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_refused_start_does() {
        let node = r#"deliver failed: {"code":"node_busy","effect":"none"}"#;
        let unknown = r#"deliver failed: {"code":"node_busy","effect":"unknown"}"#;
        for (error, unsent, attempt, base, waited, expected) in [
            ("code: node_busy", true, 1, None, 0, Some(Busy::Wait(5_000))),
            ("code: scope_busy", true, 1, None, 0, Some(Busy::Wait(5_000))),
            ("code: node_busy", true, 2, None, 5_000, Some(Busy::Wait(10_000))),
            ("code: node_busy", true, 4, None, 35_000, Some(Busy::Wait(40_000))),
            ("code: node_busy", true, 9, None, 120_000, Some(Busy::Wait(60_000))),
            ("code: node_busy", true, 9, None, 250_000, Some(Busy::GiveUp)),
            ("code: node_busy", true, 1, Some(1), 0, Some(Busy::Wait(1))),
            ("code: owner_busy; message: held", true, 1, None, 0, Some(Busy::Wait(5_000))),
            ("code: owner_queue_full", true, 1, None, 0, Some(Busy::Wait(5_000))),
            (node, true, 1, None, 0, Some(Busy::Wait(5_000))),
            // Sent or maybe sent: never started twice.
            ("code: node_busy", false, 1, None, 0, None),
            (unknown, true, 1, None, 0, None),
            // Other refusals keep their own rules.
            ("code: busy", true, 1, None, 0, None),
            ("code: unsupported_model", true, 1, None, 0, None),
            ("network timeout", true, 1, None, 0, None),
        ] {
            assert_eq!(busy_step(error, unsent, attempt, base, waited), expected, "{error} #{attempt}");
        }
    }
}
