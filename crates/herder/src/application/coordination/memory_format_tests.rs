use super::*;
use crate::application::coordination::memory_record::Bound;

#[test]
fn identifies_one_project_and_disallows_unsafe_names() {
    for (origin, checkout, expected) in [
        (
            Some("https://host/a/Example.git"),
            "/work/copy",
            Some("example"),
        ),
        (Some("git@host:Example.git"), "/work/copy", Some("example")),
        (
            Some("git@host:a/Example.git"),
            "/work/copy",
            Some("example"),
        ),
        (None, "/work/Primary", Some("primary")),
        (None, "/work/..hidden", None),
        (Some("git@host:README.git"), "/work/copy", None),
    ] {
        assert_eq!(
            project_name(origin, Path::new(checkout)).as_deref(),
            expected
        );
    }
    for id in [
        "../../x", ".hidden", "MEMORY", "memory", "README", "readme", "a/b", "A", "",
    ] {
        assert!(!valid_name(id), "{id}");
    }
    assert!(valid_name("a-1_example.v2"));
}

#[test]
fn delimiters_are_full_lines_and_both_shapes_keep_foreign_metadata() {
    for front in [
        "name: title---one\ndescription: hand-written\nextra: [a, b]",
        "metadata:\n  name: title---one\n  description: hand-written\n  extra: [a, b]",
    ] {
        let doc = parse_document(&format!("---\r\n{front}\r\n---\r\n\r\nold\n---\nend")).unwrap();
        assert_eq!(doc.body.trim(), "old\n---\nend");
        let mut memory = memory_from_document(&doc, "sample").unwrap();
        memory.anchors = vec![Bound {
            file: "a.rs".into(),
            fragments: vec!["open\n---\nfinish".into()],
        }];
        memory.text = "updated---body".into();
        let fields = record_fields(Some(doc.fields), &memory, "2026-12-30").unwrap();
        let rendered = render_document(&fields, &memory.text).unwrap();
        let reloaded = parse_document(&rendered).unwrap();
        assert_eq!(memory_from_document(&reloaded, "sample").unwrap(), memory);
        assert_eq!(
            index_line(&fields, "sample.md"),
            "- [title---one](sample.md): hand-written"
        );
        assert!(value(&fields, "extra").unwrap().is_sequence());
    }
    for malformed in [
        "not a memory",
        "intro\n---\na: b\n---",
        "---\na: b\n--- trailing",
        "---\n- a\n---",
    ] {
        assert!(parse_document(malformed).is_err());
    }
}

#[test]
fn index_changes_only_matching_lines() {
    let before = b"# heading\r\nManual \xff notes\r\n- [No metadata](plain.md): keep\n- [Old](a.md): old\r\nfooter";
    let line = "- [New](a.md): new";
    let after = b"# heading\r\nManual \xff notes\r\n- [No metadata](plain.md): keep\n- [New](a.md): new\r\nfooter";
    assert_eq!(edit_index(before, "a.md", Some(line)), after);
    assert_eq!(
        edit_index(after, "a.md", None),
        b"# heading\r\nManual \xff notes\r\n- [No metadata](plain.md): keep\nfooter"
    );
    assert_eq!(
        edit_index(b"footer", "a.md", Some(line)),
        b"footer\n- [New](a.md): new\n"
    );
    assert_eq!(edit_index(before, "absent.md", None), before);
    assert_eq!(linked_file("- [x](../private.md): no"), None);
    assert_eq!(linked_file("- [x](a.md): [y](b.md)"), Some("a.md"));
    assert_eq!(
        linked_file(r"- [x\](title)](a.md): description"),
        Some("a.md")
    );
}

#[test]
fn brief_prefers_project_and_bounds_a_long_common_index() {
    let row = |date, title: &str| (date, std::time::SystemTime::UNIX_EPOCH, title.to_owned());
    let own = vec![
        row(20261201, "old project"),
        row(20261202, "recent project"),
    ];
    let common = (0..120)
        .map(|i| row(20261203 + i, &format!("common {i:03} {}", "ф".repeat(80))))
        .collect();
    let brief = render_brief("example", own, common, 8000);
    assert!(brief.starts_with("project: example\nrecent project\nold project\ncommon 119"));
    assert!(brief.chars().count() <= 8000);
    assert!(!brief.contains("common 000"));
    assert!(render_brief("example", vec![], vec![], 3).chars().count() <= 3);
    assert_eq!(date_key("2026-12-30T06:32:12Z"), 20261230);
    assert_eq!(date_key("not a date"), 0);
}

#[test]
fn the_index_and_the_readme_are_no_records_in_any_spelling() {
    for id in ["MEMORY", "memory", "README", "Readme"] {
        assert!(reserved(id), "{id}");
    }
    assert!(!reserved("memory-files"));
}

#[test]
fn an_unquoted_colon_in_a_hand_written_value_is_no_reason_to_skip_the_file() {
    let front = "name: Mac M1: restart freely\ndescription: rule: ask nobody # really\ntags: [a, b]\nmetadata:\n  source: note: 7 \"quoted\" \\ back\ntype: project # note: kept a comment";
    let doc = parse_document(&format!("---\n{front}\n---\n\nbody\n")).unwrap();
    assert_eq!(value(&doc.fields, "name").unwrap().as_str(), Some("Mac M1: restart freely"));
    assert_eq!(value(&doc.fields, "description").unwrap().as_str(), Some("rule: ask nobody # really"));
    assert_eq!(value(&doc.fields, "source").unwrap().as_str(), Some("note: 7 \"quoted\" \\ back"));
    assert!(value(&doc.fields, "tags").unwrap().is_sequence());
    assert_eq!(value(&doc.fields, "type").unwrap().as_str(), Some("project"));
    assert!(parse_document("---\n- a\n---").is_err());
    assert!(parse_document("---\na: [open\n---").is_err());
}
