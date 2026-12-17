use super::{Journal, unconfirmed_external_effect};
use std::collections::BTreeMap;
use serde_json::{Value, json};

pub(super) fn retain_receipts(metadata: &mut Value, previous: &Value, intents: &BTreeMap<String, String>) {
    let receipts = serde_json::from_value::<Journal>(previous["immediate_confirmed_receipts"].clone()).unwrap_or_default();
    let journal = serde_json::from_value::<Journal>(previous["journal"].clone()).unwrap_or_default();
    metadata["immediate_confirmed_receipts"] = json!(merge_confirmed(intents, &receipts, &journal));
}

pub(super) fn merge_confirmed(intents: &BTreeMap<String, String>, saved: &Journal, current: &Journal) -> Journal {
    let mut result = saved.clone();
    for key in intents.keys() {
        if let Some(value) = current.get(key).filter(|value| !unconfirmed_external_effect(value)) {
            result.insert(key.clone(), value.clone());
        }
    }
    result
}

pub(super) fn unresolved(intents: &BTreeMap<String, String>, receipts: &Journal, journal: &Journal) -> bool {
    intents.keys().any(|key| journal.get(key).or_else(|| receipts.get(key)).is_none_or(unconfirmed_external_effect))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::JournalValue;
    use serde_json::json;
    #[test]
    fn confirmed_receipt_survives_a_changed_continuation_but_missing_intent_blocks() {
        let intents = BTreeMap::from([("a".into(), "http".into())]);
        let receipt = JournalValue::Ok { ok: true, value: json!(1), rev: 1, issued_rev: 0 };
        let saved = merge_confirmed(&intents, &Journal::new(), &Journal::from([("a".into(), receipt)]));
        assert!(!unresolved(&intents, &saved, &Journal::new()));
        assert!(unresolved(&intents, &Journal::new(), &Journal::new()));
        let uncertain = JournalValue::Err { ok: false, error: super::super::UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 2, issued_rev: 0 };
        assert!(unresolved(&intents, &saved, &Journal::from([("a".into(), uncertain)])));
        assert_eq!(merge_confirmed(&intents, &saved, &Journal::new()), saved);
        let previous = json!({"journal": saved});
        let mut metadata = json!({});
        retain_receipts(&mut metadata, &previous, &intents);
        assert!(metadata["immediate_confirmed_receipts"]["a"].is_object());
    }
}
