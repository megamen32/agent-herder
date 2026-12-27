use super::*;
use serde_json::json;

const UUID: &str = "11111111-2222-4333-8444-555555555555";
const TAIL: &str = "0123456789abcdef0123456789abcdef";

const HEX64: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn table_only_a_dots_path_names_a_dot() {
    let ok = format!("/dots/{UUID}~{TAIL}");
    // The prefix is 64 hex digits on some accounts (pro100, 20.12), a UUID on others (maha).
    let hex = format!("/dots/{HEX64}~{TAIL}");
    for (path, expected) in [
        (ok.clone(), Some(format!("{UUID}~{TAIL}"))),
        (hex.clone(), Some(format!("{HEX64}~{TAIL}"))),
        ("/dots/home".to_owned(), None),
        (format!("/dots/{UUID}"), None),
        (format!("/dots/{UUID}~short"), None),
        (format!("/dots/{UUID}~{}", TAIL.to_uppercase()), None),
        (format!("/dots/{}~{TAIL}", &HEX64[1..]), None),
        (format!("/c/{UUID}"), None),
        (format!("/dots/{UUID}~{TAIL}/extra"), None),
        ("/".to_owned(), None),
    ] {
        assert_eq!(parse_path(&path).map(str::to_owned), expected, "{path}");
    }
}

#[test]
fn table_a_dot_is_a_session_that_maps_to_its_page_and_back() {
    for tbo in [format!("{UUID}~{TAIL}"), format!("{HEX64}~{TAIL}")] {
        let session = session_id(&tbo).unwrap();
        assert!(session.starts_with("dot_") && !session.contains('~'), "{session}");
        assert!(session.len() <= 128 && session.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_eq!(tbo_id(&session).as_deref(), Some(tbo.as_str()));
        assert!(is_session(&session));
        assert_eq!(path(&session), format!("/dots/{tbo}"));
        assert_eq!(remote_of_path(&path(&session)).as_deref(), Some(session.as_str()));
    }
    assert_eq!(session_id("nope~nope"), None);
    for other in [UUID, "dot_x_y", "dot_", &format!("dot_{UUID}")] {
        assert!(!is_session(other), "{other}");
    }
}

#[test]
fn table_classic_chats_keep_their_c_path() {
    assert_eq!(path(UUID), format!("/c/{UUID}"));
    for (page, expected) in [
        (format!("/c/{UUID}"), Some(UUID.to_owned())),
        ("/".to_owned(), None),
        ("/dots/home".to_owned(), None),
        ("/c/".to_owned(), None),
        ("/c/a~b".to_owned(), None),
        ("/space".to_owned(), None),
    ] {
        assert_eq!(remote_of_path(&page), expected, "{page}");
    }
}

#[test]
fn table_the_tbo_list_names_the_dots_primary_first() {
    let list = json!({"cursor": null, "items": [
        {"id": format!("{UUID}~{TAIL}"), "is_primary": false, "status": "active"},
        {"id": format!("{HEX64}~{TAIL}"), "is_primary": true, "status": "active"},
        {"id": format!("{HEX64}~{TAIL}"), "is_primary": true},
        {"id": "broken", "is_primary": true},
        {"id": format!("{UUID}~{}", "f".repeat(32)), "status": "deleted"},
    ]});
    assert_eq!(sessions(&list), vec![session_id(&format!("{HEX64}~{TAIL}")).unwrap(), session_id(&format!("{UUID}~{TAIL}")).unwrap()]);
    for bad in [json!({}), json!({"items": 3}), json!(null)] {
        assert!(sessions(&bad).is_empty(), "{bad}");
    }
}

#[test]
fn the_owner_comes_from_the_tbo_document() {
    assert_eq!(owner(&json!({"owner_account_user_id": "user-abc"})), Some("user-abc"));
    assert_eq!(owner(&json!({"owner_account_user_id": ""})), None);
    assert_eq!(owner(&json!({})), None);
}

#[test]
fn table_a_draft_in_the_composer_is_saved_not_refused() {
    use ComposerPlan::*;
    for (state, expected) in [
        (json!({"editors": 1, "text": ""}), Ready),
        (json!({"editors": 1, "text": "\n\u{200b} "}), Ready),
        (json!({"editors": 1, "text": null}), Ready),
        (json!({"editors": 1, "text": "someone typed\n"}), SaveDraft("someone typed".into())),
        (json!({"editors": 1, "text": "two\nlines"}), SaveDraft("two\nlines".into())),
        (json!({"editors": 0, "text": null}), Unavailable),
        (json!({"editors": 2, "text": ""}), Unavailable),
        (json!({}), Unavailable),
    ] {
        assert_eq!(composer_plan(&state), expected, "{state}");
    }
}

#[test]
fn table_a_draft_is_typed_again_only_while_the_composer_stays_empty() {
    let text = || ComposerPlan::SaveDraft("words".into());
    for (plan, typed, looks, expected) in [
        (ComposerPlan::Ready, 0, 0, DraftStep::Type),
        (ComposerPlan::Ready, 1, 0, DraftStep::Look),
        (ComposerPlan::Ready, 1, 2, DraftStep::Type),
        (ComposerPlan::Ready, 3, 1, DraftStep::Look),
        (ComposerPlan::Ready, 3, 2, DraftStep::Done(false)),
        (text(), 1, 0, DraftStep::Done(true)),
        (text(), 0, 0, DraftStep::Done(false)), // a person began to write meanwhile
        (ComposerPlan::Unavailable, 1, 0, DraftStep::Done(false)),
    ] {
        assert_eq!(draft_step(&plan, typed, looks), expected, "{plan:?} {typed} {looks}");
    }
}

#[test]
fn table_dots_lead_the_session_list_within_the_limit() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    for (dots, chats, limit, expected) in [
        (s(&["d"]), s(&["a", "b"]), 10, s(&["d", "a", "b"])),
        (s(&["d"]), s(&["a", "b"]), 2, s(&["d", "a"])),
        (s(&[]), s(&["a"]), 5, s(&["a"])),
        (s(&["d", "d"]), s(&["d", "a"]), 5, s(&["d", "a"])),
        (s(&["d"]), s(&[]), 0, s(&[])),
    ] {
        assert_eq!(with_dots(dots.clone(), chats.clone(), limit), expected, "{dots:?} {chats:?} {limit}");
    }
}

