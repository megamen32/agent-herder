use super::*;

#[test]
fn recipe_compiles_and_suspends_on_config() {
    let source = compile_workflow(include_str!("../../../workflows/limit-handover.ts")).unwrap();
    let StepResult::Suspended(calls) = run_step(&source, &Journal::new(), &Value::Null) else { panic!() };
    assert_eq!(calls[0].kind, "state.get");
    assert_eq!(calls[0].args["key"], "config");
}

#[test]
fn keys_survive_ticks_but_are_private_to_the_owner_and_recipe() {
    let key = |owner,instance,name| super::super::app_immediate::delivery_key(owner, instance, name, "reset");
    let first = key("p", "i", "a");
    assert_eq!(first, key("p", "i", "a"));
    assert_ne!(first, key("q", "i", "a"));
    assert_ne!(first, key("p", "j", "a"));
    assert_ne!(first, key("p", "i", "b"));
}
