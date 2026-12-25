use super::*;

#[test]
fn early_returns_respect_the_saved_state_lookup() {
    // complete, empty, forced, saved exists (None before lookup), stop
    for (complete, empty, forced, saved, stop) in [
        (false, true, false, None, true),
        (false, true, true, None, false),
        (false, true, true, Some(false), true),
        (false, true, true, Some(true), false),
        (false, false, false, None, false),
        (false, false, false, Some(false), false),
        (true, true, false, None, false),
        (true, true, false, Some(false), false),
    ] {
        assert_eq!(can_end_early(complete, empty, forced, saved), stop);
    }
}

#[test]
fn only_nonempty_ordered_partial_batches_probe_positions() {
    for (ordered, complete, empty, probe) in [
        (true, false, false, true),
        (false, false, false, false),
        (true, true, false, false),
        (true, false, true, false),
    ] {
        assert_eq!(needs_order_probe(ordered, complete, empty), probe);
    }
}

#[test]
fn saved_order_reads_cover_unassigned_rows_and_conflicts() {
    for (number, occupant, read) in [
        (0, None, true),
        (1, None, false),
        (1, Some("message-1"), false),
        (1, Some("other"), true),
    ] {
        let occupied = occupant.into_iter().map(|id| (id.to_owned(), number)).collect::<Vec<_>>();
        let row = IndexedMessage {
            message_id: "message-1".into(),
            message_no: number,
            role: "assistant".into(),
            text: "x".into(),
            finished_at: None,
            timestamp_ms: None,
            is_final: true,
        };
        assert_eq!(needs_saved_order(number == 0, &occupied, &[row]), read);
    }
}

#[test]
fn final_rows_require_content() {
    for (flag, text, expected) in [
        (false, "text", false),
        (true, "", false),
        (true, " \t\n", false),
        (true, " text ", true),
    ] {
        assert_eq!(counts_as_final(flag, text), expected);
    }
}

#[test]
fn coverage_and_revision_transitions() {
    let full = Some((format!("{COMPLETE_REVISION}abc"), false));
    let partial = Some((format!("{PARTIAL_REVISION}abc"), true));
    let legacy = Some(("legacy".to_owned(), false));
    let inconsistent_full = Some((COMPLETE_REVISION.to_owned(), true));
    let inconsistent_partial = Some((PARTIAL_REVISION.to_owned(), false));
    let f = COMPLETE_REVISION;
    let p = PARTIAL_REVISION;
    // saved, normalized, inserted, complete, forced, (truncated, prefix, changed)
    for (saved, normalized, inserted, complete, forced, expected) in [
        (&None, true, 0, false, false, (true, p, true)),
        (&None, false, 0, true, false, (false, f, true)),
        (&full, true, 0, false, false, (false, f, false)),
        (&full, false, 0, false, false, (true, p, true)),
        (&full, true, 1, false, false, (true, p, true)),
        (&full, true, 0, false, true, (true, p, true)),
        (&full, false, 1, true, true, (false, f, false)),
        (&partial, true, 0, false, false, (true, p, false)),
        (&partial, true, 0, true, false, (false, f, true)),
        (&legacy, true, 0, false, false, (true, p, true)),
        (&legacy, true, 0, true, false, (false, f, true)),
        (&inconsistent_full, true, 0, false, false, (true, p, true)),
        (&inconsistent_partial, true, 0, false, false, (true, p, true)),
    ] {
        let result = closing_state(saved.as_ref(), normalized, inserted, complete, forced);
        assert_eq!((result.truncated, result.prefix, result.state_changed), expected);
    }
}
