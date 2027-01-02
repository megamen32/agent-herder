use regex::Regex;
use std::sync::LazyLock;

// The legacy JavaScript regex used ASCII word boundaries, even next to non-ASCII text.
static FORBIDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i-u:\b(?:(?:do[ -]not|don'?t|no)[ -]?merge|wip)\b)|(?i:не (?:сливать|вливать|мерж))",
    )
    .expect("valid pull withdrawal pattern")
});
static HOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u:\bhold\b)").expect("valid hold pattern"));

pub(super) fn withdrawal_reason(
    draft: bool,
    title: &str,
    labels: &[String],
) -> Option<&'static str> {
    if draft {
        Some("draft")
    } else if FORBIDS.is_match(title) || labels.iter().any(|label| FORBIDS.is_match(label)) {
        Some("do not merge (title or label)")
    } else if labels.iter().any(|label| HOLD.is_match(label)) {
        Some("hold (label)")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_legacy_bans_with_draft_then_ban_then_hold_precedence() {
        let ban = Some("do not merge (title or label)");
        let hold = Some("hold (label)");
        for (draft, title, labels, expected) in [
            (true, "DO NOT MERGE", &["hold"][..], Some("draft")),
            (false, "trial (do not merge by squash)", &[], ban),
            (false, "Please DON'T-MERGE", &[], ban),
            (false, "nomerge!", &[], ban),
            (false, "Проба, НЕ СЛИВАТЬ", &[], ban),
            (false, "Add a page", &["do-not-merge"], ban),
            (false, "Add a page", &["owner-hold", "WIP"], ban),
            (false, "Add a page", &["OWNER-HOLD"], hold),
            (false, "Add a page", &["яholdя"], hold),
            (false, "Hold the store lock for every read", &[], None),
            (false, "Shipmerge", &["household", "hold_up", "wiper"], None),
            (false, "do not", &["merge"], None),
        ] {
            let labels: Vec<_> = labels.iter().map(|label| (*label).to_owned()).collect();
            assert_eq!(
                withdrawal_reason(draft, title, &labels),
                expected,
                "{title} {labels:?}"
            );
        }
    }
}
