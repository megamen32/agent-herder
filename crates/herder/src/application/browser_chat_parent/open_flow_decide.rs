use super::*;

/// Resolve the tab decision while leaving diagnostics to the effect boundary.
/// Ambiguous owned tabs retain the historical lowest-id choice.
pub(super) fn tab_to_claim(decision: &TabDecision) -> (Option<u64>, bool) {
    match decision {
        TabDecision::UseTab(id) | TabDecision::ReclaimTab(id) => (Some(*id), false),
        TabDecision::Ambiguous(ids) => (pick_ambiguous(ids), true),
        TabDecision::CreateTab => (None, false),
    }
}

/// A composer is ready for delivery as soon as it is present, even if busy.
pub(super) fn composer_is_available(found: Composer) -> bool {
    found != Composer::Missing
}

/// A send is confirmed only by an empty composer.
pub(super) fn send_is_confirmed(found: Composer) -> bool {
    found == Composer::Empty
}

/// Herder types only in its own tab. claude.ai keeps one draft per chat, so
/// an owner's draft can show up there too: it is lifted out and put back.
pub fn plan(found: Composer) -> Plan {
    match found {
        Composer::Empty => Plan::Send,
        Composer::Busy(draft) => Plan::PreserveDraft(draft),
        Composer::Missing => Plan::Fail("browser_chat_composer_missing"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_selection_preserves_every_existing_decision() {
        let cases = [
            (TabDecision::UseTab(8), (Some(8), false)),
            (TabDecision::ReclaimTab(9), (Some(9), false)),
            (TabDecision::Ambiguous(vec![]), (None, true)),
            (TabDecision::Ambiguous(vec![7]), (Some(7), true)),
            (TabDecision::Ambiguous(vec![7, 3, 5]), (Some(3), true)),
            (TabDecision::CreateTab, (None, false)),
        ];
        for (decision, expected) in cases {
            assert_eq!(tab_to_claim(&decision), expected);
        }
    }

    #[test]
    fn composer_availability_preserves_polling_behavior() {
        for (found, expected) in [
            (Composer::Missing, false),
            (Composer::Empty, true),
            (Composer::Busy("draft".into()), true),
        ] {
            assert_eq!(composer_is_available(found), expected);
        }
    }

    #[test]
    fn send_confirmation_requires_an_empty_composer() {
        for (found, expected) in [
            (Composer::Missing, false),
            (Composer::Empty, true),
            (Composer::Busy("draft".into()), false),
        ] {
            assert_eq!(send_is_confirmed(found), expected);
        }
    }

    #[test]
    fn delivery_plan_preserves_drafts_and_missing_composer_failure() {
        for (found, expected) in [
            (Composer::Empty, Plan::Send),
            (Composer::Busy("draft".into()), Plan::PreserveDraft("draft".into())),
            (Composer::Missing, Plan::Fail("browser_chat_composer_missing")),
        ] {
            assert_eq!(plan(found), expected);
        }
    }
}
