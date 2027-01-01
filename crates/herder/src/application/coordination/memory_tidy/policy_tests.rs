use super::*;
use serde_json::json;

pub(super) fn record(name: &str, body: &str, protected: bool) -> String {
    format!(
        "---\nname: {name}\ndescription: historical detail\nowner_decision: {protected}\n\
        type: project\nmodified: 2026-12-27\n---\n{body}\n"
    )
}

pub(super) fn files() -> Files {
    let mut files: Files = (0..5)
        .map(|id| {
            let name = format!("record-{id}");
            (
                format!("{name}.md"),
                record(&name, &format!("old fact {id}"), id == 0),
            )
        })
        .collect();
    files.insert(
        INDEX.to_owned(),
        "# Notes\n\n- [old](record-1.md): old info\n".to_owned(),
    );
    files
}

pub(super) fn evidence() -> Vec<Evidence> {
    vec![Evidence {
        link: "https://agent.example/#/session/codex%3As?turn=m".into(),
        at: 1_798_600_000_000,
        owner: true,
        text: "Owner message".into(),
    }]
}

pub(super) fn proposal(value: Value) -> Vec<Change> {
    serde_json::from_value(value).unwrap()
}

#[test]
fn ten_distinct_record_changes_and_a_full_day_are_both_required() {
    for (elapsed, changed, expected) in [(DAY - 1, 10, false), (DAY, 9, false), (DAY, 10, true)] {
        assert_eq!(due(100 + elapsed, 100, changed), expected);
    }
    let before = BTreeMap::from([
        ("a.md".into(), "one".into()),
        ("b.md".into(), "previous".into()),
    ]);
    let after = BTreeMap::from([("a.md".into(), "two".into()), ("c.md".into(), "new".into())]);
    assert_eq!(changed_records(&before, &after), 3);
}

#[test]
fn rejects_burst_deletes_unknown_paths_secrets_and_legacy_owner_decisions() {
    for actions in [
        json!([{"op":"delete","file":"record-1.md","reason":"closed"},
               {"op":"delete","file":"record-2.md","reason":"closed"}]),
        json!([{"op":"delete","file":"record-0.md","reason":"closed"}]),
        json!([{"op":"delete","file":"absent.md","reason":"closed"}]),
        json!([{"op":"delete","file":"../record-1.md","reason":"closed"}]),
        json!([{"op":"delete","file":"record-1.md","reason":"Bearer EXAMPLE0000000000"}]),
    ] {
        assert!(validate(
            &files(),
            &evidence(),
            &proposal(actions),
            true,
            "2026-12-30"
        )
        .is_err());
    }
    let mut files = files();
    files.insert(
        "record-1.md".into(),
        "---\nname: legacy\ntype: project\n---\nLegacy decision.\n".into(),
    );
    let delete = proposal(json!([{"op":"delete","file":"record-1.md","reason":"old"}]));
    assert!(validate(&files, &[], &delete, true, "2026-12-30").is_err());
    assert!(secret_shaped("-----BEGIN OPENSSH PRIVATE KEY-----"));
    assert!(secret_shaped(
        "api_key = 'redacted-example-not-a-real-credential'"
    ));
    assert!(!secret_shaped("Use the name of the secret in the vault."));
}

#[test]
fn fills_replaces_and_rebuilds_only_affected_index_rows() {
    let actions = proposal(json!([
        {"op":"delete","file":"record-1.md","reason":"proof of completed temporary task"},
        {"op":"add","file":"new.md","reason":"durable lesson","fact":{
            "title":"New trap","description":"summary","body":"Wrong route uses a fixture", "kind":"trap","source":0}},
        {"op":"rewrite","file":"record-0.md","reason":"the owner changed the policy","fact":{
            "title":"record-0","description":"new policy","body":"Use the new route","kind":"decision","source":0}}
    ]));
    let files = files();
    let evidence = evidence();
    let plan = validate(&files, &evidence, &actions, true, "2026-12-30").unwrap();
    assert_eq!(
        plan.counts,
        Counts {
            added: 1,
            rewritten: 1,
            deleted: 1
        }
    );
    let index = plan.edits[INDEX].after.as_deref().unwrap();
    assert!(!index.contains("record-1.md"));
    assert!(index.contains("[New trap](new.md): summary") && index.starts_with("# Notes"));
    assert!(plan.edits["record-0.md"]
        .after
        .as_ref()
        .unwrap()
        .contains(&evidence[0].link));
    assert!(validate(&files, &evidence, &actions, false, "2026-12-30").is_err());
    let mut evidence = evidence;
    evidence[0].at = 1;
    assert!(validate(&files, &evidence, &actions, true, "2026-12-30").is_err());
    evidence[0].owner = false;
    assert!(validate(&files, &evidence, &actions, true, "2026-12-30").is_err());
}

#[test]
fn index_must_stay_under_two_hundred_lines() {
    let mut files = files();
    files.insert(INDEX.into(), "unchanged\n".repeat(199));
    let actions = proposal(
        json!([{"op":"add","file":"new.md","reason":"durable lesson","fact":{
        "title":"New trap","description":"summary","body":"New trap","kind":"trap","source":0}}]),
    );
    assert!(validate(&files, &evidence(), &actions, false, "2026-12-30").is_err());
    assert!(validate(&files, &[], &actions, false, "2026-12-30").is_err());
}

#[test]
fn usage_and_model_context_do_not_make_secrets_or_unknown_anchors_into_evidence() {
    let mut files = files();
    files.insert(
        "secret.md".into(),
        record("secret", "Bearer EXAMPLE0000000000", false),
    );
    let anchored = record("anchor", "known fact", false).replace("type: project", "type: project\nanchors:\n  - file: src/lib.rs\n    fragments: [code]\n  - file: ../secret\n    fragments: [code]");
    files.insert("anchor.md".into(), anchored);
    let mut usage = BTreeMap::new();
    note_usage(
        &mut usage,
        &["record-0.md".into(), "../unrelated".into()],
        100,
    );
    note_usage(&mut usage, &["record-0.md".into()], 99);
    assert_eq!(
        usage["record-0.md"],
        Usage {
            count: 2,
            last_at: 100
        }
    );
    assert_eq!(code_anchors(&files)["anchor.md"].len(), 1);
    let rows = model_records(&files, &usage);
    assert!(!rows.iter().any(|row| row["file"] == "secret.md"));
    assert_eq!(bounded("æø", 3), "æ");
}
