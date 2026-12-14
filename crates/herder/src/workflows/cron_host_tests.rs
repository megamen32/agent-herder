use super::*;

#[test]
fn cron_receipt_selection_respects_current_key_and_legacy_match() {
    let current = 1;
    let legacy = 2;
    for (current, legacy, expected) in [
        (Some((&current, true)), None, CronReceiptDecision::UseReceipt(&1)),
        (Some((&current, false)), Some(&legacy), CronReceiptDecision::Skip),
        (Some((&current, false)), None, CronReceiptDecision::Skip),
        (None, Some(&legacy), CronReceiptDecision::UseReceipt(&2)),
        (None, None, CronReceiptDecision::Admit),
    ] { assert_eq!(cron_receipt_decision(current, legacy), expected); }
}
