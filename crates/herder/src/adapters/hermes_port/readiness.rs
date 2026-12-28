//! Pure readiness decision for Hermes `isReady` (TS `isReady`: a connected client or an owned job).
//! The Gateway route is ready as soon as its endpoint and token passed startup validation;
//! the CLI job route is ready while it owns a job row. Nothing here performs I/O.

/// `gateway` is true when the Gateway route serves the call; `owned_job` is true when a local job row exists.
pub(super) fn ready(gateway: bool, owned_job: bool) -> bool {
    gateway || owned_job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_table() {
        let cases = [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, true),
        ];
        for (gateway, owned_job, want) in cases {
            assert_eq!(
                ready(gateway, owned_job),
                want,
                "gateway={gateway} job={owned_job}"
            );
        }
    }
}
