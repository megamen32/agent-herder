use super::super::{Account, Thread};
use super::*;
use crate::application::coordination::channel::{can_wait, due_wakes, fold, unread_for};

const NOW: i64 = 1_798_621_200_000;

fn topic(session: &str) -> Channel {
    fold(&format!(
        "{{\"type\":\"join\",\"from\":\"lead\",\"session\":\"{session}\"}}\n\
         {{\"type\":\"address\",\"from\":\"owner\",\"name\":\"coordinator\",\"kind\":\"role\",\"holder\":\"lead\",\"untilMs\":{},\"atMs\":{NOW}}}\n",
        NOW + 100_000
    ))
}

#[test]
fn report_requires_the_same_project_and_never_asks_for_a_wake() {
    let pick = Pending {
        topic: "topic".into(),
        recipient: "lead".into(),
        session: "claude-web:chan_ABC".into(),
        at: NOW,
    };
    let other = topic("chan_DEF");
    let rejected = post(&other, &pick, NOW);
    assert_eq!(rejected.result, Delivery::Retry);
    assert!(rejected.line.is_none());
    let expired = post(&other, &pick, NOW + HOUR_MS);
    assert_eq!(expired.result, Delivery::Expired);
    assert!(expired.line.is_none());
    let channel = topic("chan_ABC");
    assert_eq!(
        binding(&channel, NOW),
        Some(("lead".into(), "claude-web:chan_ABC".into()))
    );
    let retried = post(&channel, &pick, NOW + 60_000);
    assert_eq!(retried.result, Delivery::Delivered);
    let line = retried.line.unwrap();
    let recorded = topic_with_post(&line);
    assert_eq!(recorded.posts[0].tag, Some(Tag::Report));
    assert!(can_wait(&recorded, "lead", &recorded.posts[0]));
    assert_eq!(unread_for(&recorded, "lead", NOW + 60_000).len(), 1);
    assert!(due_wakes(&recorded, NOW + 24 * HOUR_MS).is_empty());
    let replay = post(&recorded, &pick, NOW + HOUR_MS);
    assert_eq!(replay.result, Delivery::Delivered);
    assert!(replay.line.is_none());
}

fn topic_with_post(line: &str) -> Channel {
    let identity = "{\"type\":\"join\",\"from\":\"lead\",\"session\":\"chan_ABC\"}";
    fold(&format!("{identity}\n{line}\n"))
}

#[test]
fn only_fresh_ahead_of_mark_projects_are_ranked() {
    let mut account = Account {
        attempted: Some(NOW - 1),
        ..Account::default()
    };
    let add = |account: &mut Account, name: &str, count| {
        let mut t = Thread::new(name.to_owned(), NOW - WEEK_MS);
        t.calls.insert(
            "msg_1".into(),
            super::super::Call {
                at: NOW,
                model: "claude-opus".into(),
                tokens: [0, 0, 0, count],
            },
        );
        account.threads.insert(format!("session_{name}"), t);
    };
    add(&mut account, "chan_A", 10_000);
    add(&mut account, "chan_B", 20_000);
    let at = super::super::Week {
        reset: NOW + WEEK_MS / 2,
        used_percent: 60.,
        observed: NOW,
    };
    account.week = Some(at);
    let mut state = State::default();
    state.accounts.insert("configured".into(), account);
    let ranked = candidates(&state, NOW);
    assert!(ranked["claude-web:chan_B"] > ranked["claude-web:chan_A"]);
    assert!(candidates(&state, NOW + HOUR_MS).is_empty());
    state.accounts.get_mut("configured").unwrap().week = Some(super::super::Week {
        used_percent: 50.,
        ..at
    });
    assert!(candidates(&state, NOW).is_empty());
}
