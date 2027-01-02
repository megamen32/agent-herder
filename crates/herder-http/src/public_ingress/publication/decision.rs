//! Publication policy: the process supervisor only applies these actions.
use super::Status;
use serde::Deserialize;
use std::io::ErrorKind;

pub(super) enum Observation {
    Spawned,
    SpawnFailed(ErrorKind),
    ReceiptEof,
    ReceiptLine(Vec<u8>),
    ReceiptReadFailed,
    EarlyExit(Option<i32>),
    EarlyWaitFailed,
    PublisherExited { reaped: bool },
    RetryElapsed,
    Stopped,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Launch,
    ReadReceipt,
    AwaitEarlyExit,
    AwaitRegisteredExit,
    Retry {
        status: Status,
        reason: &'static str,
        close_child: bool,
    },
    Stop,
}

#[derive(Deserialize)]
struct Receipt<'a> {
    url: &'a str,
    ready: bool,
}

fn registered(line: &[u8], expected: &str) -> bool {
    line.ends_with(b"\n")
        && serde_json::from_slice::<Receipt<'_>>(line).is_ok_and(|r| r.ready && r.url == expected)
}

const NO_RECEIPT: &str = "no matching TLS readiness receipt (check the origin, certificate and relay)";

pub(super) fn next(observed: Observation, origin: &str) -> Action {
    use Action::*;
    use Observation::*;
    let (status, reason, close_child) = match observed {
        Spawned => return ReadReceipt,
        ReceiptEof => return AwaitEarlyExit,
        ReceiptLine(line) if registered(&line, origin) => return AwaitRegisteredExit,
        RetryElapsed => return Launch,
        Stopped => return Stop,
        SpawnFailed(ErrorKind::NotFound) => (
            Status::BezhookNotFound,
            "bezhook not found on PATH",
            false,
        ),
        SpawnFailed(_) => (Status::Retrying, "could not start bezhook", false),
        // Older BezHook builds reject the tls subcommand with a usage error.
        EarlyExit(Some(2)) => (
            Status::BezhookCommandRejected,
            "bezhook rejected the TLS command; check bezhook tls --help",
            false,
        ),
        EarlyExit(_) => (Status::Retrying, NO_RECEIPT, false),
        ReceiptLine(_) | ReceiptReadFailed | EarlyWaitFailed => (Status::Retrying, NO_RECEIPT, true),
        PublisherExited { reaped } => (Status::Retrying, "TLS publisher exited", !reaped),
    };
    Retry {
        status,
        reason,
        close_child,
    }
}

#[cfg(test)]
mod tests {
    use super::{Action::*, NO_RECEIPT, Observation::*, Status, next, registered};
    use std::io::ErrorKind;

    const ORIGIN: &str = "https://home.tunnels.example:8444";

    #[test]
    fn only_a_matching_complete_tls_receipt_can_register() {
        for (line, accepted) in [
            ("{\"url\":\"https://home.tunnels.example:8444\",\"ready\":true}\n", true),
            ("{\"url\":\"https://home.tunnels.example:8444\",\"ready\":false}\n", false),
            ("{\"url\":\"https://home.tunnels.example:8444\",\"ready\":true}", false),
            ("{\"url\":\"https://home.tunnels.example\",\"ready\":true}\n", false),
            ("{\"url\":\"http://home.tunnels.example:8444\",\"ready\":true}\n", false),
            ("{\"url\":\"https://home.tunnels.example:8444\"}\n", false),
            ("log line\n", false),
        ] {
            assert_eq!(registered(line.as_bytes(), ORIGIN), accepted, "{line}");
            assert_eq!(
                next(ReceiptLine(line.as_bytes().to_vec()), ORIGIN),
                if accepted {
                    AwaitRegisteredExit
                } else {
                    Retry {
                        status: Status::Retrying,
                        reason: NO_RECEIPT,
                        close_child: true,
                    }
                },
                "{line}",
            );
        }
    }

    #[test]
    fn selects_retry_status_and_closes_only_unreaped_children() {
        use Status::{BezhookCommandRejected, BezhookNotFound, Retrying};
        for (observed, expected) in [
            (Spawned, ReadReceipt),
            (ReceiptEof, AwaitEarlyExit),
            (RetryElapsed, Launch),
            (Stopped, Stop),
        ] {
            assert_eq!(next(observed, ORIGIN), expected);
        }
        for (observed, expected_status, expected_close) in [
            (SpawnFailed(ErrorKind::NotFound), BezhookNotFound, false),
            (SpawnFailed(ErrorKind::PermissionDenied), Retrying, false),
            (EarlyExit(Some(2)), BezhookCommandRejected, false),
            (EarlyExit(Some(1)), Retrying, false),
            (EarlyExit(Some(0)), Retrying, false),
            (EarlyExit(None), Retrying, false),
            (ReceiptReadFailed, Retrying, true),
            (EarlyWaitFailed, Retrying, true),
            (PublisherExited { reaped: true }, Retrying, false),
            (PublisherExited { reaped: false }, Retrying, true),
        ] {
            let Retry { status, close_child, .. } = next(observed, ORIGIN) else {
                panic!("publisher failure did not request a retry");
            };
            assert_eq!((status, close_child), (expected_status, expected_close));
        }
    }
}
