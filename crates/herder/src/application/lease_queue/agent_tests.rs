//! What an agent does with three calls: take, look, let go.

use super::queue::*;
use super::types::*;
use serde_json::{Value, json};

fn ask(q: &mut Queue, who: &str, ttl: u64, now: u64) -> Value {
    q.run(Operation::Acquire(Entry::new(who.into(), format!("q-{who}-{now}"), ttl, now).patient()), now)
}

#[test]
fn asking_again_prolongs_a_lease_and_never_shortens_it() {
    let mut q = Queue::default();
    assert_eq!(ask(&mut q, "a", 600, 1000)["expires_at"], 1600);
    for (ttl, now, expires) in [(600, 1500, 2100), (60, 1600, 2100), (600, 1700, 2300)] {
        let again = ask(&mut q, "a", ttl, now);
        assert_eq!((&again["queue_id"], &again["expires_at"]), (&json!("q-a-1000"), &json!(expires)), "{ttl} at {now}");
    }
}

#[test]
fn a_waiter_that_asks_again_keeps_its_place_for_another_day() {
    let mut q = Queue::default();
    ask(&mut q, "a", 1_000_000, 0);
    ask(&mut q, "b", 60, 0);
    ask(&mut q, "c", 60, 0);
    assert_eq!(ask(&mut q, "b", 90, 80_000)["position"], 1);
    let queue = q.run(Operation::Status, 90_000)["queue"].clone();
    assert_eq!(queue.as_array().unwrap().len(), 1, "c did not ask again");
    assert_eq!((&queue[0]["session_id"], &queue[0]["ttl"]), (&json!("b"), &json!(90)));
}

#[test]
fn letting_go_also_leaves_the_queue() {
    for exact in [false, true] {
        let mut q = Queue::default();
        ask(&mut q, "a", 600, 1);
        ask(&mut q, "b", 600, 1);
        let release = if exact {
            Operation::ReleaseExact("b".into(), "q-b-1".into())
        } else {
            Operation::Release("b".into())
        };
        assert_eq!(q.run(release, 2)["status"], "released", "exact: {exact}");
        let state = q.run(Operation::Status, 3);
        assert_eq!((&state["holder"]["session_id"], &state["queue"]), (&json!("a"), &json!([])), "exact: {exact}");
    }
}

#[test]
fn an_agent_has_one_place_with_or_without_the_code_of_its_mail_id() {
    let mut q = Queue::default();
    ask(&mut q, "a", 600, 1);
    ask(&mut q, "b", 600, 1);
    assert_eq!(ask(&mut q, "b~18bbb8ba71b2a2ee", 600, 2)["queue_id"], "q-b-1");
    assert_eq!(ask(&mut q, "b~other", 600, 2)["position"], 2, "not a code, so another id");
    assert_eq!(q.run(Operation::Release("a~18bbb8ba71b2a2ee".into()), 3)["status"], "released");
    assert_eq!(q.run(Operation::Status, 4)["holder"]["session_id"], "b");
}
