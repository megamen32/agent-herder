//! Pure decisions of the ZCode cold Queue handoff edge (`cold_handoff`). The edge reads
//! rows and native state, then asks these functions which failure is reported and
//! which proof fails first. The order is the one of `sendHerderQueuedMessage` in
//! `src/adapters/zcode.ts`. No I/O, no clock, no environment.
use super::super::cold_continuation::{self, Failure, Preflight};
use super::super::cold_send;
use serde_json::{Value, json};

/// The receipt the edge returns for a handoff that did not reach native send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Not submitted and never retryable as a fresh send from the same proof.
    Refused(String),
    /// The lifecycle boundary was crossed; admission is unknown and must not be repeated.
    Unknown(String),
}

/// A failure of the sequence. Before the boundary it is a refusal; after it, admission
/// is unknown. A failure without a typed code is `native_preparation_unknown`.
pub fn fail(crossed: bool, code: Option<Failure>) -> Verdict {
    let code = code.unwrap_or(Failure::NativePreparationUnknown);
    if crossed {
        Verdict::Unknown(cold_send::crossed_boundary(code))
    } else {
        Verdict::Refused(cold_send::Refusal::Preparation(code).reason())
    }
}

/// Preflight proof: the persisted state read again must read the same fingerprint.
/// An unreadable persisted state keeps its own failure code.
pub fn guard(before: &Preflight, fresh: Result<Preflight, Failure>) -> Result<(), Failure> {
    cold_continuation::unchanged(before, &fresh?)
}

/// First proof after the boundary, in TS order: prepared runtime and queue, then the
/// persisted preflight, then the human-stop hold.
pub fn settle_first(
    before: &Preflight,
    runtime: &Value,
    queue: &Value,
    held: bool,
    persisted: Result<Preflight, Failure>,
) -> Result<(), Failure> {
    cold_send::prepared(before, runtime, queue)?;
    guard(before, persisted)?;
    cold_send::boundary_stop(held)
}

/// Second proof after the fresh queue read, in TS order: prepared runtime and queue,
/// then the human-stop hold, then the persisted preflight.
pub fn settle_final(
    before: &Preflight,
    runtime: &Value,
    queue: &Value,
    held: bool,
    persisted: Result<Preflight, Failure>,
) -> Result<(), Failure> {
    cold_send::prepared(before, runtime, queue)?;
    cold_send::boundary_stop(held)?;
    guard(before, persisted)
}

