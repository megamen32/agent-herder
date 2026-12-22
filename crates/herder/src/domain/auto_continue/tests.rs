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

#[test]
fn plan_covers_every_outcome() {
    fn idle(answer: &str) -> Observation<'_> {
        Observation {
            status: Status::Idle,
            answer,
            human_stop: false,
            human_question: false,
        }
    }
    let first = History {
        fresh: true,
        ..History::default()
    };
    let rest = History::default();
    let once = History {
        continued: 1,
        stalled: 0,
        answer: Some("a1".into()),
        asked: false,
        ..first.clone()
    };
    let same = History {
        continued: 2,
        stalled: 2,
        ..once.clone()
    };
    let capped = History {
        continued: 20,
        ..once.clone()
    };
    let kept = |history: &History| (Plan::Wait, history.clone());
    for (name, current, digest, history, max, expected) in [
        (
            "human stop resets",
            Observation {
                human_stop: true,
                ..idle("частичный ответ")
            },
            "x",
            &first,
            20,
            (Plan::Stop, History::default()),
        ),
        (
            "running",
            Observation {
                status: Status::Working,
                ..idle("")
            },
            "",
            &first,
            20,
            kept(&first),
        ),
        (
            "unknown",
            Observation {
                status: Status::Unknown,
                ..idle("")
            },
            "",
            &first,
            20,
            kept(&first),
        ),
        (
            "outstanding question",
            Observation {
                human_question: true,
                ..idle("ответ")
            },
            "a1",
            &once,
            20,
            kept(&once),
        ),
        (
            "done marker",
            idle("ГОТОВО: ✅"),
            "x",
            &once,
            20,
            (Plan::Stop, History::default()),
        ),
        (
            "answer not rendered",
            idle("  \n "),
            "",
            &once,
            20,
            kept(&once),
        ),
        (
            "resting turn never watched",
            idle("старый ответ"),
            "s",
            &rest,
            20,
            kept(&rest),
        ),
        (
            "resting turn with a report",
            idle("ГОТОВО"),
            "s",
            &rest,
            20,
            (Plan::Stop, History::default()),
        ),
        (
            "first answer continues",
            idle("шаг 1"),
            "a1",
            &first,
            20,
            (Plan::Continue, once.clone()),
        ),
        (
            "new answer is progress",
            idle("шаг 2"),
            "a2",
            &same,
            20,
            (
                Plan::Continue,
                History {
                    continued: 3,
                    stalled: 0,
                    answer: Some("a2".into()),
                    asked: false,
                    ..first.clone()
                },
            ),
        ),
        (
            "repeat finishes and keeps order",
            idle("E2E-OK 42"),
            "a1",
            &History {
                order: 7,
                ..once.clone()
            },
            1,
            (
                Plan::Stop,
                History {
                    order: 7,
                    ..History::default()
                },
            ),
        ),
        (
            "repeated question asks",
            idle("Какую ветку?"),
            "a1",
            &once,
            20,
            (
                Plan::Ask(Ask::Question),
                History {
                    stalled: 1,
                    asked: true,
                    ..once.clone()
                },
            ),
        ),
        (
            "empty repeat waits",
            idle(" "),
            "a1",
            &once,
            20,
            kept(&once),
        ),
        (
            "repeated error continues",
            idle("Ошибка: нет доступа"),
            "a1",
            &once,
            20,
            (
                Plan::Continue,
                History {
                    continued: 2,
                    stalled: 1,
                    ..once.clone()
                },
            ),
        ),
        (
            "three failures ask",
            idle("ERROR: unavailable"),
            "a1",
            &same,
            20,
            (
                Plan::Ask(Ask::Stalled),
                History {
                    stalled: 3,
                    asked: true,
                    ..same.clone()
                },
            ),
        ),
        (
            "limit reached asks",
            idle("шаг 21"),
            "a21",
            &capped,
            20,
            (
                Plan::Ask(Ask::Exhausted),
                History {
                    stalled: 0,
                    answer: Some("a21".into()),
                    asked: true,
                    ..capped.clone()
                },
            ),
        ),
        (
            "custom limit",
            idle("шаг 3"),
            "a3",
            &History {
                continued: 2,
                ..once.clone()
            },
            2,
            (
                Plan::Ask(Ask::Exhausted),
                History {
                    continued: 2,
                    stalled: 0,
                    answer: Some("a3".into()),
                    asked: true,
                    ..first.clone()
                },
            ),
        ),
        (
            "clarifying question asks",
            idle("Какой вариант: A или B?"),
            "q",
            &first,
            20,
            (
                Plan::Ask(Ask::Question),
                History {
                    answer: Some("q".into()),
                    asked: true,
                    ..first.clone()
                },
            ),
        ),
        (
            "offer to continue continues",
            idle("Шаг 2 сделан. Продолжить?"),
            "o",
            &first,
            20,
            (
                Plan::Continue,
                History {
                    continued: 1,
                    stalled: 0,
                    answer: Some("o".into()),
                    asked: false,
                    ..first.clone()
                },
            ),
        ),
        (
            "closing offer continues",
            idle("Продолжить?"),
            "c",
            &first,
            20,
            (
                Plan::Continue,
                History {
                    continued: 1,
                    answer: Some("c".into()),
                    ..first.clone()
                },
            ),
        ),
        (
            "fullwidth question offer continues",
            idle("Продолжить？"),
            "f",
            &first,
            20,
            (
                Plan::Continue,
                History {
                    continued: 1,
                    answer: Some("f".into()),
                    ..first.clone()
                },
            ),
        ),
        (
            "fullwidth clarifying question asks",
            idle("Продолжить？ Какую ветку использовать？"),
            "g",
            &first,
            20,
            (
                Plan::Ask(Ask::Question),
                History {
                    answer: Some("g".into()),
                    asked: true,
                    ..first.clone()
                },
            ),
        ),
        (
            "closing offer in markup continues",
            idle("**Продолжить?**"),
            "m",
            &first,
            20,
            (
                Plan::Continue,
                History {
                    continued: 1,
                    answer: Some("m".into()),
                    ..first.clone()
                },
            ),
        ),
        (
            "permission to continue continues",
            idle("Хотите, я продолжу?"),
            "p",
            &first,
            20,
            (
                Plan::Continue,
                History {
                    continued: 1,
                    answer: Some("p".into()),
                    ..first.clone()
                },
            ),
        ),
        (
            "parameter question that mentions continuing asks",
            idle("Какую ветку использовать, чтобы продолжить?"),
            "v",
            &first,
            20,
            (
                Plan::Ask(Ask::Question),
                History {
                    answer: Some("v".into()),
                    asked: true,
                    ..first.clone()
                },
            ),
        ),
        (
            "what next asks",
            idle("Что дальше делать?"),
            "n",
            &first,
            20,
            (
                Plan::Ask(Ask::Question),
                History {
                    answer: Some("n".into()),
                    asked: true,
                    ..first.clone()
                },
            ),
        ),
        (
            "earlier offer does not mask a question",
            idle("Могу продолжить после выбора. Какую ветку использовать?"),
            "b",
            &first,
            20,
            (
                Plan::Ask(Ask::Question),
                History {
                    answer: Some("b".into()),
                    asked: true,
                    ..first.clone()
                },
            ),
        ),
        (
            "done wins over a question",
            idle("ГОТОВО: ✅\nНужны ещё правки?"),
            "d",
            &first,
            20,
            (Plan::Stop, History::default()),
        ),
        (
            "done keeps the answered input's order",
            idle("Готово. Все шаги выполнены."),
            "e",
            &History {
                order: 7,
                ..once.clone()
            },
            20,
            (
                Plan::Stop,
                History {
                    order: 7,
                    ..History::default()
                },
            ),
        ),
    ] {
        let mut actual = plan(current, digest, history, max, true);
        // A continuation remembers the answer it continues; the table checks the rest.
        let finished = actual.1.finished.take();
        assert_eq!(
            finished.is_some(),
            actual.0 == Plan::Continue || history.finished.is_some() && actual.0 != Plan::Stop,
            "{name}"
        );
        assert_eq!(actual, expected, "{name}");
        if matches!(actual.0, Plan::Continue | Plan::Ask(_)) {
            assert_eq!(actual.1.answer.as_deref(), Some(digest), "{name}");
        }
    }
}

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
    let (_, after) = plan(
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
        true,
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