#[test]
fn table_a_failed_chat_listing_does_not_hide_the_dots() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(listing(s(&["d"]), Ok::<_, &str>(s(&["a"])), 5), Ok(s(&["d", "a"])));
    assert_eq!(listing(s(&["d"]), Err("cooldown"), 5), Ok(s(&["d"])));
    assert_eq!(listing(s(&[]), Err::<Vec<String>, _>("cooldown"), 5), Err("cooldown"));
    assert_eq!(listing(s(&[]), Ok::<_, &str>(s(&["a"])), 5), Ok(s(&["a"])));
}

#[test]
fn table_rendered_rows_become_a_transcript_without_blanks() {
    let rows = json!([
        {"id": "a", "own": true, "text": "hi"},
        {"id": "b", "own": false, "text": "hello"},
        {"id": "c", "own": false, "text": "  "},
        {"id": "", "own": true, "text": "x"},
        {"own": true, "text": "x"},
    ]);
    let got: Vec<_> = rendered(&rows).into_iter().map(|m| (m.id, m.role, m.text)).collect();
    assert_eq!(got, vec![("a".into(), Role::User, "hi".into()), ("b".into(), Role::Assistant, "hello".into())]);
    assert!(rendered(&json!(null)).is_empty());
}

#[test]
fn table_a_cursor_means_older_messages_were_left_out() {
    for (page, expected) in [
        (json!({"items": [], "prev_cursor": null, "next_cursor": null}), false),
        (json!({"items": []}), false),
        (json!({"prev_cursor": "abc"}), true),
        (json!({"next_cursor": "abc"}), true),
    ] {
        assert_eq!(more_before(&page), expected, "{page}");
    }
}

