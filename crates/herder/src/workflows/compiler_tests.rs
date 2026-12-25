use super::*;

#[test]
fn preflight_preserves_forbidden_calls_and_order() {
    for (source, expected) in [
        ("return Date.now()", Some("Date.now is unavailable in workflows; use now()")),
        ("return Math.random()", Some("Math.random is unavailable in workflows")),
        ("setTimeout(f, 1)", Some("timers are unavailable in workflows; use sleep()")),
        ("setInterval(f, 1)", Some("timers are unavailable in workflows; use sleep()")),
        ("return now()", None),
        ("setTimeout(f, 1); Date.now()", Some("Date.now is unavailable in workflows; use now()")),
    ] { assert_eq!(preflight(source), expected); }
}

#[test]
fn named_step_callbacks_reject_bare_facade_calls() {
    for source in [
        r#"async function bad(s: StepFacade) { return now(); } async function main() { return step("x", bad); }"#,
        r#"const bad = async (s: StepFacade) => now(); async function main() { return step("x", {deps:1}, bad); }"#,
        r#"const bad = function (s: StepFacade) { return now(); }; const alias = bad; async function main() { return step("x", (alias)); }"#,
    ] {
        let error = validate_source(source).unwrap_err().to_string();
        assert!(error.contains("now() inside step body; use s.now()"), "{error}");
    }
}

#[test]
fn named_step_callbacks_preserve_typed_and_lexically_scoped_functions() {
    for source in [
        r#"async function good(s: StepFacade) { return s.now(); } async function main() { return step("x", good); }"#,
        r#"const good: (s: StepFacade) => Promise<number> = async s => s.now(); const alias = good; async function main() { return step("x", {deps:1}, alias); }"#,
        r#"function good(s: StepFacade): Promise<number>; function good(s: StepFacade) { return s.now(); } async function main() { return step("x", good); }"#,
        r#"async function good(s: StepFacade) { const now = () => 7; return now(); } async function main() { return step("x", good); }"#,
        r#"const cb = async (s: StepFacade) => now(); async function main() { const cb = async (s: StepFacade) => s.now(); return step("x", cb); }"#,
        r#"async function main() { const step = (_name:string, fn:()=>unknown) => fn(); const cb = () => now(); return step("local", cb); }"#,
        r#"const factory = () => async (s: StepFacade) => s.now(); async function main() { return step("x", factory()); }"#,
    ] {
        validate_source(source).unwrap_or_else(|error| panic!("{source}\n{error}"));
    }
}

#[test]
fn named_step_callback_without_proven_body_is_diagnosed() {
    for source in [
        r#"let mutableCb = async (s: StepFacade) => s.now(); async function main() { return step("x", mutableCb); }"#,
        r#"async function relay(relayCb: (s: StepFacade) => Promise<number>) { return step("x", relayCb); } async function main() { return 7; }"#,
    ] {
        let error = validate_source(source).unwrap_err().to_string();
        assert!(error.contains("cannot verify named step callback"), "{error}");
    }
}

/// The program that hands out shared items is kept as text; it must stay valid.
#[test]
fn the_hand_out_workflow_compiles() {
    let source = include_str!("../../../../docs/workflows/hand-out.ts");
    let compiled = compile_workflow(source).unwrap();
    assert!(compiled.contains("globalThis.main"), "{compiled}");
}
