use super::*;

#[test]
fn one_reason_and_one_line_for_each_kind() {
    use Kind::*;
    let now = 0;
    let known = 20 * MINUTE;
    let date = Deferral {
        who: "вы".into(),
        condition: None,
        reason: None,
        date: Some(known),
    };
    let cases = [
        (
            Owner,
            Facts {
                owner: true,
                blocked: Some("дежурный".into()),
                ..Facts::default()
            },
            "вашего решения",
            AboutWhen::Unknown,
        ),
        (
            Dependency,
            Facts {
                dependencies: vec![("Старт".into(), Some(known))],
                estimate: Some(now + MINUTE),
                ..Facts::default()
            },
            "«Старт»",
            AboutWhen::Estimate { ms: known },
        ),
        (
            Due,
            Facts {
                deferred: Some(date),
                checks: true,
                ..Facts::default()
            },
            "Вы отложили",
            AboutWhen::NotBefore { ms: known },
        ),
        (
            Checks,
            Facts {
                checks: true,
                silent: Some(("Пётр".into(), 5)),
                ..Facts::default()
            },
            "проверок GitHub",
            AboutWhen::Unknown,
        ),
        (
            Merge,
            Facts {
                merge: true,
                ..Facts::default()
            },
            "слияния",
            AboutWhen::Unknown,
        ),
        (
            Silent,
            Facts {
                running: true,
                silent: Some(("Пётр".into(), 5)),
                ..Facts::default()
            },
            "Пётр, без новостей: 5 ч",
            AboutWhen::Unknown,
        ),
        (
            Blocked,
            Facts {
                blocked: Some("координатор проекта".into()),
                ..Facts::default()
            },
            "им занимается координатор",
            AboutWhen::Unknown,
        ),
        (
            Disabled,
            Facts {
                admission: Some(Disabled),
                ..Facts::default()
            },
            "выключена",
            AboutWhen::Unknown,
        ),
        (
            Folder,
            Facts {
                admission: Some(Folder),
                ..Facts::default()
            },
            "папка проекта",
            AboutWhen::Unknown,
        ),
        (
            NoModel,
            Facts {
                admission: Some(NoModel),
                ..Facts::default()
            },
            "разрешённой модели",
            AboutWhen::Unknown,
        ),
        (
            Places,
            Facts {
                admission: Some(Places),
                estimate: Some(known),
                ..Facts::default()
            },
            "места для работы заняты",
            AboutWhen::Estimate { ms: known },
        ),
        (
            TimeMark,
            Facts {
                admission: Some(TimeMark),
                estimate: Some(known),
                ..Facts::default()
            },
            "отметки времени",
            AboutWhen::Estimate { ms: known },
        ),
        (
            ShortWindow,
            Facts {
                admission: Some(ShortWindow),
                estimate: Some(known),
                ..Facts::default()
            },
            "короткого окна",
            AboutWhen::Estimate { ms: known },
        ),
        (
            Week,
            Facts {
                admission: Some(Week),
                estimate: Some(known),
                ..Facts::default()
            },
            "недельный лимит",
            AboutWhen::Estimate { ms: known },
        ),
        (
            Accounts,
            Facts {
                admission: Some(Accounts),
                ..Facts::default()
            },
            "аккаунты пока недоступны",
            AboutWhen::Unknown,
        ),
        (
            Queue,
            Facts {
                estimate: Some(MINUTE),
                ..Facts::default()
            },
            "никто не взял",
            AboutWhen::NextMinute,
        ),
        (
            Offered,
            Facts {
                admission: Some(Offered),
                offered: Some("сторож".into()),
                ..Facts::default()
            },
            "сторож; пока не принято",
            AboutWhen::Unknown,
        ),
        (
            Planning,
            Facts {
                admission: Some(Planning),
                ..Facts::default()
            },
            "решения по плану",
            AboutWhen::Unknown,
        ),
        (
            NoSize,
            Facts {
                admission: Some(NoSize),
                ..Facts::default()
            },
            "размер дела",
            AboutWhen::Unknown,
        ),
    ];
    for (kind, facts, words, when) in cases {
        let why = decide(&facts, now).unwrap();
        assert_eq!(why.kind, kind, "{why:?}");
        assert_eq!(why.about_when, when, "{why:?}");
        assert!(why.line.contains(words), "{why:?}");
        assert!(!why.line.contains('\n'));
        if when == AboutWhen::Unknown {
            assert!(why.line.ends_with("не знаю."), "{why:?}");
        }
    }
    assert!(decide(
        &Facts {
            running: true,
            ..Facts::default()
        },
        now
    )
    .is_none());
    assert!(decide(
        &Facts {
            owner: true,
            closed: true,
            ..Facts::default()
        },
        now
    )
    .is_none());
}

