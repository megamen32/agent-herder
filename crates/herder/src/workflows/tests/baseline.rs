#[test]
fn baseline_immediate_receipt_json_legacy_and_stable() {
    for (stable, expected) in [
        (false, json!({"ok":true,"value":"receipt","rev":1,"issued_rev":0})),
        (true, json!({"settlement":{"order":0,"result":{"ok":true,"value":"receipt","rev":1,"issued_rev":0}}})),
    ] {
        let call = PendingCall { key: "0:browser".into(), kind: "browser".into(), args: json!({}), issued_rev: 0 };
        let current = json!({"source":"synthetic", "journal":{}, "pending":[call], "dispatch":{}, "stable_exec_order":stable});
        let mut proposed = current.clone();
        proposed["dispatch"][&call.key] = json!({"immediate_intent":true});
        let admitted = immediate_intent_snapshot(Some(&current), &proposed, &call.key, stable).unwrap();
        assert_eq!(admitted["dispatch"][&call.key]["immediate_intent"], true);
        let answer = JournalValue::Ok { ok: true, value: json!("receipt"), rev: 0, issued_rev: 0 };
        let journal = immediate_receipt_journal(&admitted, &call, &answer, stable).unwrap();
        assert_eq!(json!(journal)[&call.key], expected);
    }
}
