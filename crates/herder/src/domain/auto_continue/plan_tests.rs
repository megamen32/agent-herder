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
        let actual = forget(continued_plan(current, digest, history, max));
        assert_eq!(actual, expected, "{name}");
        if matches!(actual.0, Plan::Continue | Plan::Ask(_)) {
            assert_eq!(actual.1.answer.as_deref(), Some(digest), "{name}");
        }
    }
}
