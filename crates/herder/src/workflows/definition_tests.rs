use super::*;

#[test]
fn trigger_option_round_trips_none_and_empty_separately() {
    for triggers in [None, Some(vec![])] {
        let definition = WorkflowDefinition { name: "example".into(), source: "export default 1".into(), triggers: triggers.clone(), revision: 1, updated_at_ms: 0, builtin: false, keep_days: None, used_at_ms: None };
        let restored: WorkflowDefinition = serde_json::from_value(serde_json::to_value(definition).unwrap()).unwrap();
        assert_eq!(restored.triggers, triggers);
    }
}

#[test]
fn builtins_keep_their_reserved_names() {
    let names = builtin_workflows().into_iter().map(|item| item.name).collect::<Vec<_>>();
    for name in ["example.api", "example.lead-branch-debt", "example.lead-sessions-stalled", "example.bezbrowser-inbox", "example.hand-out"] {
        assert!(names.iter().any(|entry| entry == name));
    }
}
