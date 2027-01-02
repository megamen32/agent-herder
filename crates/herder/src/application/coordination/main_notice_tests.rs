use super::*;
use crate::application::coordination::{
    channel::{TERM_MS, due_wakes},
    mailbox::{self, Context},
    mailbox_wake::{self, Scan},
    main_session::{self, SessionRow},
};
use crate::application::started_by::By;
use serde_json::json;

#[test]
fn notice_attaches_once_to_existing_letter_and_never_creates_a_wake() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let ctx = Context::now("test".into()).unwrap();
    let topic = "shop";
    let rows = vec![SessionRow {
        session: "opaque-fixture".into(),
        by: By::Owner,
        home: Some(topic.into()),
        last_activity: ctx.now_ms,
        archived: false,
        stopped: false,
        excluded: false,
        owner: None,
    }];
    let candidates =
        main_session::candidates(&rows, &[(topic.into(), Default::default())], ctx.now_ms);
    let result =
        main_session::apply(&store, topic, &candidates, ctx.now_ms, &ctx.at, &ctx.new_id).unwrap();
    assert!(matches!(result, main_session::Decision::Assign { .. }));
    let path = store.topic_path(topic).unwrap();
    let channel = store.read(&path).unwrap();
    assert!(channel.posts.is_empty());
    assert!(due_wakes(&channel, ctx.now_ms + TERM_MS / 4).is_empty());
    assert!(
        into_turn(&store, topic, "opaque-fixture", "")
            .unwrap()
            .is_none()
    );
    let (steering, args) = into_turn(&store, topic, "opaque-fixture", "turn-1")
        .unwrap()
        .unwrap();
    assert_eq!(args["mode"], "current");
    assert_eq!(args["expected_turn"], "turn-1");
    assert!(
        args["message"]
            .as_str()
            .unwrap()
            .starts_with(crate::application::coordination::mailbox_notice::OPENING)
    );
    assert!(
        into_turn(&store, topic, "opaque-fixture", "turn-2")
            .unwrap()
            .is_none()
    );
    // If the turn ended before delivery, fail without waking and attach the
    // notice to the next existing letter instead.
    settle(&store, topic, &steering, false).unwrap();
    assert!(due_wakes(&store.read(&path).unwrap(), ctx.now_ms).is_empty());
    let member = channel.addresses["coordinator"].holder.clone().unwrap();
    mailbox::call(
        &store,
        "mailbox_post",
        json!({"topic":topic,"me":"fixture-writer",
        "to":[member],"tag":"question","text":"fixture question","nonce":"fixture"}),
        &ctx,
    )
    .unwrap();
    let mut scan = Scan::default();
    let wake = scan.due(&store, ctx.now_ms, true).unwrap().pop().unwrap();
    let (mut args, _) = mailbox_wake::delivery(&store, &wake, 0, &ctx).unwrap();
    let mut wrong = args.clone();
    wrong["session_ref"] = json!("foreign-fixture");
    assert!(attach(&store, &wake, &mut wrong).unwrap().is_none());
    let claim = attach(&store, &wake, &mut args).unwrap().unwrap();
    assert!(
        args["message"]
            .as_str()
            .unwrap()
            .contains("main session of project shop")
    );
    assert_eq!(args["mode"], "current");
    let (mut replay, _) = mailbox_wake::delivery(&store, &wake, 0, &ctx).unwrap();
    assert_eq!(
        attach(&store, &wake, &mut replay).unwrap(),
        Some(claim.clone())
    );
    assert_eq!(args, replay);
    let (mut other, _) = mailbox_wake::delivery(&store, &wake, 1, &ctx).unwrap();
    assert!(attach(&store, &wake, &mut other).unwrap().is_none());
    settle(&store, topic, &claim, false).unwrap(); // definite no send frees claim
    let retry = attach(&store, &wake, &mut other).unwrap().unwrap();
    settle(&store, topic, &retry, true).unwrap(); // confirmed OR unknown consumes
    let (mut after, _) = mailbox_wake::delivery(&store, &wake, 2, &ctx).unwrap();
    assert!(attach(&store, &wake, &mut after).unwrap().is_none());
    assert_eq!(store.read(&path).unwrap().posts.len(), 1);
}
