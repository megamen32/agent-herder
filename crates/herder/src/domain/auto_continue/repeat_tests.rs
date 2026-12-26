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

#[test]
fn a_reply_that_asks_what_to_continue_is_recognised() {
    for (answer, expected) in [
        ("Что именно продолжить?", true),
        ("Что мне продолжить?", true),
        ("Продолжать нечего: задача выполнена.", true),
        ("What exactly should I continue?", true),
        ("Continue with what?", true),
        ("E2E-OK 42", false),
        ("Какой вариант: A или B?", false),
        ("Хотите, чтобы я продолжил с тестами?", false),
        (
            "Теперь понятно, что продолжить. Нужен доступ к staging; выдадите его?",
            false,
        ),
        ("Не понимаю, что продолжать.", true),
        ("Что именно продолжить? Какую ветку использовать?", false),
    ] {
        assert_eq!(asks_what_to_continue(answer), expected, "{answer}");
    }
    assert!(!asks_what_to_continue(&format!(
        "{} Что именно продолжить?",
        "слово ".repeat(100)
    )));
}

#[test]
fn the_parent_reads_the_finished_answer_after_a_reply_about_continuing() {
    let continued = History {
        continued: 1,
        finished: Some("E2E-OK 42".into()),
        ..History::default()
    };
    assert_eq!(
        callback_text("Что именно продолжить?", &continued),
        "E2E-OK 42"
    );
    assert_eq!(callback_text("Шаг два готов", &continued), "Шаг два готов");
    assert_eq!(
        callback_text("Что именно продолжить?", &History::default()),
        "Что именно продолжить?"
    );
}

#[test]
fn asking_what_to_continue_after_a_continuation_stops_the_run() {
    let fresh = History {
        fresh: true,
        ..History::default()
    };
    let idle = |answer| Observation {
        status: Status::Idle,
        answer,
        human_stop: false,
        human_question: false,
    };
    let (first, continued) = plan(idle("E2E-OK 42"), "a", &fresh, 20, true);
    assert_eq!(first, Plan::Continue);
    assert_eq!(continued.finished.as_deref(), Some("E2E-OK 42"));
    let (second, _) = plan(idle("Что именно продолжить?"), "b", &continued, 20, true);
    assert_eq!(second, Plan::Stop);
    // Without a continuation the same words are an ordinary question.
    let (unasked, _) = plan(idle("Что именно продолжить?"), "b", &fresh, 20, true);
    assert_eq!(unasked, Plan::Ask(Ask::Question));
}

#[test]
fn a_harness_with_its_own_agent_loop_is_not_continued_after_a_finished_answer() {
    let fresh = History {
        fresh: true,
        order: 3,
        ..History::default()
    };
    let idle = |answer| Observation {
        status: Status::Idle,
        answer,
        human_stop: false,
        human_question: false,
    };
    for (answer, expected) in [
        ("CB-OK-2212 42", Plan::Stop),
        ("Сделал первый шаг, тесты зелёные.", Plan::Stop),
        ("Шаг один готов. Продолжить со вторым?", Plan::Continue),
        ("Какой вариант: A или B?", Plan::Ask(Ask::Question)),
    ] {
        let (actual, history) = plan(idle(answer), "d", &fresh, 20, false);
        assert_eq!(actual, expected, "{answer}");
        if actual == Plan::Stop {
            assert_eq!(history.order, 3, "{answer}");
            assert_eq!(history.continued, 0, "{answer}");
        }
    }
    // A single-turn harness still continues the same answer.
    assert_eq!(
        plan(idle("CB-OK-2212 42"), "d", &fresh, 20, true).0,
        Plan::Continue
    );
}

#[test]
fn the_continuation_limit_does_not_reject_a_finished_loop_answer() {
    let spent = History {
        fresh: true,
        continued: 1,
        answer: Some("first".into()),
        ..History::default()
    };
    let idle = |answer| Observation {
        status: Status::Idle,
        answer,
        human_stop: false,
        human_question: false,
    };
    let (plan_, _) = plan(
        idle("Второй шаг выполнен, тесты зелёные."),
        "second",
        &spent,
        1,
        false,
    );
    assert_eq!(plan_, Plan::Stop);
    // An offer to go on past the limit still goes to a person.
    let (offer, _) = plan(idle("Шаг готов. Продолжить?"), "second", &spent, 1, false);
    assert_eq!(offer, Plan::Ask(Ask::Exhausted));
}

#[test]
fn a_loop_answer_that_opens_with_a_failure_is_continued_not_completed() {
    let fresh = History {
        fresh: true,
        ..History::default()
    };
    let idle = |answer| Observation {
        status: Status::Idle,
        answer,
        human_stop: false,
        human_question: false,
    };
    for (answer, expected) in [
        ("_Ошибка_: HTTP 503", Plan::Continue),
        ("Не удалось собрать проект", Plan::Continue),
        ("Отчёт готов.\nError budget: 3 из 10 — в норме.", Plan::Stop),
    ] {
        assert_eq!(
            plan(idle(answer), "f", &fresh, 20, false).0,
            expected,
            "{answer}"
        );
    }
}

#[test]
fn table_only_the_continuation_of_an_old_chat_becomes_a_report() {
    let history = History { continued: 1, fresh: true, order: 42, ..History::default() };
    for plan in [Plan::Continue, Plan::Wait, Plan::Stop, Plan::Ask(Ask::Question)] {
        assert_eq!(unless_old(plan, history.clone(), false), (plan, history.clone()));
        let settled = (Plan::Stop, History { order: 42, ..History::default() });
        let expected = if plan == Plan::Continue { settled } else { (plan, history.clone()) };
        assert_eq!(unless_old(plan, history.clone(), true), expected);
    }
}
