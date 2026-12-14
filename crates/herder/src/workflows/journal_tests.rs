use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn durable_variants_round_trip_and_sequence() {
    let receipt = native_exec::ExecJournal::failed("hash".into(), native_exec::ExecError::new("denied", "no"));
    let values = [
        JournalValue::Ok { ok: true, value: json!(42), rev: 1, issued_rev: 0 },
        JournalValue::Err { ok: false, error: "failure".into(), rev: 2, issued_rev: 1 },
        JournalValue::Exec { native_exec: receipt, rev: 3, issued_rev: 2 },
        JournalValue::Sequenced { settlement: JournalSettlement { order: 4, result: Box::new(JournalValue::Ok { ok: true, value: json!("ok"), rev: 4, issued_rev: 0 }) } },
    ];
    for value in values {
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(serde_json::from_str::<JournalValue>(&json).unwrap(), value);
    }
    let mut journal = Journal::from([(String::from("a"), JournalValue::Ok { ok: true, value: json!(1), rev: 1, issued_rev: 0 })]);
    sequence_journal(&mut journal);
    assert_eq!(journal_response(&journal["a"], &Value::Null, None)["resolutionOrder"], 0);
}

#[test]
fn mismatch_never_reads_native_receipt() {
    let args = json!({"argv":["one"]});
    let prepared = native_exec::PreparedExec { execution_id: "id".into(), options_hash: native_exec::options_hash(&args), principal: "p".into(), instance: "i".into(), run_id: "r".into(), step_key: "s".into(), policy_generation: "g".into(), timeout_ms: 1 };
    let value = JournalValue::Exec { native_exec: ExecJournal::completed(prepared), rev: 1, issued_rev: 0 };
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let loader: native_exec::ReplayLoader = Arc::new(move |_| { seen.fetch_add(1, Ordering::SeqCst); Ok(json!(7)) });
    for (input, expected, reads) in [(json!({"argv":["other"]}), false, 0), (args, true, 1)] {
        let response = journal_response(&value, &input, Some(&loader));
        assert_eq!(response["ok"], expected);
        if expected { assert_eq!(response["value"], 7); }
        assert_eq!(count.load(Ordering::SeqCst), reads);
    }
    let failed: native_exec::ReplayLoader = Arc::new(|_| Err(native_exec::ExecError::new("receipt_denied", "no")));
    let response = journal_response(&value, &json!({"argv":["one"]}), Some(&failed));
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "receipt_denied");
}

#[test]
fn receipt_read_requires_matching_arguments_and_prepared_execution() {
    let args = json!({"argv":["one"]});
    let prepared = native_exec::PreparedExec { execution_id: "id".into(), options_hash: native_exec::options_hash(&args), principal: "p".into(), instance: "i".into(), run_id: "r".into(), step_key: "s".into(), policy_generation: "g".into(), timeout_ms: 1 };
    let ready = ExecJournal::completed(prepared);
    let missing = ExecJournal::failed(native_exec::options_hash(&args), native_exec::ExecError::new("denied", "no"));
    for (saved, input, expected) in [(&ready, args.clone(), true), (&ready, json!({"argv":["other"]}), false), (&missing, args, false)] {
        assert_eq!(should_read_receipt(saved, &input), expected);
    }
}
