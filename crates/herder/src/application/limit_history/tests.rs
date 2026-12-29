use super::*;

#[test]
fn spent_is_summed_by_the_minute() {
    let row = |model: &str, at: i64, input: u64| Spent { account: "a".into(), model: model.into(), effort: String::new(), minute_ms: at, tokens: [input, 1, 0, 0] };
    let sums = aggregate([row("sol", 60_000, 1), row("sol", 119_999, 2), row("sol", 120_000, 4), row("astra", 60_001, 8)]);
    let brief: Vec<_> = sums.iter().map(|s| (s.model.as_str(), s.minute_ms, s.tokens)).collect();
    assert_eq!(brief, [("astra", 60_000, [8, 1, 0, 0]), ("sol", 60_000, [3, 2, 0, 0]), ("sol", 120_000, [4, 1, 0, 0])]);
}

#[test]
fn minutes_turn_into_hours_after_sixty_days_on_an_hour_edge() {
    let now = MINUTES_KEPT_MS + 5 * 3_600_000 + 17 * 60_000;
    assert_eq!(hourly_before(now), 5 * 3_600_000);
    assert_eq!(minute(3 * 60_000 + 59_999), 3 * 60_000);
}
