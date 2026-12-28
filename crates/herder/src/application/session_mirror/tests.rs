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
        changes(&t, &page, false, false).unwrap(),
        vec![("2".into(), String::new())]
    );
    t.last = Some("0".into());
    assert!(changes(&t, &page, false, false).is_none());
    assert_eq!(
        changes(&t, &page, false, true).unwrap()[0].1,
        "…часть сообщений пропущена\nВы: hello"
    );
    t.last = Some("1".into());
    assert!(changes(&t, &page, false, false).unwrap().is_empty());
    let mut page = page;
    page["ended_message_ids"] = json!(["2"]);
    assert_eq!(changes(&t, &page, false, false).unwrap()[0].1, "draft");
    t.last = Some(String::new());
    t.pairs.push(Pair {
        telegram: 1,
        native: None,
        text: Some("hello".into()),
    });
    assert_eq!(changes(&t, &page, false, false).unwrap()[0].1, "");
    page["messages"][0]["text"] = json!("Mail in herder (пастух), topic abc");
    assert_eq!(changes(&t, &page, false, false).unwrap()[0].1, "");
    assert!(
        changes(&t, &page, true, false).unwrap()[0]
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
fn private_only() {
    let p = Place {
        chat: 1,
        topic: Some(2),
        private: true,
    };
    assert!(allowed(p, 1, 1));
    assert!(!allowed(p, 2, 1));
    assert!(!allowed(
        Place {
            private: false,
            ..p
        },
        1,
        1
    ));
}
#[test]
fn formatting() {
    assert_eq!(
        chunks("**a** *b* `<` ```x``` [z](https://a) &")[0].1,
        "<b>a</b> <i>b</i> <code>&lt;</code> <pre>x</pre> <a href=\"https://a\">z</a> &amp;"
    );
    assert!(chunks(&"💡".repeat(5000)).iter().all(|x| x.1.len() < 4096));
}
