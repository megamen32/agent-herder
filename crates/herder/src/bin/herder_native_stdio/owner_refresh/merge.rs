//! Pure: the profiles one process runs. A listed profile replaces the argument profile of the
//! same instance at the same position; other listed profiles are appended in list order.
//! A listed instance that appears twice keeps its first entry.
use std::collections::HashSet;

/// `base` are the `--trusted-owner-profile` arguments, `listed` the usable profiles of the list,
/// both as (instance, payload).
pub fn effective<T>(base: Vec<(String, T)>, listed: Vec<(String, T)>) -> Vec<(String, T)> {
    let mut seen = HashSet::new();
    let mut pending: Vec<Option<(String, T)>> = listed
        .into_iter()
        .filter(|(name, _)| seen.insert(name.clone()))
        .map(Some)
        .collect();
    let mut out = Vec::with_capacity(base.len() + pending.len());
    for (name, payload) in base {
        let slot = pending
            .iter()
            .position(|entry| entry.as_ref().is_some_and(|(listed, _)| *listed == name));
        match slot.and_then(|index| pending[index].take()) {
            Some(replacement) => out.push(replacement),
            None => out.push((name, payload)),
        }
    }
    out.extend(pending.into_iter().flatten());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    #[test]
    fn table() {
        let cases = vec![
            ("no list keeps args", pairs(&[("a", "arg-a"), ("b", "arg-b")]), vec![], pairs(&[("a", "arg-a"), ("b", "arg-b")])),
            (
                "listed replaces the same instance in place",
                pairs(&[("a", "arg-a"), ("b", "arg-b")]),
                pairs(&[("b", "list-b")]),
                pairs(&[("a", "arg-a"), ("b", "list-b")]),
            ),
            (
                "new listed instances are appended in list order",
                pairs(&[("a", "arg-a")]),
                pairs(&[("c", "list-c"), ("b", "list-b")]),
                pairs(&[("a", "arg-a"), ("c", "list-c"), ("b", "list-b")]),
            ),
            (
                "duplicate listed instance keeps the first",
                vec![],
                pairs(&[("x", "first"), ("x", "second")]),
                pairs(&[("x", "first")]),
            ),
            ("no args, no list", vec![], vec![], vec![]),
        ];
        for (name, base, listed, want) in cases {
            assert_eq!(effective(base, listed), want, "{name}");
        }
    }
}
