use super::*;
use serde_json::json;

const OWN: &str = "user-owner";
const DOT: &str = "dot-member";

fn ask(id: &str, question: &str, options: Value) -> Value {
    json!({"id": id, "account_user_id": DOT, "deleted_at": null,
        "content": {"text": question, "ask_question": {"question": question, "options": options}}})
}

fn said(id: &str, content: Value) -> Value {
    json!({"id": id, "account_user_id": OWN, "deleted_at": null, "content": content})
}

fn unknown(question: &str, fields: &[&str]) -> Picker {
    Picker { unknown: true, unknown_fields: fields.iter().map(|f| (*f).into()).collect(), ..open(question, &[]) }
}

fn open(question: &str, options: &[&str]) -> Picker {
    Picker { question: question.into(), options: options.iter().map(|o| (*o).into()).collect(), open: true, chosen: None, unknown: false, unknown_fields: Vec::new() }
}

#[test]
fn reads_the_options_of_a_picker() {
    let cases = [
        ("plain strings", json!(["Blue", "Green"]), Some(vec!["Blue", "Green"])),
        ("labelled objects", json!([{"label": "Blue"}, {"label": "Green"}]), Some(vec!["Blue", "Green"])),
        ("no options", json!([]), None),
        ("an empty option", json!(["Blue", ""]), None),
        ("a repeated option", json!(["Blue", "Blue"]), None),
        ("more than six", json!(["1", "2", "3", "4", "5", "6", "7"]), None),
        ("not a list", json!("Blue"), None),
    ];
    for (name, options, expected) in cases {
        let got = pickers(&[ask("q1", "Which colour?", options)], OWN);
        // A shape that does not read is still the Dot's question: read-only, no options.
        let want = Some(expected.map_or_else(|| unknown("Which colour?", &[]), |o| open("Which colour?", &o)));
        assert_eq!(got.get("q1").cloned(), want, "{name}");
    }
}

#[test]
fn only_the_dot_asks_and_a_question_needs_text() {
    let mine = json!({"id": "q1", "account_user_id": OWN, "deleted_at": null,
        "content": {"ask_question": {"question": "Mine?", "options": ["A", "B"]}}});
    let blank = ask("q2", " ", json!(["A", "B"]));
    let deleted = {
        let mut row = ask("q3", "Gone?", json!(["A", "B"]));
        row["deleted_at"] = json!("2026-12-29T00:00:00Z");
        row
    };
    let got = pickers(&[mine, blank, deleted], OWN);
    assert_eq!(got.keys().collect::<Vec<_>>(), vec!["q2"], "only the Dot asks, a deleted row asks nothing");
    assert_eq!(got["q2"], unknown(UNKNOWN_TEXT, &[]), "a question without text is shown with a stand-in text");
}

#[test]
fn a_pressed_option_closes_exactly_its_picker() {
    let items = [
        ask("q1", "First?", json!(["A", "B"])),
        ask("q2", "Second?", json!(["C", "D"])),
        said("r1", json!({"ask_question_response": {"message_id": "q1", "selected_index": 1}})),
    ];
    let got = pickers(&items, OWN);
    assert_eq!(got["q1"], Picker { open: false, chosen: Some(1), ..open("First?", &["A", "B"]) });
    assert_eq!(got["q2"], open("Second?", &["C", "D"]));
}

#[test]
fn an_answer_recorded_on_the_picker_itself_closes_it() {
    let mut row = ask("q1", "First?", json!(["A", "B"]));
    row["content"]["ask_question"]["selected_index"] = json!(0);
    assert_eq!(pickers(&[row], OWN)["q1"], Picker { open: false, chosen: Some(0), ..open("First?", &["A", "B"]) });
}

#[test]
fn typed_text_closes_only_the_newest_open_picker() {
    let items = [
        ask("q1", "First?", json!(["A", "B"])),
        ask("q2", "Second?", json!(["C", "D"])),
        said("t1", json!({"text": "neither, thanks"})),
    ];
    let got = pickers(&items, OWN);
    assert!(got["q1"].open);
    assert_eq!(got["q2"], Picker { open: false, ..open("Second?", &["C", "D"]) });
}

#[test]
fn text_before_a_picker_does_not_answer_it() {
    let items = [said("t1", json!({"text": "hello"})), ask("q1", "First?", json!(["A", "B"]))];
    assert!(pickers(&items, OWN)["q1"].open);
}

#[test]
fn a_response_to_an_unknown_or_out_of_range_option_changes_nothing() {
    let items = [
        ask("q1", "First?", json!(["A", "B"])),
        said("r1", json!({"ask_question_response": {"message_id": "q1", "selected_index": 5}})),
        said("r2", json!({"ask_question_response": {"message_id": "elsewhere", "selected_index": 0}})),
    ];
    assert!(pickers(&items, OWN)["q1"].open);
}

#[test]
fn an_unknown_shape_is_a_read_only_question_with_its_text_and_field_names_only() {
    let row = |id: &str, content: Value| json!({"id": id, "account_user_id": DOT, "deleted_at": null, "content": content});
    let cases = [
        ("text from the page", row("q1", json!({"ask_question": {"question": "Odd?", "options": null, "fields": ["choices", "prompt"]}})),
            unknown("Odd?", &["choices", "prompt"])),
        ("text of the message", row("q2", json!({"text": "Said?", "ask_question": {"fields": ["x"]}})), unknown("Said?", &["x"])),
        ("no text at all", row("q3", json!({"ask_question": {}})), unknown(UNKNOWN_TEXT, &[])),
        ("bad field names dropped", row("q4", json!({"text": "T", "ask_question": {"fields": ["ok_1", "no-dash", "", 5]}})), unknown("T", &["ok_1"])),
        ("not an object", row("q5", json!({"text": "T", "ask_question": "raw"})), unknown("T", &[])),
    ];
    for (name, item, want) in cases {
        let id = item["id"].as_str().unwrap().to_owned();
        assert_eq!(pickers(std::slice::from_ref(&item), OWN).get(&id), Some(&want), "{name}");
    }
    let closed = pickers(&[row("q1", json!({"ask_question": {"fields": []}})), said("t1", json!({"text": "answered in words"}))], OWN);
    assert!(!closed["q1"].open, "typed text closes an unknown picker like any other");
    assert!(pickers(&[row("q1", json!({"text": "plain"}))], OWN).is_empty(), "no ask_question, no picker");
}
