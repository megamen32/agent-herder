use super::*;

#[test]
fn mode_limit_and_audience() {
    for (raw, expected) in [
        (None, Mode::NotifyParent),
        (Some(""), Mode::NotifyParent),
        (Some("off"), Mode::Off),
        (Some(" all "), Mode::All),
        (Some("on"), Mode::NotifyParent),
    ] {
        assert_eq!(Mode::parse(raw), expected, "{raw:?}");
    }
    for (raw, expected) in [
        (None, 20),
        (Some("5"), 5),
        (Some(" 7 "), 7),
        (Some("0"), 20),
        (Some("-3"), 20),
        (Some("many"), 20),
    ] {
        assert_eq!(parse_max(raw), expected, "{raw:?}");
    }
    for (mode, notify, expected) in [
        (Mode::Off, Some(true), false),
        (Mode::Off, None, false),
        (Mode::All, Some(false), true),
        (Mode::All, None, true),
        (Mode::NotifyParent, Some(true), true),
        (Mode::NotifyParent, Some(false), false),
        (Mode::NotifyParent, None, false),
    ] {
        assert_eq!(enabled(mode, notify), expected, "{mode:?} {notify:?}");
    }
}

#[test]
fn done_markers_pr_links_and_completions() {
    for (answer, expected) in [
        ("ГОТОВО: ✅ PR открыт", true),
        ("шаг 2 готов\n\n**ГОТОВО:** 🔴", true),
        ("- Готово! Обновил файл.", true),
        ("**ГОТОВО** — всё сделано", true),
        ("## Итог\n- сделано", true),
        ("Done. Here is the patch.", true),
        ("Смотри https://github.com/o/r/pull/42", true),
        ("MR: https://gitlab.com/o/r/-/merge_requests/7.", true),
        ("Всё сделано, файлы на месте.", true),
        ("Task is complete.", true),
        ("Задача уже завершена.", true),
        ("Нечего больше добавлять.", true),
        ("Nothing else to do.", true),
        ("Nothing else to do in this step.", false),
        ("уже сделал первый шаг", false),
        ("Done with step 1. Step 2 is still pending.", false),
        ("ГОТОВО к запуску, жду команду.", false),
        ("Шаг 1 готов, перехожу к шагу 2.", false),
        ("всё готово для второго шага", false),
        ("Итоги шага 1: разобрался с кодом.", false),
        ("Продолжаю работу.", false),
        ("", false),
        ("Ссылка: https://github.com/o/r/issues/42", false),
        ("Ссылка: https://github.com/o/r/pull", false),
    ] {
        assert_eq!(reports_done(answer), expected, "{answer:?}");
    }
}

include!("plan_tests.rs");