#[test]
fn table_the_receipt_is_the_new_own_row_with_the_sent_text() {
    let rows = json!([
        {"id": "old", "own": true, "text": "hello  there"},
        {"id": "dot1", "own": false, "text": "hello there"},
        {"id": "new", "own": true, "text": "hello\nthere "},
    ]);
    for (before, text, expected) in [
        (json!(["old"]), "hello there", Some("new")),
        (json!([]), "hello there", Some("old")),
        (json!(["old", "new"]), "hello there", None),
        (json!(["old"]), "other", None),
    ] {
        assert_eq!(receipt(&before, &rows, text).as_deref(), expected, "{before} {text}");
    }
    // The room draws markdown (live 26.12, pro100): the marks are not in the row; another message is still not ours.
    let sent = "**PR 12** is `red`, not `x != 1`:\n1. see [the log](https://a.example/x)\n- fix *.rs\n```sh\nls\n```\n> 2. take 3. again";
    let drawn = json!([{"id": "a", "own": true, "text": "PR 12 is red, `x = 1`: see the log fix *.rs ls"}, {"id": "b", "own": true, "text": "PR 12 is red, not x != 1:see the logfix *.rslstake 3. again"}]);
    assert_eq!(receipt(&json!([]), &drawn, sent).as_deref(), Some("b"));
    assert_eq!(receipt(&json!(["b"]), &drawn, sent), None);
    assert_eq!(receipt(&json!([]), &json!([{"id": "c", "own": true, "text": "PR"}, {"id": "d", "own": true, "text": "**"}]), sent), None);
    assert_eq!(receipt(&json!([]), &json!([{"id": "e", "own": true, "text": "do deploy"}]), "do not deploy"), None);
    // A row still under the page's client UUID is not the room's message yet.
    let pending = json!([{"id": "c00f2df6-5cf8-46ff-813b-81c88feb7d70", "own": true, "text": "x"}]);
    assert_eq!(receipt(&json!([]), &pending, "x"), None);
    let stored = json!([{"id": "room~room~CalpicoMessage~Sentinel_5a27", "own": true, "text": "x"}]);
    assert_eq!(receipt(&json!([]), &stored, "x").as_deref(), Some("room~room~CalpicoMessage~Sentinel_5a27"));
    assert_eq!(receipt(&json!([]), &json!({}), "x"), None);
    assert_eq!(receipt(&json!(null), &json!([{"id": "", "own": true, "text": "x"}]), "x"), None);
}

#[test]
fn a_new_own_row_confirms_a_rendered_uri_autolink_but_not_other_text() {
    let source = "> Fixture <demo:sample> arrived.";
    let rows = json!([
        {"id":"old","own":true,"text":"Fixture demo:sample arrived."},
        {"id":"other","own":false,"text":"Fixture demo:sample arrived."},
        {"id":"different","own":true,"text":"Fixture demo:other arrived."},
        {"id":"new","own":true,"text":"Fixture demo:sample arrived."},
    ]);
    assert_eq!(receipt(&json!(["old"]), &rows, source).as_deref(), Some("new"));
    assert_eq!(receipt(&json!(["old","new"]), &rows, source), None);
    // The secondary rendered-Markdown comparison ignores both angle brackets,
    // symmetrically with its existing punctuation rule.
    for (source, drawn) in [
        ("Compare 2 < 3", "Compare 2 3"),
        ("Compare 2 > 3", "Compare 2 3"),
        ("Fixture `<demo:sample>` arrived.", "Fixture demo:sample arrived."),
        (r"Fixture \<demo:sample> arrived.", "Fixture demo:sample arrived."),
    ] {
        assert_eq!(receipt(&json!([]), &json!([{"id":"new","own":true,"text":drawn}]), source).as_deref(), Some("new"), "{source}");
    }
    for (source, drawn) in [
        ("Fixture <demo:sample> arrived.", "Fixture demo:other arrived."),
        ("Compare 2 < 3", "Compare 2 4"),
    ] {
        assert_eq!(receipt(&json!([]), &json!([{"id":"wrong","own":true,"text":drawn}]), source), None, "{source}");
    }
}

#[test]
fn a_new_own_row_confirms_an_autolink_beside_inline_code() {
    let source = "> Fixture <demo:sample> beside `word`.";
    let rows = json!([
        {"id":"old","own":true,"text":"Fixture demo:sample beside word."},
        {"id":"foreign","own":false,"text":"Fixture demo:sample beside word."},
        {"id":"different","own":true,"text":"Fixture demo:other beside word."},
        {"id":"new","own":true,"text":"Fixture demo:sample beside word."},
    ]);
    assert_eq!(receipt(&json!(["old"]), &rows, source).as_deref(), Some("new"));
    assert_eq!(receipt(&json!(["old","new"]), &rows, source), None);
}

#[test]
fn the_room_id_comes_from_the_tbo_document_only() {
    assert_eq!(room_id(&json!({"messaging_room_id": TAIL})), Some(TAIL));
    assert_eq!(room_id(&json!({"messaging_room_id": "nope"})), None);
    assert_eq!(room_id(&json!({"id": TAIL})), None);
}

