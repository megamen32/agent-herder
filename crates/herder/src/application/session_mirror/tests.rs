use super::*;
#[test]
fn routing_and_receipts() {
    let sessions = [Session {
        session_ref: "s".into(),
        title: "A".into(),
    }];
    assert!(route(Place::default(), &sessions, &[]).is_some());
    assert!(
        route(
            Place {
                topic: Some(4),
                ..Default::default()
            },
            &sessions,
            &[]
        )
        .is_none()
    );
    assert_eq!(
        receipt(&json!({"native_receipt":{"message_id":"m"}})),
        Ok(Some("m".into()))
    );
    assert!(receipt(&json!({"effect":"unknown"})).is_err());
    assert!(receipt(&json!({"effect":"none"})).is_err());
}
use serde_json::json;
#[test]
fn history() {
    let mut t = Topic::default();
    let page = json!({"messages":[{"id":"1","role":"user","text":"hello"},{"id":"2","role":"assistant","text":"draft"}],"ended_message_ids":[]});
    assert_eq!(
        changes(&t, &page, false, false, None).unwrap(),
        vec![("2".into(), String::new())]
    );
    for (cursor, present) in [(None, false), (Some(""), false), (Some("0"), false), (Some("1"), true)] {
        t.last = cursor.map(str::to_owned);
        assert_eq!(page_contains_cursor(&t, &page), present, "{cursor:?}");
    }
    t.last = Some("0".into());
    assert!(changes(&t, &page, false, false, None).is_none());
    assert_eq!(
        changes(&t, &page, false, true, None).unwrap()[0].1,
        "…часть сообщений пропущена\nВы: hello"
    );
    t.last = Some("1".into());
    assert!(changes(&t, &page, false, false, None).unwrap().is_empty());
    let mut page = page;
    page["ended_message_ids"] = json!(["2"]);
    assert_eq!(changes(&t, &page, false, false, None).unwrap()[0].1, "draft");
    t.last = Some(String::new());
    t.pairs.push(Pair {
        telegram: 1,
        native: None,
        text: Some("hello".into()),
    });
    assert_eq!(changes(&t, &page, false, false, None).unwrap()[0].1, "");
    page["messages"][0]["text"] = json!("Mail in herder (пастух), topic abc");
    assert_eq!(changes(&t, &page, false, false, None).unwrap()[0].1, "");
    assert!(
        changes(&t, &page, true, false, None).unwrap()[0]
            .1
            .starts_with("Вы:")
    );
}
#[test]
fn replies() {
    let mut t = Topic::default();
    t.record(Pair {
        telegram: 3,
        native: Some("id".into()),
        text: None,
    });
    assert_eq!(
        message(
            &t,
            &json!({"reply_to_message":{"message_id":3,"text":"old"},"text":"yes"})
        ),
        "> old\n\nyes"
    );
}
#[test]
fn place_access() {
    let p = Place {
        chat: 1,
        topic: Some(2),
        private: true,
    };
    let group = Place { chat: -5, private: false, ..p };
    use Access::*;
    for (place, sender, access, expected) in [
        (p,1,Closed,true),(p,2,All,false),(group,2,Closed,false),
        (group,2,Addressed(false),false),(group,2,Addressed(true),true),
        (group,2,All,true),(group,2,Manage,false),(group,1,Manage,true),
    ] {
        let mut m=json!({"from":{"id":sender}});
        assert_eq!(allowed(place,&m,1,access),expected);
        m["from"]["is_bot"]=json!(true);
        assert!(!allowed(place,&m,1,access));
        m["from"]["is_bot"]=json!(false);
        m["sender_chat"]=json!({"id":-2});
        assert!(!allowed(place,&m,1,access));
    }
}
#[test]
fn an_answer_without_proof_of_its_end_waits_one_look() {
    // A ChatGPT Dot never proves an end: `ended_message_ids` is always [] there.
    let t = Topic { last: Some("0".into()), ..Default::default() };
    let page = |ended: Value, rows: &[(&str, &str, &str)]| {
        let rows: Vec<_> = std::iter::once(&("0", "user", "q")).chain(rows)
            .map(|(id, role, text)| json!({"id":id,"role":role,"text":text})).collect();
        json!({"messages":rows,"ended_message_ids":ended})
    };
    let one = [("1", "assistant", "part")];
    let two = [("1", "assistant", "part"), ("2", "assistant", "more")];
    let seen = |id: &str, text: &str| Some((id.to_owned(), text.to_owned()));
    for (case, page, before, expected) in [
        ("first look", page(json!([]), &one), None, vec![]),
        ("still growing", page(json!([]), &one), seen("1", "pa"), vec![]),
        ("the same a look later", page(json!([]), &one), seen("1", "part"), vec!["part"]),
        ("another row was newest", page(json!([]), &one), seen("0", "part"), vec![]),
        ("one follows it", page(json!([]), &two), None, vec!["part"]),
        ("proved", page(json!(["1"]), &one), None, vec!["part"]),
        ("no such evidence here", page(Value::Null, &one), None, vec!["part"]),
    ] {
        let got: Vec<_> = changes(&t, &page, false, false, before.as_ref()).unwrap().into_iter().map(|r| r.1).collect();
        assert_eq!(got, expected, "{case}");
    }
}
#[test]
fn an_echo_is_known_by_its_words() {
    let mut t = Topic { last: Some("0".into()), ..Default::default() };
    t.record(Pair { telegram: 5, native: None, text: Some("> old\n\nyes".into()) });
    let page = json!({"messages":[{"id":"0"},{"id":"1","role":"user","text":"> old\nyes "}]});
    assert_eq!(changes(&t, &page, false, false, None).unwrap()[0].1, "");
    recognise(&mut t, "1", "> old\nyes ");
    assert_eq!((t.pairs[0].native.as_deref(), t.pairs[0].text.as_deref()), (Some("1"), None));
}
#[test]
fn only_a_busy_refusal_is_tried_again() {
    for (reason, tries, expected) in [
        ("scope_busy", 1, true), ("node_busy: later", 5, true), ("node_busy", 6, false),
        ("delivery_refused: not_sent", 1, false), ("delivery_blocked: busy", 1, false), ("outcome_unknown", 1, false),
    ] {
        assert_eq!(try_again(reason, tries), expected, "{reason}");
    }
}
#[test]
fn a_lost_message_is_found_after_the_cursor_only() {
    let user = |id: &str, text: &str| json!({"id":id,"role":"user","text":text});
    let page = json!({"messages":[user("1", "yes"), user("2", "yes "), json!({"id":"3","role":"assistant","text":"no"}), user("4", "yes")]});
    for (last, taken, body, expected) in [
        (Some("1"), None, "yes", Some("2")),
        (Some("1"), Some("2"), "yes", Some("4")),
        (Some("1"), None, "no", None),
        (Some("4"), None, "yes", None),
        (Some(""), None, "yes", Some("1")),
        (Some("gone"), None, "yes", None),
        (None, None, "yes", None),
    ] {
        let mut t = Topic { last: last.map(str::to_owned), ..Default::default() };
        t.pairs.extend(taken.map(|id: &str| Pair { telegram: 1, native: Some(id.into()), text: None }));
        assert_eq!(landed(&t, &page, body).as_deref(), expected, "{last:?} {taken:?} {body}");
    }
    for (seconds, read, expected) in [(179, true, true), (180, true, false), (180, false, true), (900, false, false)] {
        assert_eq!(keep_looking(std::time::Duration::from_secs(seconds), read), expected, "{seconds} {read}");
    }
}
#[test]
fn formatting() {
    for (source, expected) in [
        ("**a** *b* `<` [z](https://a) &", "<b>a</b> <i>b</i> <code>&lt;</code> <a href=\"https://a\">z</a> &amp;"),
        ("```rust\nlet a_b = 1;\n```\nend", "<pre>let a_b = 1;</pre>\nend"),
        ("snake_case_name и __init__", "snake_case_name и __init__"),
        ("* один\n* два *три*\n  - _да_", "• один\n• два <i>три</i>\n  • <i>да</i>"),
        ("## Итог: **да**", "<b>Итог: <b>да</b></b>"),
        ("**файл `a_b`**", "<b>файл <code>a_b</code></b>"),
        ("2 * 3 * 4, ``` и [x](y)", "2 * 3 * 4, ``` и [x](y)"),
    ] {
        assert_eq!(chunks(source)[0].1, expected, "{source}");
    }
}
#[test]
fn long_texts_are_cut_between_lines_and_lose_nothing() {
    let units = |s: &str| s.encode_utf16().count();
    let emoji = chunks(&"💡".repeat(5000));
    assert!(emoji.len() == 3 && emoji.iter().all(|x| units(&x.0) <= 4096));
    let lines = "строка со словами\n".repeat(600);
    let parts = chunks(&lines);
    assert!(parts.iter().all(|x| units(&x.0) <= 4096 && x.0.ends_with('\n')));
    assert_eq!(parts.iter().map(|x| x.0.as_str()).collect::<String>(), lines);
    let code = chunks(&format!("```\n{}```", "let x = 1;\n".repeat(900)));
    assert!(code.len() > 1 && code.iter().all(|x| units(&x.0) <= 4096 && x.1.starts_with("<pre>") && x.1.ends_with("</pre>")));
    assert!(chunks(" \n ").is_empty());
}

