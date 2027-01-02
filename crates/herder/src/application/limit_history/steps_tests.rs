use super::*;

const M: i64 = 60_000;
const WEEK: i64 = 1_799_020_972;

fn row(percent: f64, reset_at: i64, first_min: i64, last_min: i64) -> Reading {
    Reading {
        account: "codex:a".into(),
        provider: "codex".into(),
        plan: "pro".into(),
        window: "secondary_window".into(),
        period_s: 604_800,
        reset_at,
        percent,
        first_ms: first_min * M,
        last_ms: last_min * M,
        prev_last_ms: None,
    }
}

fn spend(model: &str, at_min: i64, input: u64) -> Spent {
    Spent { account: "codex:a".into(), model: model.into(), effort: String::new(), minute_ms: at_min * M, tokens: [input, 1, 10, 0] }
}

fn brief(steps: &[Step]) -> Vec<(f64, f64, Vec<(&str, super::super::Tokens)>)> {
    steps.iter().map(|s| (s.percent, s.hours, s.tokens.iter().map(|(m, t)| (m.as_str(), *t)).collect())).collect()
}

#[test]
fn spans_between_sharp_changes_carry_their_tokens() {
    let readings = [row(1., WEEK, 0, 10), row(2., WEEK, 11, 30), row(3., WEEK, 31, 50), row(4., WEEK, 52, 60)];
    let spent = [spend("sol", 5, 100), spend("sol", 11, 7), spend("astra", 20, 3), spend("sol", 30, 2), spend("sol", 31, 50), spend("sol", 52, 9)];
    assert_eq!(
        brief(&steps(&readings, &spent, 0)),
        [
            (1., 0.3333, vec![("astra", [3, 1, 10, 0]), ("sol", [9, 2, 20, 0])]),
            (1., 0.35, vec![("sol", [50, 1, 10, 0])]),
        ]
    );
    // Only steps that begin at or after `from`.
    assert_eq!(steps(&readings, &spent, 12 * M).len(), 1);
}

#[test]
fn table_of_runs_gaps_and_sources() {
    for (name, readings, expected) in [
        (
            "a change seen after a gap joins its neighbours",
            vec![row(1., WEEK, 0, 10), row(2., WEEK, 11, 20), row(3., WEEK, 40, 50), row(4., WEEK, 51, 60)],
            vec![(2., 0.6667)],
        ),
        (
            "the first change after a gap has no sharp start",
            vec![row(1., WEEK, 0, 10), row(2., WEEK, 30, 40), row(3., WEEK, 41, 50)],
            vec![],
        ),
        (
            "a new week breaks the run",
            vec![row(1., WEEK, 0, 10), row(2., WEEK, 11, 20), row(0., WEEK + 604_800, 21, 30), row(1., WEEK + 604_800, 31, 40), row(2., WEEK + 604_800, 41, 50)],
            vec![(1., 0.1667)],
        ),
        (
            "a free reset under the same moment breaks the run",
            vec![row(5., WEEK, 0, 10), row(6., WEEK, 11, 20), row(0., WEEK, 21, 30), row(1., WEEK, 31, 40), row(7., WEEK, 41, 42), row(8., WEEK, 43, 50)],
            vec![(6., 0.1667), (1., 0.0333)],
        ),
        (
            "two sources of the same value and reset jitter are one span",
            vec![row(1., WEEK, 0, 10), row(1., WEEK + 2, 3, 12), row(2., WEEK, 13, 20), row(2., WEEK - 1, 14, 22), row(3., WEEK + 1, 25, 30)],
            vec![(1., 0.2)],
        ),
        ("nothing changed", vec![row(1., WEEK, 0, 100)], vec![]),
    ] {
        let got: Vec<_> = steps(&readings, &[], 0).iter().map(|s| (s.percent, s.hours)).collect();
        assert_eq!(got, expected, "{name}");
    }
}

#[test]
fn the_longest_window_decides() {
    let mut short = row(10., 500, 0, 1);
    short.period_s = 18_000;
    let mut short_later = row(20., 500, 2, 3);
    short_later.period_s = 18_000;
    let readings = [short, short_later, row(1., WEEK, 0, 10), row(2., WEEK, 11, 20), row(3., WEEK, 21, 30)];
    assert_eq!(brief(&steps(&readings, &[], 0)), [(1., 0.1667, vec![])]);
}

#[test]
fn codex_weeks_and_links_join_their_account() {
    let own = [row(4., WEEK, 0, 1)];
    let candidates: Vec<String> = [
        "codex:a".to_owned(),
        format!("codex@{}", WEEK + 3),
        format!("codex@{}", WEEK - 604_800 - 1),
        format!("codex@{}", WEEK - 4 * 604_800),
        format!("codex@{}", WEEK + 9_000),
        "codex@unknown".to_owned(),
        "opencode:opencodex:main".to_owned(),
        "opencode:opencodex:p4a08eb".to_owned(),
    ]
    .into();
    let links = BTreeMap::from([
        ("opencode:opencodex:main".to_owned(), "codex:a".to_owned()),
        ("opencode:opencodex:p4a08eb".to_owned(), "codex:b".to_owned()),
    ]);
    let got = members("codex:a", &own, &candidates, &links);
    let expected: BTreeSet<String> = [
        "codex:a".to_owned(),
        format!("codex@{}", WEEK + 3),
        format!("codex@{}", WEEK - 604_800 - 1),
        "opencode:opencodex:main".to_owned(),
    ]
    .into();
    assert_eq!(got, expected);
    assert_eq!(members("minimax:minimax", &[], &candidates, &links), BTreeSet::from(["minimax:minimax".to_owned()]));
}

#[test]
fn codex_weeks_151_seconds_apart_stay_in_separate_accounts() {
    let own = [row(4., 1_799_105_050, 0, 1)];
    let candidates = vec!["codex@1799105050".to_owned(), "codex@1799105201".to_owned()];
    assert_eq!(
        members("codex:a", &own, &candidates, &BTreeMap::new()),
        BTreeSet::from(["codex@1799105050".to_owned(), "codex:a".to_owned()]),
    );
}

#[test]
fn a_discontinuity_belongs_to_the_next_run_not_the_previous_one() {
    let breaks = [10, 20];
    for (from, to, expected) in [(0, 9, false), (0, 10, true), (10, 19, false), (10, 20, true), (20, 21, false)] {
        assert_eq!(super::crosses_break(&breaks, from, to), expected);
    }
}
