//! Pure: does a new reading of a window continue the same run of the week?

/// Providers move `reset_at` by a second or a few between answers.
pub const JITTER_S: i64 = 60;

/// The same week: the reset moment moved by no more than the jitter.
pub fn same_week(a_reset: i64, b_reset: i64) -> bool {
    (a_reset - b_reset).abs() <= JITTER_S
}

/// The same value: the same week and the same percent.
pub fn same_value(a_reset: i64, a_percent: f64, b_reset: i64, b_percent: f64) -> bool {
    same_week(a_reset, b_reset) && a_percent == b_percent
}

/// `next` continues the run of `prev`: the same week and the percent did
/// not fall. A new reset moment starts a new week; a lower percent under the
/// same reset moment is a free reset and starts a new run too, so that no
/// step is measured across it.
pub fn continues(prev_reset: i64, prev_percent: f64, next_reset: i64, next_percent: f64) -> bool {
    same_week(prev_reset, next_reset) && next_percent >= prev_percent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_break_on_a_new_week_or_a_free_reset() {
        let week = 1_799_020_972;
        for (name, prev, next, expected) in [
            ("same value", (week, 3.), (week, 3.), true),
            ("percent grew", (week, 3.), (week, 4.), true),
            ("reset jitter of a few seconds", (week, 3.), (week + 3, 4.), true),
            ("jitter backwards", (week, 3.), (week - 2, 3.), true),
            ("new week, lower percent", (week, 40.), (week + 604_800, 0.), false),
            ("new week, percent already higher", (week, 1.), (week + 604_800, 2.), false),
            ("free reset under the same moment", (week, 40.), (week, 0.), false),
            ("free reset with jitter", (week, 40.), (week + 1, 1.), false),
        ] {
            assert_eq!(continues(prev.0, prev.1, next.0, next.1), expected, "{name}");
        }
        assert!(same_value(week, 3., week + 5, 3.));
        assert!(!same_value(week, 3., week, 4.));
        assert!(!same_value(week, 3., week + 3600, 3.));
    }
}
