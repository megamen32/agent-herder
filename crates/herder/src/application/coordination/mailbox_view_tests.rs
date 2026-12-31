use super::*;
use crate::application::coordination::channel::fold;

#[test]
fn role_preview_only_shows_unread_important_letters_for_the_holder() {
    let channel = fold(r#"{"type":"address","from":"owner","name":"coordinator","kind":"role","holder":"lead","untilMs":9000,"atMs":100}
{"from":"worker","to":["lead"],"text":"urgent","tag":"important"}
{"from":"worker","to":["other"],"text":"other","tag":"important"}
{"from":"worker","to":["lead"],"text":"update","tag":"report"}"#);
    assert_eq!(seqs(&role_preview(&channel, "coordinator", 50, 200)), vec![1]);
    assert_eq!(seqs(&role_preview(&channel, "coordinator", 50, 200)), vec![1]);
}

fn seqs(view: &Value) -> Vec<u64> {
    let posts = view["posts"].as_array().unwrap();
    posts.iter().map(|p| p["seq"].as_u64().unwrap()).collect()
}

#[test]
fn compact_members_keeps_live_ids_and_counts_the_rest() {
    let channel = fold(
        r#"{"type":"join","from":"live","session":"codex:1"}
{"type":"join","from":"idle"}
{"type":"join","from":"empty","session":""}"#,
    );
    assert_eq!(
        compact_members(channel.members.values()),
        json!({"live":["live"],"other":2})
    );
}

fn ask(me: Option<&str>, cursor: Option<u64>, limit: usize) -> Ask<'_> {
    Ask {
        me,
        cursor,
        limit,
        ..Ask::default()
    }
}

#[test]
fn cursor_unread_and_limit() {
    let channel = fold(
        "{\"from\":\"a\",\"text\":\"m0\"}\n{\"from\":\"b\",\"text\":\"m1\"}\n{\"from\":\"a\",\"text\":\"m2\"}\n",
    );
    let view = |ask| read_view(&channel, ask, 0);
    assert_eq!(seqs(&view(ask(None, None, 50))), [1, 2, 3]);
    assert_eq!(view(ask(None, None, 50))["cursor"], 3);
    assert_eq!(seqs(&view(ask(None, Some(1), 50))), [2, 3]);
    // b answered without reading m0: it must still be shown.
    assert_eq!(seqs(&view(ask(Some("b"), None, 50))), [1, 3]);
    let paged = view(ask(Some("c"), None, 2));
    assert_eq!(seqs(&paged), [1, 2], "a backlog is paged oldest first");
    assert_eq!(paged["cursor"], 2);
    assert_eq!(paged["truncated"], true);
    let jump = ask(Some("c"), Some(2), 50);
    let skipped = read_line(&channel, jump, &view(jump), 0, "t");
    assert_eq!(skipped, None, "skipped letters stay unread");
    let last = view(ask(None, None, 2));
    assert_eq!(seqs(&last), [2, 3], "the newest letters are kept");
    assert_eq!(last["truncated"], true);
}

#[test]
fn newest_ignores_a_lagging_cursor() {
    let channel = fold(
        "{\"from\":\"a\",\"text\":\"m1\"}\n{\"from\":\"a\",\"text\":\"m2\"}\n{\"from\":\"a\",\"text\":\"m3\"}\n{\"from\":\"a\",\"text\":\"m4\"}\n",
    );
    let newest = Ask { newest: true, ..ask(Some("reader"), Some(1), 2) };
    let view = read_view(&channel, newest, 0);
    assert_eq!(seqs(&view), [3, 4], "{view}");
    assert_eq!(view["cursor"], 4);
    assert_eq!(read_line(&channel, newest, &view, 0, "t"), None,
        "skipped unread letters must remain recoverable");
}

