use super::*;

#[test]
fn rerun_nonzero_frontier_invalidates_downstream_even_with_same_dependency_digest() {
    let source = r#"async function main() {
        const a = await step("a", async s => s.ask("a"));
        const b = await step("b", { deps: { a } }, async s => s.ask("b"));
        return step("c", { deps: { b } }, async s => s.ask("c"));
    }"#;
    let mut original = Journal::new();
    let mut keys = Vec::new();
    for (index, value) in ["A","A","B","B","C","C"].into_iter().enumerate() {
        let StepResult::Suspended(calls) = run_step(source, &original, &Value::Null) else {
            panic!("synthetic pending receipt {index}");
        };
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].kind, if index % 2 == 0 {"agent.ask"} else {"step"});
        let key = calls[0].key.clone();
        let rev = 11 + index as u64;
        original.insert(key.clone(), revised_ok(json!(value), rev, rev - 1));
        keys.push(key);
    }
    assert_eq!(run_step(source, &original, &Value::Null), StepResult::Completed(json!("C")));
    assert!(keys[4].starts_with("step:c#1@"));

    let replay_b = |journal: &mut Journal| {
        for (offset, key) in keys[2..4].iter().enumerate() {
            let StepResult::Suspended(calls) = run_step(source, journal, &Value::Null) else {
                panic!("B must replay at its unchanged key");
            };
            assert_eq!(calls.len(), 1);
            assert_eq!(&calls[0].key, key);
            let rev = 21 + offset as u64;
            journal.insert(key.clone(), revised_ok(json!("B"), rev, rev - 1));
        }
    };

    // Control without the revision frontier: removing B alone and replaying
    // B with the same value reuses the old C dependency digest and receipt.
    let mut control = original.clone();
    for key in &keys[2..4] { control.remove(key); }
    replay_b(&mut control);
    assert_eq!(run_step(source, &control, &Value::Null), StepResult::Completed(json!("C")));

    // The actual rerun selection must preserve A but remove B and every
    // later revision, even though C's digest will still be identical.
    let mut resumed = resume_journal(&original, false, &["b".into()]);
    assert_eq!(resumed, Journal::from([
        (keys[0].clone(), original[&keys[0]].clone()),
        (keys[1].clone(), original[&keys[1]].clone()),
    ]));
    replay_b(&mut resumed);
    let StepResult::Suspended(c) = run_step(source, &resumed, &Value::Null) else {
        panic!("the revision frontier must invalidate C despite unchanged B");
    };
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].kind, "agent.ask");
    assert_eq!(c[0].key, keys[4], "C has the original dependency digest");
    assert!(!resumed.contains_key(&keys[5]), "old C step completion removed");
}