#[test]
fn cadence_pending_and_question() {
    for (enabled, active, expected) in [
        (false, true, 1800),
        (false, false, 1800),
        (true, true, 10),
        (true, false, 60),
    ] {
        assert_eq!(delay(enabled, active, 1800), expected);
    }
    for (known, watched, replaced, expected) in [
        (false, false, false, false),
        (false, false, true, false),
        (false, true, false, false),
        (true, false, false, true),
        (false, true, true, true),
    ] {
        assert_eq!(fresh_input(known, watched, replaced), expected);
    }
    // A short backoff at first, then never longer than the stall interval.
    for (enabled, failures, expected) in [
        (false, 0, 2800),
        (false, 2, 8200),
        (true, 0, 1010),
        (true, 1, 1020),
        (true, 3, 1080),
        (true, 6, 1640),
        (true, 7, 2280),
        (true, 8, 2800),
        (true, 9, 2800),
    ] {
        assert_eq!(
            retry_due(enabled, 1000, 1800, failures),
            expected,
            "failures={failures}"
        );
    }
    // The first checks stay short, then the ordinary backoff takes over again.
    for (failures, expected) in [
        (0, 10),
        (1, 20),
        (2, 40),
        (3, 60),
        (4, 60),
        (9, 60),
        (10, 1800),
        (11, 1800),
    ] {
        assert_eq!(
            observation_retry_due(true, 1000, 1800, failures),
            1000 + expected,
            "failures={failures}"
        );
    }
    assert_eq!(
        observation_retry_due(false, 1000, 1800, 1),
        retry_due(false, 1000, 1800, 1)
    );
    for (ours, displaced, delivery, receipt, waits, expected) in [
        (true, false, Some("confirmed"), true, 0, Pending::Delivered),
        (true, false, Some("admitted"), true, 0, Pending::Delivered),
        (true, true, Some("admitted"), true, 0, Pending::Displaced),
        (false, false, None, false, 0, Pending::NotSent),
        (false, true, None, false, 0, Pending::Displaced),
        (false, true, Some("prepared"), false, 0, Pending::Displaced),
        (false, true, Some("rejected"), false, 0, Pending::Displaced),
        (false, false, Some("rejected"), false, 0, Pending::Unproven),
        (true, false, Some("rejected"), false, 0, Pending::Unproven),
        (false, false, Some("prepared"), false, 0, Pending::NotSent),
        (false, false, Some("unknown"), false, 0, Pending::Wait),
        (false, false, Some("confirmed"), false, 0, Pending::Wait),
        // Ours with an unknown outcome: left to the reconcile for a while, then a person decides.
        (true, false, Some("unknown"), false, 0, Pending::Settling),
        (
            true,
            false,
            Some("unknown"),
            false,
            SETTLE_CHECKS - 1,
            Pending::Settling,
        ),
        (
            true,
            false,
            Some("unknown"),
            false,
            SETTLE_CHECKS,
            Pending::Unproven,
        ),
        (
            true,
            false,
            Some("unknown"),
            false,
            u32::MAX,
            Pending::Unproven,
        ),
        // Other doubts about ours still go to a person.
        (true, false, Some("unknown"), true, 0, Pending::Ask),
        (true, false, Some("confirmed"), false, 0, Pending::Ask),
        (true, false, Some("admitted"), false, 0, Pending::Ask),
        // Still handing off, with or without us: watched for a bounded time.
        (
            true,
            false,
            Some("dispatching"),
            false,
            0,
            Pending::HandingOff,
        ),
        (
            true,
            false,
            Some("dispatching"),
            true,
            0,
            Pending::HandingOff,
        ),
    ] {
        assert_eq!(
            pending(ours, displaced, delivery, receipt, waits),
            expected,
            "{ours} {displaced} {delivery:?} {receipt} {waits}"
        );
    }
    assert!(!waited_out(MAX_HANDOFF_CHECKS - 1));
    assert!(waited_out(MAX_HANDOFF_CHECKS));
    assert!(waited_out(u32::MAX));
    assert!(NOT_CONFIRMED.len() <= 4096 && NOT_DELIVERED.len() <= 4096);
    // Eight attempts with a growing pause, then a person.
    for (attempts, expected) in [
        (0, false),
        (1, false),
        (MAX_DELIVERY_ATTEMPTS - 1, false),
        (MAX_DELIVERY_ATTEMPTS, true),
        (u32::MAX, true),
    ] {
        assert_eq!(gave_up(attempts, 1800), expected, "attempts={attempts}");
        assert_eq!(gave_up(0, 10), true, "no room for a pause means no retry");
    }
    for (attempts, expected) in [
        (0, 10),
        (1, 20),
        (7, 1280),
        (8, SETTLED),
        (u32::MAX, SETTLED),
    ] {
        assert_eq!(
            attempt_delay(attempts, 1800),
            expected,
            "attempts={attempts}"
        );
    }
    for reason in [Ask::Question, Ask::Stalled, Ask::Exhausted] {
        let text = question(reason, "последнее сообщение");
        assert!(
            text.ends_with("Последнее сообщение:\nпоследнее сообщение"),
            "{text}"
        );
        let long = question(reason, &"я".repeat(10_000));
        assert!(long.len() <= 4096 && !long.is_empty());
    }
}

#[test]
fn a_finished_input_is_not_fresh_again_after_its_report() {
    // The history `plan` leaves after a completion report, read again on the next ticks (also when
    // the page cannot be read): the same input never becomes fresh, a newer one does.
    let (_, after) = continued_plan(
        Observation {
            status: Status::Idle,
            answer: "ГОТОВО: ✅",
            human_stop: false,
            human_question: false,
        },
        "x",
        &History {
            fresh: true,
            order: 7,
            ..History::default()
        },
        20,
    );
    for (current, initial, expected) in [(7, Some(3), false), (7, None, false), (8, Some(3), true)]
    {
        assert_eq!(
            fresh_since(after.fresh, after.order, current, initial),
            expected,
            "{current} {initial:?}"
        );
    }
}
