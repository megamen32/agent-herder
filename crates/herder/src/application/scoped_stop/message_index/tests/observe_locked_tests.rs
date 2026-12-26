use super::{BTreeMap, row};
use super::super::observe_locked::{ReadPlan, Evidence, read_plan, number_rows, saved_key, inherit};

#[test]
fn only_disconnected_partial_windows_need_a_tail_probe() {
    use ReadPlan::*;
    for (complete, enrich, next, known, rows, expected) in [
        (false, true, 5, false, true, (Sparse, true)),
        (true, true, 5, true, true, (Sparse, false)),
        (false, false, 5, false, true, (Tail, true)),
        (true, false, 5, false, true, (None, false)),
        (false, false, 1, false, true, (None, false)),
        (false, false, 5, true, true, (None, false)),
        (false, false, 5, false, false, (None, false)),
    ] {
        assert_eq!(read_plan(complete, enrich, next, known, rows), expected);
    }
}

#[test]
fn numbering_preserves_native_order_and_sparse_extension() {
    let anchors = BTreeMap::from([("a".into(), 1), ("c".into(), 4)]);
    let mut sparse = row("c");
    sparse.message_no = 4;
    for (complete, known, evidence, expected, extension) in [
        (false, anchors.clone(), Evidence::Sparse((vec![sparse], true)), vec![("c", 4)], true),
        (false, BTreeMap::new(), Evidence::Later(true), vec![("a", 5), ("b", 6), ("c", 7)], false),
        (false, BTreeMap::new(), Evidence::Later(false), vec![], false),
        (true, anchors.clone(), Evidence::Ordinary, vec![("a", 1), ("b", 2), ("c", 3)], false),
        (false, anchors, Evidence::Ordinary, vec![("a", 1), ("b", 0), ("c", 4)], false),
        (false, BTreeMap::from([("b".into(), 3)]), Evidence::Ordinary, vec![("a", 2), ("b", 3), ("c", 4)], false),
    ] {
        let rows = ["a", "b", "c"].map(row).to_vec();
        let (result, extended) = number_rows(rows, &known, 5, complete, evidence);
        let positions: Vec<_> = result.iter().map(|r| (r.message_id.as_str(), r.message_no)).collect();
        assert_eq!((positions, extended), (expected, extension));
    }
}

#[test]
fn only_native_ids_inherit_matching_metadata() {
    // inferred, role, text, unknown, observed final, saved final, existing, expected metadata
    for (inferred, role, text, unknown, observed, cached, existing, expected) in [
        (true, "user", "a", true, false, true, false, (false, None, None)),
        (false, "assistant", "a", true, false, true, false, (false, None, None)),
        (false, "user", "b", true, false, true, false, (false, None, Some(1))),
        (false, "user", "a", true, false, true, false, (true, Some("old"), Some(1))),
        (false, "user", "a", true, true, false, false, (false, Some("old"), Some(1))),
        (false, "user", "a", false, true, true, false, (true, Some("old"), Some(1))),
        (false, "user", "a", false, true, false, false, (true, None, Some(1))),
        (false, "user", "a", false, false, true, false, (false, None, Some(1))),
        (false, "user", "a", true, false, true, true, (true, Some("new"), Some(2))),
    ] {
        let mut message = row("a");
        message.is_final = observed;
        message.finished_at = existing.then(|| "new".into());
        message.timestamp_ms = existing.then_some(2);
        let key = saved_key(&message, inferred);
        assert_eq!(key, (!inferred).then_some("a"));
        let saved = key.map(|_| (role.into(), text.into(), cached, Some("old".into()), Some(1)));
        inherit(&mut message, saved, unknown);
        assert_eq!((message.is_final, message.finished_at.as_deref(), message.timestamp_ms), expected);
    }
}
