//! Only terminal evidence establishes that a process has ended. A deadline or
//! stale liveness proof cannot by itself turn into completion.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Proof {
    Pending,
    Live,
    Terminal,
    Unknown,
}
pub(super) fn status(
    proof: Proof,
    terminal_proven: bool,
    deadline: Option<u64>,
    now: u64,
) -> (&'static str, bool, bool) {
    let label = match proof {
        Proof::Terminal if terminal_proven => "ended",
        Proof::Pending => "pending",
        Proof::Live => "running",
        Proof::Terminal | Proof::Unknown => "unknown",
    };
    (
        label,
        label != "unknown",
        label != "ended" && deadline.is_some_and(|due| due <= now),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expired_or_stale_proof_never_claims_ended() {
        assert_eq!(
            status(Proof::Pending, false, Some(11), 10),
            ("pending", true, false)
        );
        assert_eq!(
            status(Proof::Live, false, Some(10), 10),
            ("running", true, true)
        );
        assert_eq!(
            status(Proof::Unknown, false, Some(9), 10),
            ("unknown", false, true)
        );
        assert_eq!(
            status(Proof::Terminal, false, Some(9), 10),
            ("unknown", false, true)
        );
        assert_eq!(
            status(Proof::Terminal, true, Some(9), 10),
            ("ended", true, false)
        );
    }
}
