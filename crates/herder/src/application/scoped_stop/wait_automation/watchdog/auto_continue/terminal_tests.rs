use super::*;

#[test]
fn verified_idle_wait_reports_without_continuing() {
    for (order, answer, detail) in [
        (10, " old result ", "old result"),
        (11, "  ", "completed without an assistant response"),
    ] {
        let history = observe_order(policy::History::default(), 0, order, Some(10));
        let observation = Observation {
            status: Status::Idle,
            answer,
            human_stop: false,
            human_question: false,
        };
        let (plan, next) = policy::plan(observation, "digest", &history, 3, false);
        assert_eq!(plan, Plan::Wait);
        assert_eq!(next.fresh, history.fresh);
        assert_eq!(
            readiness_callback(finished_readiness(plan, answer, true)),
            Some(("stop", detail.to_owned()))
        );
        assert_eq!(
            readiness_callback(finished_readiness(plan, answer, false)),
            None
        );
    }
    assert_eq!(
        readiness_callback(finished_readiness(Plan::Continue, "step", true)),
        None
    );
}
