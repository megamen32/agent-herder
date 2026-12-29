use super::{
    DAY_MS,
    session::{Event, Session},
    summary::*,
};

const NOW: i64 = 1_798_480_000_000;

#[test]
fn percentiles_and_gaps() {
    for (values, share, expected) in [(vec![], 0.5, 0.), (vec![7.], 0.95, 7.), (vec![1., 2., 3., 4.], 0.5, 2.5)] {
        assert_eq!(percentile(&values, share), expected, "{values:?}");
    }
    assert_eq!(gaps(vec![5000, 1000, 1000, 61_000]), [4., 56.]);
}

#[test]
fn every_value_lands_in_one_bucket() {
    let counted = distribution(vec![0., 30., 31., 60., 200., 5000.]);
    let shares: Vec<f64> = counted.histogram.iter().map(|bucket| (bucket.percent * 6. / 100.).round()).collect();
    assert_eq!(shares, [2., 2., 0., 0., 1., 0., 0., 1.]);
    assert_eq!(counted.coverage[1].percent.round(), 67.);
}

/// A session of the period may have begun before it: the calls before do not count.
#[test]
fn a_period_counts_its_own_sessions_and_calls() {
    let call = |at_ms: i64| Event { at_ms, paths: vec!["/r/a".into()] };
    let session = |first: i64, last: i64, events| Session { first_ms: Some(first), last_ms: Some(last), events, ..Session::default() };
    let mut window = Window::new(7, NOW);
    window.add(Source::Codex, &session(NOW - 8 * DAY_MS, NOW, vec![call(NOW - 8 * DAY_MS), call(NOW - 60_000), call(NOW)]));
    window.add(Source::Zcode, &session(NOW - 9 * DAY_MS, NOW - 8 * DAY_MS, vec![call(NOW - 8 * DAY_MS)]));
    window.source(Source::Codex, &Seen::read(1, 5));
    let report = window.report();
    assert_eq!((report.deep.sessions, report.sample.tool_calls, report.same_file_revisits.count), (1, 2, 1));
    assert_eq!(report.by_harness[0].source.state, State::Partial);
    assert_eq!(report.by_harness[0].source.reason.as_deref(), Some("Не прочитано сессий: 1 из 5"));
}
