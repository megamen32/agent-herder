use super::*;

fn line(id: &str, text: Option<&str>) -> MemoryLine {
    MemoryLine {
        from: "a".into(),
        id: id.into(),
        text: text.map(Into::into),
        ..MemoryLine::default()
    }
}

fn anchored(id: &str, text: Option<&str>, file: &str, fragment: &str) -> MemoryLine {
    let anchor = Anchor {
        file: file.into(),
        fragment: fragment.into(),
    };
    MemoryLine {
        anchors: vec![anchor],
        ..line(id, text)
    }
}

#[test]
fn a_later_line_replaces_the_record_and_confirming_adds_a_text() {
    let first = next_memory(None, anchored("m", Some("reads twice"), "a.rs", "old"))
        .unwrap()
        .unwrap();
    assert_eq!(first.kind, MemoryKind::Code);
    let confirmed = next_memory(Some(&first), anchored("m", None, "a.rs", "new"))
        .unwrap()
        .unwrap();
    assert_eq!(confirmed.text, "reads twice");
    assert_eq!(confirmed.anchors[0].fragments, ["old", "new"]);
    let moved = next_memory(Some(&confirmed), anchored("m", None, "b.rs", "new"))
        .unwrap()
        .unwrap();
    assert_eq!(
        (moved.anchors.len(), moved.anchors[0].file.as_str()),
        (1, "b.rs")
    );
    let fixed = next_memory(
        Some(&confirmed),
        anchored("m", Some("reads once"), "a.rs", "new"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        (fixed.text.as_str(), fixed.anchors[0].fragments.len()),
        ("reads once", 1)
    );
    let removed = MemoryLine {
        removed: true,
        ..line("m", None)
    };
    assert_eq!(next_memory(Some(&fixed), removed.clone()), Ok(None));
    assert_eq!(next_memory(None, removed), Err("memory_not_found"));
}

#[test]
fn a_confirmation_keeps_every_anchor() {
    let anchor = |(file, fragment): &(&str, &str)| Anchor {
        file: (*file).into(),
        fragment: (*fragment).into(),
    };
    let bound = |(file, fragments): &(&str, Vec<&str>)| Bound {
        file: (*file).into(),
        fragments: fragments.iter().map(|text| (*text).into()).collect(),
    };
    let one = vec![("a", vec!["old"])];
    let two = vec![("a", vec!["fn x\n1"]), ("a", vec!["fn y\n1"])];
    let cases = [
        (
            "the only one moves",
            one.clone(),
            vec![("b", "new")],
            vec![("b", vec!["new"])],
        ),
        (
            "one more file joins",
            one,
            vec![("a", "new"), ("b", "text")],
            vec![("a", vec!["old", "new"]), ("b", vec!["text"])],
        ),
        (
            "the alike one of a file",
            two.clone(),
            vec![("a", "fn y\n2")],
            vec![("a", vec!["fn x\n1"]), ("a", vec!["fn y\n1", "fn y\n2"])],
        ),
        (
            "both of a file",
            two,
            vec![("a", "fn y\n2"), ("a", "fn x\n2")],
            vec![
                ("a", vec!["fn x\n1", "fn x\n2"]),
                ("a", vec!["fn y\n1", "fn y\n2"]),
            ],
        ),
    ];
    for (name, before, given, after) in cases {
        let result = confirmed(
            before.iter().map(bound).collect(),
            given.iter().map(anchor).collect(),
        );
        assert_eq!(
            result,
            after.iter().map(bound).collect::<Vec<_>>(),
            "{name}"
        );
    }
}

#[test]
fn only_the_owner_changes_a_decision() {
    let decision = |text: &str, source: Option<&str>| MemoryLine {
        kind: Some(MemoryKind::Decision),
        source: source.map(Into::into),
        ..line("d", Some(text))
    };
    assert_eq!(
        next_memory(None, decision("no TS", None)),
        Err("decision_needs_source")
    );
    let lesson = MemoryLine {
        kind: Some(MemoryKind::Lesson),
        ..decision("look first", None)
    };
    assert_eq!(next_memory(None, lesson), Err("lesson_needs_source"));
    let stored = next_memory(None, decision("no TS", Some("msg-1")))
        .unwrap()
        .unwrap();
    let cases = [
        (decision("TS is fine", None), false),
        (decision("TS is fine", Some("msg-1")), false),
        (
            MemoryLine {
                removed: true,
                ..line("d", None)
            },
            false,
        ),
        (decision("TS is fine", Some("msg-2")), true),
        (
            MemoryLine {
                removed: true,
                source: Some("msg-2".into()),
                ..line("d", None)
            },
            true,
        ),
    ];
    for (change, allowed) in cases {
        let result = next_memory(Some(&stored), change.clone());
        assert_eq!(result.is_ok(), allowed, "{change:?}");
    }
}

#[test]
fn refusals_name_the_reason() {
    let code = |line: MemoryLine| {
        check_memory_line(&line)
            .and_then(|()| next_memory(None, line))
            .unwrap_err()
    };
    assert_eq!(code(line("", Some("x"))), "invalid_memory_id");
    assert_eq!(code(line("m", Some(" "))), "empty_text");
    assert_eq!(code(line("m", None)), "memory_not_found");
    assert_eq!(
        code(MemoryLine {
            kind: Some(MemoryKind::Code),
            ..line("m", Some("x"))
        }),
        "code_needs_anchors"
    );
    assert_eq!(
        code(anchored("m", Some("x"), "/etc/passwd", "root")),
        "file_must_be_relative"
    );
    assert_eq!(
        code(anchored("m", Some("x"), "../a", "root")),
        "file_must_be_relative"
    );
    assert_eq!(code(anchored("m", Some("x"), "a", " ")), "invalid_fragment");
    assert_eq!(
        code(MemoryLine {
            until: Some("soon".into()),
            ..line("m", Some("x"))
        }),
        "invalid_until"
    );
}
