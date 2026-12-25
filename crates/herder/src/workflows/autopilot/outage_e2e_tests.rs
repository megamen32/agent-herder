//! A tool that is down for a while does not end the work. Live 25.12.2026 05:37: GPT Admin answered the executor with
//! 503, 429 and 504 for twenty minutes, the leader had only `blocked` for that, and the run stood until a person came.
//! The production `tick_edge::settle` over a real store.
use super::{
    chat_delivery_e2e_tests::{Answer, Claude, Owner, record},
    new_chat_e2e_tests::{minutes, reviewed},
};
use crate::adapters::chatgpt::autopilot_loop::Phase;
use serde_json::json;
use std::sync::{Arc, Mutex};

const NEXT: &str = "Дочитай /tmp/deliver-reason-green.log, вторую сборку не запускай.";

fn wait_verdict() -> String {
    json!({"verdict": "wait", "next_prompt": NEXT, "reason": null}).to_string()
}

#[test]
fn an_outage_is_waited_out_and_the_work_goes_on_without_a_person() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
    let claude = Arc::new(Claude::default());
    let (app, page) = reviewed(directory.path(), &owner, &claude, &wait_verdict(), 0);

    minutes(&app, &page, 2);
    assert!(owner.calls.lock().unwrap().is_empty(), "the tool gets time to come back");
    let run = record(&app).runtime.run.expect("the run goes on");
    assert!(matches!(run.state.phase, Phase::Paused { .. }), "{:?}", run.state.phase);

    minutes(&app, &page, 4);
    let calls = owner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].2.contains(NEXT), "{calls:?}");
    assert_eq!(record(&app).runtime.run.unwrap().state.phase, Phase::Waiting);
    assert!(claude.0.lock().unwrap().is_empty(), "nobody is asked");
}