#[test]
fn an_open_dot_picker_is_left_to_the_questions_page() {
    let t = Topic { last: Some("0".into()), ..Default::default() };
    let picker = |open: bool| json!({"question":"Which?","options":["A","B"],"open":open});
    let page = json!({"messages":[
        {"id":"0","role":"user","text":"start"},
        {"id":"1","role":"assistant","text":"Which?","question":picker(true)},
        {"id":"2","role":"assistant","text":"Done?","question":picker(false)},
        {"id":"3","role":"assistant","text":"plain"}],"ended_message_ids":["1","2","3"]});
    assert_eq!(
        changes(&t, &page, false, false, None).unwrap(),
        vec![("1".into(), String::new()), ("2".into(), "Done?".into()), ("3".into(), "plain".into())]
    );
}

#[test]
fn voice_transcript_reaches_the_session_as_text() {
    let t = Topic::default();
    let voice = json!({"voice":{"file_id":"voice-1"},"transcript":"распознанный текст"});
    assert_eq!(message(&t, &voice), "распознанный текст");
}

#[test]
fn a_caption_precedes_a_voice_transcript() {
    let t = Topic::default();
    let voice = json!({"caption":"Слушай это","transcript":"распознанная фраза"});
    assert_eq!(message(&t, &voice), "Слушай это\nраспознанная фраза");
}
