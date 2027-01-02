use super::levels::{choose, Choice, Status};
use super::Place;

fn candidate(name: &str, score: Option<u32>, status: Status) -> Choice {
    Choice {
        name: name.into(),
        rating: score.map(|score| super::levels::Rating {
            base: score,
            score,
            samples: 0,
        }),
        routes: vec![(
            Place {
                instance: name.into(),
                model: Some(name.into()),
                members: vec![],
            },
            status,
        )],
    }
}

#[test]
fn the_boundary_is_inclusive_and_measured_from_the_strongest() {
    let pick = |percent, scores: &[u32], states: &[Status]| {
        let names = ["A", "B", "C", "D"];
        let plan = choose(
            percent,
            scores
                .iter()
                .zip(states)
                .zip(names)
                .map(|((&score, &status), name)| candidate(name, Some(score), status))
                .collect(),
        );
        let levels: Vec<Vec<String>> = plan
            .levels
            .into_iter()
            .map(|level| level.into_iter().map(|model| model.name).collect())
            .collect();
        (
            levels,
            plan.route.first().map(|place| place.instance.clone()),
        )
    };
    let ready = [
        Status::Ready(Some(1000)),
        Status::Ready(Some(5000)),
        Status::Ready(Some(9000)),
        Status::Ready(Some(10000)),
    ];
    for (percent, scores, states, levels, first) in [
        (
            10,
            &[10000, 9000, 8999][..],
            &ready[..],
            vec![vec!["A", "B"], vec!["C"]],
            "B",
        ),
        (
            0,
            &[10000, 9100, 8300][..],
            &ready[..],
            vec![vec!["A"], vec!["B"], vec!["C"]],
            "A",
        ),
        (
            10,
            &[10000, 9100, 8300][..],
            &ready[..],
            vec![vec!["A", "B"], vec!["C"]],
            "B",
        ),
        (
            10,
            &[8300, 10000, 9100][..],
            &ready[..],
            vec![vec!["B", "C"], vec!["A"]],
            "C",
        ),
        (
            10,
            &[10000, 9100, 8300][..],
            &[Status::PastMark, Status::Busy, ready[2]],
            vec![vec!["A", "B"], vec!["C"]],
            "C",
        ),
        (
            0,
            &[10000, 10000][..],
            &ready[..],
            vec![vec!["A"], vec!["B"]],
            "A",
        ),
    ] {
        let (actual, chosen) = pick(percent, scores, states);
        assert_eq!(actual, levels, "{percent}: {scores:?}");
        assert_eq!(chosen.as_deref(), Some(first), "{percent}: {scores:?}");
    }
}

#[test]
fn past_mark_is_a_fallback_when_no_ready_place_exists() {
    let plan = choose(
        10,
        vec![
            candidate("A", Some(10_000), Status::PastMark),
            candidate("B", Some(9_000), Status::PastMark),
        ],
    );
    assert_eq!(
        plan.route.first().map(|place| place.instance.as_str()),
        Some("A")
    );
    assert_eq!(plan.route.len(), 2);
}
