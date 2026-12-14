use super::*;

#[test]
fn admission_preserves_stop_busy_and_unconfirmed_barriers() {
    for (state, busy, prior, expected) in [
        (JobState::Cancelling, false, false, ImmediateAdmissionDecision::Stopped),
        (JobState::Running, true, true, ImmediateAdmissionDecision::Busy),
        (JobState::Running, false, true, ImmediateAdmissionDecision::Unconfirmed),
        (JobState::Running, false, false, ImmediateAdmissionDecision::Dispatch),
    ] {
        assert_eq!(immediate_admission_decision(&state, busy, prior), expected);
    }
}

#[test]
fn projected_intents_keep_external_effects_and_skip_state() {
    let metadata = json!({"dispatch":{"a":{"immediate_intent":true,"immediate_kind":"http"},"b":{"immediate_intent":true,"immediate_kind":"state.set"}}});
    for (input, expected) in [(Some(&metadata), 1), (None, 0)] {
        let intents = effect_intents(input, None);
        assert_eq!(intents.len(), expected);
        if expected == 1 { assert_eq!(intents["a"], "http"); }
    }
}
