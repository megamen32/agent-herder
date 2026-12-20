use super::*;

#[test]
fn only_confirmed_delivery_carries_the_answer_forward() {
    let prior = History {
        answer: Some("digest".into()),
        continued: 1,
        fresh: true,
        order: 42,
        ..History::default()
    };
    for (outcome, answer) in [
        (Pending::Delivered, prior.answer.clone()),
        (Pending::Unproven, None),
    ] {
        let pending = History {
            attempts: 1,
            waits: 4,
            ..prior.clone()
        };
        assert_eq!(
            after_delivery(&pending, outcome),
            History {
                answer,
                ..prior.clone()
            }
        );
    }
}

#[test]
fn repeated_failure_markers_are_not_completion_reports() {
    for (answer, failure) in [
        ("_Ошибка_: HTTP 503", true),
        ("**Не получилось** подключиться", true),
        ("__ERROR__: timeout", true),
        ("_HTTP 404_", true),
        ("ОшибкаИсправлена", false),
        ("E2E-OK 42", false),
    ] {
        assert_eq!(FAILURE.is_match(answer), failure, "{answer}");
    }
}
