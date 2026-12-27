//! A callback failure never changes an accepted mutation into a refusal.
use serde_json::json;

#[derive(Clone, Copy)]
pub(super) enum EnrollmentOperation {
    Create,
    Deliver,
}

pub(super) fn enrollment_warning(
    result: Result<Result<(), ()>, &'static str>,
    operation: EnrollmentOperation,
) -> Option<serde_json::Value> {
    let code = match result {
        Ok(Ok(())) => return None,
        Ok(Err(())) => "callback_enrollment_failed",
        Err(code) => code,
    };
    Some(json!({
        "code": code,
        "message": match operation {
            EnrollmentOperation::Create => "Session created, but the sender could not be enrolled for completion callbacks.",
            EnrollmentOperation::Deliver => "Message accepted, but no completion callback will be sent. Check the session yourself.",
        },
    }))
}

#[test]
fn enrollment_failures_preserve_the_store_diagnostic() {
    for (result, expected) in [
        (Ok(Ok(())), None),
        (Ok(Err(())), Some("callback_enrollment_failed")),
        (Err("callback_store_busy"), Some("callback_store_busy")),
    ] {
        for operation in [EnrollmentOperation::Create, EnrollmentOperation::Deliver] {
            let warning = enrollment_warning(result, operation);
            assert_eq!(warning.as_ref().and_then(|w| w["code"].as_str()), expected);
            if matches!(operation, EnrollmentOperation::Deliver) && expected.is_some() {
                assert_eq!(warning.unwrap()["message"], "Message accepted, but no completion callback will be sent. Check the session yourself.");
            }
        }
    }
}