#[test]
fn a_cursor_after_given_letters_and_letters_to_others_marks_what_it_shows() {
    let lines = |given: &str, to: &str| {
        fold(&format!(
            r#"{{"from":"a","text":"m1","to":["c"]}}
{{"type":"wake","from":"c","upTo":1,"atMs":5{given}}}
{{"from":"a","text":"m2"{to}}}
{{"from":"a","text":"m3","to":["c"]}}"#
        ))
    };
    let marks = |channel: &Channel| {
        let after = ask(Some("c"), Some(2), 50);
        read_line(channel, after, &read_view(channel, after, 0), 0, "t").is_some()
    };
    assert!(marks(&lines(r#","given":[1]"#, r#","to":["b"]"#)));
    assert!(!marks(&lines("", r#","to":["b"]"#)), "letter 1 was only named");
    assert!(!marks(&lines(r#","given":[1]"#, "")), "letter 2 is for everyone");
}

/// 1 log, 2 plain, 3 report to b, 4 log, 5 question, 6 plan, which is a log.
fn tagged() -> Channel {
    let line = |tag: &str, to: &str| format!("{{\"from\":\"a\",\"text\":\"x\"{tag}{to}}}\n");
    let tag = |name: &str| format!(",\"tag\":\"{name}\"");
    fold(
        &[
            line(&tag("log"), ""),
            line("", ""),
            line(&tag("отчёт"), ",\"to\":[\"b\"]"),
            line(&tag("log"), ""),
            line(&tag("вопрос"), ""),
            line(&tag("план"), ""),
        ]
        .concat(),
    )
}

#[test]
fn reports_and_logs_fold_unless_they_call_for_me() {
    let channel = tagged();
    let mine = read_view(&channel, ask(Some("b"), None, 50), 0);
    assert_eq!(seqs(&mine), [2, 3, 5]);
    assert_eq!(
        mine["folded"],
        json!({"count":3,"tags":{"log":3},"open":{"cursor":0,"tags":["log"]}})
    );
    assert_eq!(mine["cursor"], 6, "folded letters count as read");
    let other = read_view(&channel, ask(Some("c"), None, 50), 0);
    assert_eq!(seqs(&other), [2, 5]);
    assert_eq!(other["folded"]["tags"], json!({"report":1,"log":3}));
    let everything = Ask {
        all: true,
        ..ask(Some("c"), None, 50)
    };
    let everything = read_view(&channel, everything, 0);
    assert_eq!(seqs(&everything), [1, 2, 3, 4, 5, 6]);
    assert!(everything["folded"].is_null());
}

#[test]
fn folded_letters_take_no_place_on_a_page() {
    let channel = tagged();
    let first = read_view(&channel, ask(Some("c"), None, 1), 0);
    assert_eq!(seqs(&first), [2]);
    assert_eq!(first["cursor"], 4, "stops before the next full letter");
    assert_eq!(first["truncated"], true);
    let newest = read_view(&channel, ask(None, None, 1), 0);
    assert_eq!(seqs(&newest), [5]);
    assert_eq!(newest["folded"]["count"], 1);
}

#[test]
fn a_page_is_bounded_by_size_but_never_empty() {
    let half = PAGE_BYTES / 2;
    let count = |sizes: &[usize], limit| fitting(sizes.iter().copied(), limit);
    assert_eq!(count(&[half, half, 1], 9), 2);
    assert_eq!(count(&[1, 1, 1], 2), 2);
    assert_eq!(count(&[PAGE_BYTES * 2, 1], 9), 1);
    assert_eq!(count(&[1, 1], 9), 2);
}

#[test]
fn a_reader_is_introduced_once_or_on_request() {
    let channel = fold(
        "{\"from\":\"a\",\"text\":\"x\"}\n{\"type\":\"read\",\"from\":\"b\",\"upTo\":1}\n",
    );
    for (me, help, expected) in [
        (None, false, true),
        (Some("new"), false, true),
        (Some("b"), false, false),
        (Some("b"), true, true),
    ] {
        assert_eq!(needs_introduction(&channel, me, help), expected, "{me:?} {help}");
    }
}

#[test]
fn mine_keeps_the_important_and_what_calls_for_me() {
    let line = |rest: &str| format!("{{\"from\":\"a\",\"text\":\"x\"{rest}}}\n");
    let lines = ["", ",\"tag\":\"important\"", ",\"to\":[\"b\"]", ",\"tag\":\"question\""];
    let channel = fold(&lines.map(line).concat());
    let mine = Ask {
        mine: true,
        ..ask(Some("b"), None, 50)
    };
    let view = read_view(&channel, mine, 0);
    assert_eq!(seqs(&view), [2, 3]);
    assert_eq!(view["folded"]["open"], json!({"cursor":0,"all":true}));
    assert_eq!(view["cursor"], 4);
}

#[test]
fn opening_by_tag_shows_read_letters_and_marks_nothing() {
    let channel = tagged();
    let open = Ask {
        tags: &[Tag::Log],
        ..ask(Some("c"), None, 2)
    };
    let view = read_view(&channel, open, 0);
    assert_eq!(seqs(&view), [4, 6]);
    assert_eq!(read_line(&channel, open, &view, 0, "t"), None);
}