/// The JSON receipt of a verdict, with the caller's input id as correlation.
pub fn receipt(verdict: &Verdict, input_id: &str) -> Value {
    match verdict {
        Verdict::Refused(reason) => json!({"ok": false, "admitted": false, "inputId": input_id,
            "notSubmitted": true, "nonRetryable": true, "error": reason}),
        Verdict::Unknown(reason) => {
            json!({"ok": false, "inputId": input_id, "admission": "unknown",
            "admissionUnknown": true, "nonRetryable": true, "error": reason})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(v: Value) -> serde_json::Map<String, Value> {
        v.as_object().cloned().expect("object fixture")
    }

    fn before() -> Preflight {
        Preflight {
            session_id: "s1".into(),
            workspace_path: "/repo".into(),
            fingerprint: "f".into(),
            model_selection: row(json!({"providerId":"p","modelId":"m"})),
            permission: row(json!({"mode":"build"})),
            last_turn_id: Some("t1".into()),
            message_count: 1,
        }
    }

    fn persisted(fingerprint: &str) -> Preflight {
        Preflight {
            fingerprint: fingerprint.into(),
            ..before()
        }
    }

    fn runtime() -> Value {
        json!({
            "session": {"sessionId":"s1","status":"idle"},
            "runtime": {"activeTurnId":null,"activeTurnKind":null,"pendingRequestIds":[]},
            "settings": {"model":{"current":{"providerId":"p","modelId":"m"}},
                "permission":{"mode":"build","rulesRevision":2}},
        })
    }

    fn queue() -> Value {
        json!({
            "sessionId": "s1", "revision": 4,
            "queue": {"items": [], "autoDrain": false},
            "control": {"phase":"draft","sessionEnded":false,"activeWorks":[],"apiRetry":null,
                "stopState":"idle","canStop":false},
        })
    }

    #[test]
    fn fail_before_boundary_is_a_refusal_with_the_typed_code() {
        let cases = [
            (
                Some(Failure::RuntimeNotIdle),
                "ZCode Queue preparation refused: runtime_not_idle",
            ),
            (
                Some(Failure::SourceUnavailable),
                "ZCode Queue preparation refused: source_unavailable",
            ),
            (
                None,
                "ZCode Queue preparation refused: native_preparation_unknown",
            ),
        ];
        for (code, text) in cases {
            assert_eq!(fail(false, code), Verdict::Refused(text.into()), "{code:?}");
        }
    }

    #[test]
    fn fail_after_boundary_is_unknown_and_never_a_refusal() {
        let cases = [
            (
                Some(Failure::QueueNotEmpty),
                "ZCode Queue preparation crossed the lifecycle boundary: queue_not_empty",
            ),
            (
                None,
                "ZCode Queue preparation crossed the lifecycle boundary: native_preparation_unknown",
            ),
        ];
        for (code, text) in cases {
            assert_eq!(fail(true, code), Verdict::Unknown(text.into()), "{code:?}");
        }
    }

    #[test]
    fn guard_accepts_the_same_fingerprint_and_names_every_other_outcome() {
        let b = before();
        assert_eq!(guard(&b, Ok(persisted("f"))), Ok(()));
        assert_eq!(
            guard(&b, Ok(persisted("g"))),
            Err(Failure::PersistedStateChanged)
        );
        assert_eq!(
            guard(&b, Err(Failure::SourceUnavailable)),
            Err(Failure::SourceUnavailable)
        );
    }

    #[test]
    fn settle_first_reports_the_first_failed_proof_in_ts_order() {
        let b = before();
        let cases: Vec<(
            &str,
            Value,
            Value,
            bool,
            Result<Preflight, Failure>,
            Result<(), Failure>,
        )> = vec![
            (
                "all proven",
                runtime(),
                queue(),
                false,
                Ok(persisted("f")),
                Ok(()),
            ),
            (
                "runtime busy",
                json!({"session":{"sessionId":"s1","status":"running"},
                "runtime":{"activeTurnId":null,"activeTurnKind":null,"pendingRequestIds":[]},
                "settings":runtime()["settings"]}),
                queue(),
                false,
                Ok(persisted("f")),
                Err(Failure::RuntimeNotIdle),
            ),
            (
                "queue not settled",
                runtime(),
                json!({"sessionId":"s1","revision":4,
                "queue":{"items":[{"queueItemId":"x"}],"autoDrain":false},
                "control":queue()["control"].clone()}),
                false,
                Ok(persisted("f")),
                Err(Failure::QueueNotEmpty),
            ),
            (
                "model changed",
                json!({"session":{"sessionId":"s1","status":"idle"},
                "runtime":{"activeTurnId":null,"activeTurnKind":null,"pendingRequestIds":[]},
                "settings":{"model":{"current":{"providerId":"p","modelId":"other"}},
                    "permission":{"mode":"build"}}}),
                queue(),
                false,
                Ok(persisted("f")),
                Err(Failure::ModelChanged),
            ),
            (
                "persisted changed, not held",
                runtime(),
                queue(),
                false,
                Ok(persisted("g")),
                Err(Failure::PersistedStateChanged),
            ),
            (
                "held after proven state",
                runtime(),
                queue(),
                true,
                Ok(persisted("f")),
                Err(Failure::NativeHumanStop),
            ),
            (
                "held and persisted changed: guard comes before hold",
                runtime(),
                queue(),
                true,
                Ok(persisted("g")),
                Err(Failure::PersistedStateChanged),
            ),
            (
                "unreadable persisted state",
                runtime(),
                queue(),
                false,
                Err(Failure::SourceUnbounded),
                Err(Failure::SourceUnbounded),
            ),
        ];
        for (name, rt, q, held, p, expected) in cases {
            assert_eq!(settle_first(&b, &rt, &q, held, p), expected, "{name}");
        }
    }

    #[test]
    fn settle_final_checks_the_hold_before_the_persisted_state() {
        let b = before();
        assert_eq!(
            settle_final(&b, &runtime(), &queue(), false, Ok(persisted("f"))),
            Ok(())
        );
        assert_eq!(
            settle_final(&b, &runtime(), &queue(), true, Ok(persisted("f"))),
            Err(Failure::NativeHumanStop)
        );
        assert_eq!(
            settle_final(&b, &runtime(), &queue(), true, Ok(persisted("g"))),
            Err(Failure::NativeHumanStop)
        );
        assert_eq!(
            settle_final(&b, &runtime(), &queue(), false, Ok(persisted("g"))),
            Err(Failure::PersistedStateChanged)
        );
    }

    #[test]
    fn receipt_shapes_match_the_ts_refusal_and_unknown_fields() {
        let refused = receipt(&Verdict::Refused("r".into()), "in-1");
        assert_eq!(
            refused,
            json!({"ok":false,"admitted":false,"inputId":"in-1",
            "notSubmitted":true,"nonRetryable":true,"error":"r"})
        );
        let unknown = receipt(&Verdict::Unknown("u".into()), "in-1");
        assert_eq!(
            unknown,
            json!({"ok":false,"inputId":"in-1","admission":"unknown",
            "admissionUnknown":true,"nonRetryable":true,"error":"u"})
        );
    }
}