fn item(id: &str, author: &str, text: &str) -> Value {
    json!({"id": id, "created_at": "2026-12-19T14:00:01.500000Z", "role": "user", "account_user_id": author,
           "content": {"text": text, "attachments": []}, "deleted_at": null})
}

#[test]
fn overlapping_room_pages_keep_native_ids_once_in_oldest_first_order() {
    // Two adjacent older/newer pages overlap at the boundary. The public
    // projection must not present that native room message twice.
    let older = vec![item("m1","person","first"), item("m2","dot","second"), item("m3","person","boundary")];
    let newer = vec![item("m3","person","boundary"), item("m4","dot","last")];
    let page = json!({"items":older.into_iter().chain(newer).collect::<Vec<_>>(),
        "prev_cursor":null,"next_cursor":null});
    let rows = messages(&page,"person");
    let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids,["m1","m2","m3","m4"],"overlap must not duplicate native message IDs");
}

#[test]
fn saved_room_attachments_project_only_readable_file_metadata() {
    let mut named = item("m1", "person", "caption");
    named["content"]["attachments"] = json!([
        {"file":{"name":"fixture.txt","mime_type":"text/plain","download_url":"private-url","permission_set":{"secret":"private"}}},
        {"file":{"name":"fixture.png","mime_type":"image/png"}},
        {"file":{"name":"unknown.bin"}},
        {"file":{"name":7,"mime_type":"text/plain"}}, {}, null,
    ]);
    let page = json!({"items":[named,item("m2","dot","plain")]});
    let rows = messages(&page,"person");
    let files:Vec<_> = rows[0].attachments.iter().map(|f|(f.name.as_str(),f.mime_type.as_str())).collect();
    assert_eq!(files,[("fixture.txt","text/plain"),("fixture.png","image/png"),("unknown.bin","application/octet-stream")]);
    assert!(rows[1].attachments.is_empty());
    assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
    assert_eq!(rows[0].attachments.iter().map(|f|&f.id).collect::<std::collections::HashSet<_>>().len(),3);
    assert!(rows[0].attachments.iter().all(|file| !super::super::native::native_id(&file.id)), "display IDs must never be downloadable native IDs");
}

#[test]
fn captionless_file_rows_remain_visible_without_changing_unreadable_rows() {
    let mut named=item("file-only","person","ignored");
    named["content"]=json!({"attachments":[{"file":{"name":"only.txt","mime_type":"text/plain"}}]});
    let mut invalid=named.clone(); invalid["id"]=json!("invalid"); invalid["content"]["attachments"][0]["file"]["name"]=json!(7);
    let page=json!({"items":[named.clone(),invalid],"prev_cursor":null,"next_cursor":null});
    let rows=messages(&page,"person");
    assert_eq!(rows.len(),1);
    assert_eq!(rows[0].text,"");
    assert_eq!(rows[0].attachments[0].name,"only.txt");
    let tbo=format!("{HEX64}~{TAIL}");
    let doc=json!({"id":tbo,"messaging_room_id":TAIL,"owner_account_user_id":"person"});
    named["id"]=json!(format!("{TAIL}~file-only"));
    let strict=json!({"items":[named],"prev_cursor":null,"next_cursor":null});
    let FirstHistory::Page(history)=first_history(&tbo,&doc,&strict,20).unwrap() else {panic!("strict history must remain strict")};
    let visible=history.finish().unwrap().messages;
    assert_eq!(visible.len(),1);
    assert_eq!(visible[0].attachments[0].name,"only.txt");
}

#[test]
fn table_room_messages_become_a_transcript_by_author() {
    let page = json!({"items": [
        item("m1", "person", "hello"),
        item("m2", "dot", "hi there"),
        {"id": "m3", "account_user_id": "dot", "content": {"text": "gone"}, "deleted_at": "2026-12-19T14:01:00Z"},
        {"id": "m4", "account_user_id": "dot", "content": {}},
        item("m5", "person", "again"),
    ], "prev_cursor": null, "next_cursor": null});
    let rows = messages(&page, "person");
    let got: Vec<_> = rows.iter().map(|m| (m.id.as_str(), m.role.clone(), m.text.as_str())).collect();
    assert_eq!(got, vec![("m1", Role::User, "hello"), ("m2", Role::Assistant, "hi there"), ("m5", Role::User, "again")]);
    assert_eq!(rows[0].create_time, Some(1_797_688_801.5));
    for bad in [json!({}), json!({"items": null}), json!({"items": "x"})] {
        assert!(messages(&bad, "person").is_empty(), "{bad}");
    }
}