#[test]
fn serial_dependencies_add_measured_times_and_parallel_ones_wait_for_the_last() {
    let now = MINUTE;
    let ready = Facts {
        estimate: Some(now + MINUTE),
        ..Facts::default()
    };
    let a = ready.finish(now, Some(5 * MINUTE));
    let b = Facts {
        dependencies: vec![("А".into(), a)],
        estimate: Some(now + MINUTE),
        ..Facts::default()
    }
    .finish(now, Some(7 * MINUTE));
    let c = Facts {
        dependencies: vec![("А".into(), a), ("Б".into(), b)],
        estimate: Some(now + MINUTE),
        ..Facts::default()
    };
    assert_eq!(
        decide(&c, now).unwrap().about_when,
        AboutWhen::Estimate {
            ms: now + 13 * MINUTE
        }
    );
    let unknown = Facts {
        dependencies: vec![("А".into(), a), ("В".into(), ready.finish(now, None))],
        ..Facts::default()
    };
    assert_eq!(
        decide(&unknown, now).unwrap().about_when,
        AboutWhen::Unknown
    );
    assert_eq!(moscow(0).as_deref(), Some("01.01.1970 в 03:00 МСК"));
    assert_eq!(moscow(i64::MAX), None);
}

#[test]
fn a_parallel_wait_names_the_controlling_prerequisite_in_any_order() {
    let quick = ("Быстрое".into(), Some(5 * MINUTE));
    let slow = ("Долгое".into(), Some(20 * MINUTE));
    let unknown = ("Неясное".into(), None);
    let tied = ("Альфа".into(), Some(20 * MINUTE));
    for (dependencies, name, expected) in [
        (vec![quick.clone(), slow.clone()], "Долгое", AboutWhen::Estimate { ms: 20 * MINUTE }),
        (vec![slow.clone(), quick.clone()], "Долгое", AboutWhen::Estimate { ms: 20 * MINUTE }),
        (vec![quick.clone(), unknown.clone()], "Неясное", AboutWhen::Unknown),
        (vec![unknown, quick.clone()], "Неясное", AboutWhen::Unknown),
        (vec![slow.clone(), tied.clone()], "Альфа", AboutWhen::Estimate { ms: 20 * MINUTE }),
        (vec![tied, slow.clone()], "Альфа", AboutWhen::Estimate { ms: 20 * MINUTE }),
    ] {
        let why = decide(&Facts {
            dependencies,
            estimate: Some(MINUTE),
            ..Facts::default()
        }, 0).unwrap();
        assert_eq!(why.name.as_deref(), Some(name), "{why:?}");
        assert_eq!(why.about_when, expected, "{why:?}");
        assert!(why.line.contains(&format!("«{name}»")), "{why:?}");
        assert!(why.line.contains("другие зависимости"), "{why:?}");
        assert!(!why.line.contains('\n'));
    }

    let later = Facts {
        dependencies: vec![quick, slow],
        estimate: Some(30 * MINUTE),
        deferred: Some(Deferral {
            who: "вы".into(),
            date: Some(40 * MINUTE),
            condition: None,
            reason: None,
        }),
        ..Facts::default()
    };
    let why = decide(&later, 0).unwrap();
    assert_eq!(why.name.as_deref(), Some("Долгое"));
    assert_eq!(why.about_when, AboutWhen::Estimate { ms: 40 * MINUTE });
    assert!(why.line.contains("более позднее ограничение"), "{why:?}");
    assert!(why.line.contains("примерно"), "{why:?}");

    let why = decide(&Facts { checks: true, ..later }, 0).unwrap();
    assert_eq!(why.name.as_deref(), Some("Долгое"));
    assert_eq!(why.about_when, AboutWhen::Unknown);
    assert!(why.line.contains("другие условия"), "{why:?}");
}
