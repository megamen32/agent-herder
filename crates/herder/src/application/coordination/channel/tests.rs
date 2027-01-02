use super::*;

fn post(from: &str, text: &str) -> PostInput<'static> {
    PostInput {
        from: Box::leak(from.to_owned().into_boxed_str()),
        text: Box::leak(text.to_owned().into_boxed_str()),
        kind: Kind::Message,
        tag: None,
        to: vec![],
        reply_to: None,
        paths: vec![],
        ttl_ms: None,
        nonce: None,
        via: None,
        verified: false,
    }
}

fn append(content: &mut String, line: &str) -> Channel {
    content.push_str(line);
    content.push('\n');
    fold(content)
}

fn appended(decision: PostDecision) -> String {
    match decision {
        PostDecision::Append { line, .. } => line,
        PostDecision::Duplicate(post) => panic!("unexpected duplicate {post:?}"),
    }
}

#[test]
fn parse_line_table() {
    assert_eq!(parse_line("   "), Parsed::Blank);
    assert_eq!(parse_line("not json"), Parsed::Invalid);
    assert_eq!(parse_line("[1]"), Parsed::Invalid);
    assert_eq!(parse_line(r#"{"from":"","text":"x"}"#), Parsed::Invalid);
    assert_eq!(parse_line(r#"{"from":"a","text":""}"#), Parsed::Invalid);
    assert_eq!(parse_line(r#"{"type":"nope","from":"a"}"#), Parsed::Invalid);
    let Parsed::Entry(Entry::Post(hand)) = parse_line(r#"{"from":"duet","text":"hi"}"#) else {
        panic!("a bare letter is a post");
    };
    assert_eq!((hand.from.as_str(), hand.text.as_str()), ("duet", "hi"));
    assert_eq!(hand.id, line_id(r#"{"from":"duet","text":"hi"}"#));
    assert!(hand.id.starts_with("h-"));
    let long = format!(
        r#"{{"from":"a","text":"{}"}}"#,
        "x".repeat(MAX_TEXT_BYTES + 1)
    );
    assert_eq!(parse_line(&long), Parsed::Invalid);
}

#[test]
fn render_then_parse_is_identity() {
    let entry = Entry::Post(Post {
        id: "m-1".into(),
        from: "a".into(),
        text: "hello\nworld".into(),
        kind: Kind::Handoff,
        paths: vec!["src".into()],
        expires_at_ms: Some(9),
        ..Post::default()
    });
    let line = render_entry(&entry);
    assert!(!line.contains('\n'), "one record is one line");
    assert!(line.contains(r#""v":1"#));
    assert_eq!(parse_line(&line), Parsed::Entry(entry));
}

#[test]
fn screened_posts_keep_their_audience_when_folded() {
    let channel = Channel::default();
    let readers = vec!["allowed".to_owned()];
    let decision = super::decide_post_for(&channel, post("sender", "letter"), Some(&readers), 0, "at", "id").unwrap();
    let PostDecision::Append { line, .. } = decision else { panic!("expected an append") };
    let folded = fold(&line);
    let post = &folded.posts[0];
    for (me, sees) in [(Some("sender"), true), (Some("allowed"), true), (Some("held"), false), (None, false)] {
        assert_eq!(visible_to(post, me), sees, "{me:?}");
    }
    assert!(unread_for(&folded, "held", 0).is_empty());
    assert_eq!(unread_for(&folded, "allowed", 0).len(), 1);
    assert!(visible_to(&Post::default(), None));
}

#[test]
fn fold_numbers_posts_by_file_order_and_lists_bad_lines() {
    let content = "{\"from\":\"a\",\"text\":\"one\",\"seq\":40}\nbroken\n\n{\"from\":\"b\",\"text\":\"two\"}\n";
    let channel = fold(content);
    let seqs: Vec<_> = channel.posts.iter().map(|p| p.seq).collect();
    assert_eq!(seqs, [1, 2]);
    assert_eq!(channel.skipped, [2]);
    assert_eq!(channel.members.keys().collect::<Vec<_>>(), ["a", "b"]);
    assert!(channel.read.is_empty(), "writing is not reading");
    assert_eq!(fold(content), channel, "fold is deterministic");
}

#[test]
fn unread_and_read_marks() {
    let mut file = String::new();
    let ch = append(
        &mut file,
        &appended(decide_post(&Channel::default(), post("a", "q?"), 0, "t", "m1").unwrap()),
    );
    let ch = append(
        &mut file,
        &appended(decide_post(&ch, post("a", "q2?"), 0, "t", "m2").unwrap()),
    );
    assert_eq!(unread_for(&ch, "b", 0).len(), 2);
    assert!(
        unread_for(&ch, "a", 0).is_empty(),
        "own letters are not unread"
    );
    let line = decide_read(&ch, "b", Some(1), "t").unwrap();
    let ch = append(&mut file, &line);
    assert_eq!(unread_for(&ch, "b", 0).len(), 1);
    assert_eq!(
        decide_read(&ch, "b", Some(1), "t"),
        None,
        "no step back, no line"
    );
    let ch = append(&mut file, &decide_read(&ch, "b", None, "t").unwrap());
    assert!(unread_for(&ch, "b", 0).is_empty());
    assert_eq!(
        events_after(&ch, 1, 0)
            .iter()
            .map(|p| p.seq)
            .collect::<Vec<_>>(),
        [2]
    );
}

#[test]
fn nonce_makes_a_repeated_link_write_once() {
    let mut file = String::new();
    let mut first = post("duet", "hi");
    first.nonce = Some("n1");
    let PostDecision::Append { post: shown, line } =
        decide_post(&Channel::default(), first, 0, "t", "m1").unwrap()
    else {
        panic!()
    };
    let ch = append(&mut file, &line);
    assert_eq!(ch.posts[0], shown);
    let mut again = post("duet", "hi");
    again.nonce = Some("n1");
    assert_eq!(
        decide_post(&ch, again, 0, "t", "m2"),
        Ok(PostDecision::Duplicate(shown))
    );
    let mut changed = post("duet", "bye");
    changed.nonce = Some("n1");
    assert_eq!(
        decide_post(&ch, changed, 0, "t", "m3"),
        Err("idempotency_conflict")
    );
    let mut other = post("claude", "hi");
    other.nonce = Some("n1");
    assert!(matches!(
        decide_post(&ch, other, 0, "t", "m4"),
        Ok(PostDecision::Append { .. })
    ));
}

#[test]
fn an_implicit_reply_requires_one_visible_parent_and_pins_its_author() {
    let parent = Post {
        seq: 1, from: "author".into(), audience: Some(vec!["reader".into()]),
        ..Post::default()
    };
    let mut channel = Channel::default();
    channel.last_seq = 1;
    channel.posts.push(parent.clone());
    let mut reply = post("reader", "answer");
    reply.reply_to = Some(1);
    let PostDecision::Append { post: written, .. } = decide_post(&channel, reply, 0, "t", "reply").unwrap() else { panic!() };
    assert_eq!(written.to, ["author"]);
    assert_eq!(written.audience, Some(vec!["author".into()]));
    assert_eq!(super::decide::reply_author(&channel, "stranger", 1, 0), Err("reply_to_unknown"));
    assert_eq!(super::decide::reply_author(&channel, "reader", 2, 0), Err("reply_to_unknown"));
    channel.posts[0].expires_at_ms = Some(0);
    assert_eq!(super::decide::reply_author(&channel, "reader", 1, 0), Err("reply_to_unknown"));
    channel.posts[0].expires_at_ms = None;
    channel.posts.push(parent);
    assert_eq!(super::decide::reply_author(&channel, "reader", 1, 0), Err("reply_to_unknown"));
}

#[test]
fn post_rejections() {
    let ch = Channel::default();
    assert_eq!(
        decide_post(&ch, post("", "x"), 0, "t", "m"),
        Err("invalid_member")
    );
    assert_eq!(
        decide_post(&ch, post("a b", "x"), 0, "t", "m"),
        Err("invalid_member")
    );
    assert_eq!(
        decide_post(&ch, post("a", ""), 0, "t", "m"),
        Err("empty_text")
    );
    let mut reply = post("a", "x");
    reply.reply_to = Some(1);
    assert_eq!(
        decide_post(&ch, reply, 0, "t", "m"),
        Err("reply_to_unknown")
    );
}

#[test]
fn ttl_hides_but_keeps_the_record() {
    let mut note = post("a", "working on src");
    note.kind = Kind::Working;
    note.ttl_ms = Some(100);
    let mut file = String::new();
    let ch = append(
        &mut file,
        &appended(decide_post(&Channel::default(), note, 1_000, "t", "n").unwrap()),
    );
    assert_eq!(ch.posts[0].expires_at_ms, Some(1_100));
    assert!(visible(&ch.posts[0], 1_099));
    assert!(!visible(&ch.posts[0], 1_100));
    assert!(unread_for(&ch, "b", 1_100).is_empty());
    assert_eq!(ch.posts.len(), 1, "expiry never rewrites the file");
}

#[test]
fn only_the_author_edits_or_deletes() {
    let mut file = String::new();
    let ch = append(
        &mut file,
        &appended(decide_post(&Channel::default(), post("a", "x"), 0, "t", "m1").unwrap()),
    );
    let edit = |from: &str, kind| Edit {
        from: from.into(),
        id: "m1".into(),
        text: Some("y".into()),
        kind,
        ..Edit::default()
    };
    assert_eq!(decide_edit(&ch, edit("b", None)), Err("not_note_author"));
    assert_eq!(
        decide_edit(&ch, edit("a", Some(Kind::Question))),
        Err("invalid_note_kind")
    );
    let ch = append(
        &mut file,
        &decide_edit(&ch, edit("a", Some(Kind::Info))).unwrap(),
    );
    assert_eq!(
        (ch.posts[0].text.as_str(), ch.posts[0].kind),
        ("y", Kind::Info)
    );
    // A forged edit written straight into the file is skipped by fold.
    let forged = render_entry(&Entry::Edit(edit("b", None)));
    let ch = append(&mut file, &forged);
    assert_eq!(ch.skipped, [3]);
    let target = |from: &str, id: &str| Target {
        from: from.into(),
        id: id.into(),
        ..Target::default()
    };
    assert_eq!(
        decide_delete(&ch, target("b", "m1")),
        Err("not_note_author")
    );
    assert_eq!(decide_delete(&ch, target("a", "gone")), Ok(None));
    let ch = append(
        &mut file,
        &decide_delete(&ch, target("a", "m1")).unwrap().unwrap(),
    );
    assert!(ch.posts.is_empty());
    assert_eq!(ch.last_seq, 1, "numbers are never reused");
}

#[test]
fn ownership_question_claim_and_answer() {
    let mut file = String::new();
    let mut q = post("a", "who owns src?");
    q.kind = Kind::Question;
    let ch = append(
        &mut file,
        &appended(decide_post(&Channel::default(), q, 0, "t", "q1").unwrap()),
    );
    let claim = |from: &str, verified| Target {
        from: from.into(),
        id: "q1".into(),
        verified,
        at: None,
    };
    assert_eq!(
        decide_claim(&ch, claim("b", false)),
        Err("self_binding_required")
    );
    let ch = append(
        &mut file,
        &decide_claim(&ch, claim("b", true)).unwrap().unwrap(),
    );
    assert_eq!(ch.questions["q1"].claimed_by.as_deref(), Some("b"));
    assert_eq!(decide_claim(&ch, claim("b", true)), Ok(None));
    assert_eq!(
        decide_claim(&ch, claim("c", true)),
        Err("question_already_claimed")
    );
    let answer = |text: &str, close| Answer {
        from: "b".into(),
        id: "q1".into(),
        text: text.into(),
        close,
        verified: true,
        at: None,
    };
    let ch = append(
        &mut file,
        &decide_answer(&ch, answer("mine", false)).unwrap().unwrap(),
    );
    assert!(!ch.questions["q1"].closed);
    assert_eq!(decide_answer(&ch, answer("mine", false)), Ok(None));
    let ch = append(
        &mut file,
        &decide_answer(&ch, answer("mine", true)).unwrap().unwrap(),
    );
    assert!(ch.questions["q1"].closed);
    assert_eq!(
        decide_answer(&ch, answer("other", true)),
        Ok(None),
        "first close wins"
    );
    let unverified = render_entry(&Entry::Answer(Answer {
        verified: false,
        ..answer("x", true)
    }));
    assert_eq!(append(&mut file, &unverified).skipped.len(), 1);
}

#[test]
fn join_writes_only_changes() {
    let member = |about: Option<&str>| Member {
        from: "duet".into(),
        about: about.map(Into::into),
        ..Member::default()
    };
    let mut file = String::new();
    let JoinDecision::Append(line) = decide_join(&Channel::default(), member(Some("k3s"))).unwrap()
    else {
        panic!()
    };
    let ch = append(&mut file, &line);
    assert_eq!(
        decide_join(&ch, member(Some("k3s"))),
        Ok(JoinDecision::Unchanged)
    );
    assert_eq!(decide_join(&ch, member(None)), Ok(JoinDecision::Unchanged));
    assert!(matches!(
        decide_join(&ch, member(Some("other"))),
        Ok(JoinDecision::Append(_))
    ));
}

#[test]
fn topic_and_member_validation() {
    for ok in ["k3s-100", "a", "x.y_z"] {
        assert_eq!(validate_topic(ok), Ok(ok));
    }
    for bad in ["", ".hidden", "Upper", "a/b", "a b", &"x".repeat(65)] {
        assert_eq!(validate_topic(bad), Err("invalid_topic"), "{bad}");
    }
    assert_eq!(validate_member(" claude-k3s "), Ok("claude-k3s"));
    assert_eq!(validate_member("a\nb"), Err("invalid_member"));
}

#[test]
fn share_key_rotation_and_revocation() {
    let share = |key: Option<&str>, revoked| {
        render_entry(&Entry::Share {
            key_hash: key.map(key_hash),
            revoked,
            at: None,
        })
    };
    let mut file = String::new();
    let ch = append(&mut file, &share(Some("k1"), false));
    assert!(key_matches(&ch, "k1"));
    assert!(!key_matches(&ch, "k2"));
    assert!(!key_matches(&ch, ""));
    let ch = append(&mut file, &share(Some("k2"), false));
    assert!(!key_matches(&ch, "k1") && key_matches(&ch, "k2"));
    let ch = append(&mut file, &share(None, true));
    assert!(!key_matches(&ch, "k2"));
    assert!(!file.contains("k2\""), "only hashes reach the file");
}

#[test]
fn workspace_picks_its_default_topic() {
    for (cwd, topic) in [
        ("/home/u/agent-herder", Some("agent-herder")),
        ("/srv/Agent Herder/", Some("agent-herder")),
        ("C:\\work\\K3S__Migration", Some("k3s__migration")),
        ("/", None),
        ("/tmp/...", None),
    ] {
        assert_eq!(topic_for_workspace(cwd).as_deref(), topic, "{cwd}");
    }
}
