//! Pure: fold new observations into reading rows. A changed value gets a new
//! row; an unchanged one only widens the seen span of its row.
use super::{Observation, Reading, weeks::same_value};
use std::collections::BTreeMap;

/// `last`: the latest stored row of each account window, with its row id.
/// Returns the rows to write: `Some(id)` updates a stored row, `None` adds one.
pub fn fold(last: Vec<(i64, Reading)>, mut observations: Vec<Observation>) -> Vec<(Option<i64>, Reading)> {
    observations.sort_by_key(|o| o.at_ms);
    type Open = (Option<i64>, Reading, bool);
    let mut open: BTreeMap<(String, String), Open> = last
        .into_iter()
        .map(|(id, row)| ((row.account.clone(), row.window.clone()), (Some(id), row, false)))
        .collect();
    let mut out = Vec::new();
    for o in observations {
        let key = (o.account.clone(), o.window.clone());
        match open.remove(&key) {
            Some((id, mut row, _)) if same_value(row.reset_at, row.percent, o.reset_at, o.percent) => {
                row.first_ms = row.first_ms.min(o.at_ms);
                row.last_ms = row.last_ms.max(o.at_ms);
                if !o.plan.is_empty() {
                    row.plan = o.plan;
                }
                open.insert(key, (id, row, true));
            }
            previous => {
                let prev_last_ms = previous.as_ref().map(|(_, row, _)| row.last_ms);
                if let Some((id, row, true)) = previous {
                    out.push((id, row));
                }
                let row = Reading {
                    account: o.account,
                    provider: o.provider,
                    plan: o.plan,
                    window: o.window,
                    period_s: o.period_s,
                    reset_at: o.reset_at,
                    percent: o.percent,
                    first_ms: o.at_ms,
                    last_ms: o.at_ms,
                    prev_last_ms,
                };
                open.insert(key, (None, row, true));
            }
        }
    }
    out.extend(open.into_values().filter(|(_, _, dirty)| *dirty).map(|(id, row, _)| (id, row)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(percent: f64, reset_at: i64, at_ms: i64) -> Observation {
        Observation {
            account: "codex:a".into(),
            provider: "codex".into(),
            plan: "pro".into(),
            window: "weekly".into(),
            period_s: 604_800,
            reset_at,
            percent,
            at_ms,
        }
    }

    #[test]
    fn only_changed_values_get_a_row() {
        let first = fold(vec![], vec![look(3., 100, 1_000), look(3., 101, 2_000), look(4., 100, 3_000)]);
        assert_eq!(first.len(), 2);
        let (none, three) = &first[0];
        assert_eq!((*none, three.percent, three.first_ms, three.last_ms, three.prev_last_ms), (None, 3., 1_000, 2_000, None));
        let four = &first[1].1;
        assert_eq!((four.percent, four.first_ms, four.prev_last_ms), (4., 3_000, Some(2_000)));

        // The next pass sees the same value: the stored row only moves its last moment.
        let stored = vec![(7, four.clone())];
        let second = fold(stored.clone(), vec![look(4., 99, 9_000)]);
        assert_eq!(second.len(), 1);
        assert_eq!((second[0].0, second[0].1.last_ms, second[0].1.first_ms), (Some(7), 9_000, 3_000));

        // Nothing new: nothing to write.
        assert!(fold(stored, vec![]).is_empty());
    }

    #[test]
    fn a_new_week_with_the_same_percent_is_a_new_value() {
        let rows = fold(vec![], vec![look(0., 100, 1_000), look(0., 100 + 604_800, 2_000)]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].1.reset_at, 100 + 604_800);
    }
}
