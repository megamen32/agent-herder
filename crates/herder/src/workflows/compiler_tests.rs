use super::*;

#[test]
fn preflight_preserves_forbidden_calls_and_order() {
    for (source, expected) in [
        (
            "return Date.now()",
            Some("Date.now is unavailable in workflows; use now()"),
        ),
        (
            "return Math.random()",
            Some("Math.random is unavailable in workflows"),
        ),
        (
            "setTimeout(f, 1)",
            Some("timers are unavailable in workflows; use sleep()"),
        ),
        (
            "setInterval(f, 1)",
            Some("timers are unavailable in workflows; use sleep()"),
        ),
        ("return now()", None),
        (
            "setTimeout(f, 1); Date.now()",
            Some("Date.now is unavailable in workflows; use now()"),
        ),
    ] {
        assert_eq!(preflight(source), expected);
    }
}

#[test]
fn named_step_callbacks_reject_bare_facade_calls() {
    for source in [
        r#"async function bad(s: StepFacade) { return now(); } async function main() { return step("x", bad); }"#,
        r#"const bad = async (s: StepFacade) => now(); async function main() { return step("x", {deps:1}, bad); }"#,
        r#"const bad = function (s: StepFacade) { return now(); }; const alias = bad; async function main() { return step("x", (alias)); }"#,
    ] {
        let error = validate_source(source).unwrap_err().to_string();
        assert!(
            error.contains("now() inside step body; use s.now()"),
            "{error}"
        );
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
        assert!(
            error.contains("cannot verify named step callback"),
            "{error}"
        );
    }
}

/// Type packages that happen to be installed beside TypeScript would widen the
/// language here and not on another machine (#1883 was red only on GitHub).
#[test]
fn a_workflow_sees_only_its_own_language_wherever_it_compiles() {
    let error = validate_source(r#"async function main() { return ["a"].at(-1); }"#)
        .unwrap_err()
        .to_string();
    assert!(error.contains("'at' does not exist"), "{error}");
}

#[test]
fn the_hand_out_workflow_compiles_and_asks_to_run_every_minute() {
    let source = include_str!("../../workflows/hand-out.ts");
    compile_workflow(source).unwrap();
    let triggers = workflow_triggers_from_source(source).unwrap();
    assert_eq!(triggers[0].cron.as_deref(), Some("* * * * *"));
}

#[test]
fn the_ci_marks_workflow_compiles_with_daily_and_main_push_triggers() {
    let source = include_str!("../../workflows/ci-marks.ts");
    compile_workflow(source).unwrap();
    let triggers = workflow_triggers_from_source(source).unwrap();
    assert_eq!(triggers[0].cron.as_deref(), Some("15 4 * * *"));
    assert_eq!(triggers[0].webhook.as_ref().unwrap()["source"], "github");
    assert_eq!(triggers[0].webhook.as_ref().unwrap()["event"], "push");
    assert_eq!(triggers[0].webhook.as_ref().unwrap()["match"]["ref"], "refs/heads/main");
}

#[test]
fn the_ci_repair_workflow_compiles_and_looks_twice_an_hour() {
    let source = include_str!("../../workflows/ci-repair.ts");
    compile_workflow(source).unwrap();
    let triggers = workflow_triggers_from_source(source).unwrap();
    assert_eq!(triggers[0].cron.as_deref(), Some("*/30 * * * *"));
}
#[test]
fn the_bezbrowser_chat_workflow_compiles_and_starts_every_ten_minutes() {
    let source = include_str!("../../workflows/bezbrowser-chat.ts");
    compile_workflow(source).unwrap();
    assert_eq!(
        workflow_triggers_from_source(source).unwrap()[0]
            .cron
            .as_deref(),
        Some("*/10 * * * *")
    );
}
#[test]
fn the_focus_group_workflow_compiles() {
    compile_workflow(include_str!("../../workflows/focus-group.ts")).unwrap();
}

#[test]
fn the_merge_green_workflow_compiles_and_looks_every_five_minutes() {
    let source = include_str!("../../workflows/merge-green.ts");
    compile_workflow(source).unwrap();
    let triggers = workflow_triggers_from_source(source).unwrap();
    assert_eq!(triggers[0].cron.as_deref(), Some("*/5 * * * *"));
}

#[test]
fn the_np_repair_workflow_compiles_and_asks_every_minute() {
    let source = include_str!("../../workflows/np-repair.ts");
    compile_workflow(source).unwrap();
    let triggers = workflow_triggers_from_source(source).unwrap();
    assert_eq!(triggers[0].cron.as_deref(), Some("* * * * *"));
}

#[test]
fn the_worktree_sweep_workflow_compiles_and_looks_every_hour() {
    let source = include_str!("../../workflows/worktree-sweep.ts");
    compile_workflow(source).unwrap();
    let triggers = workflow_triggers_from_source(source).unwrap();
    assert_eq!(triggers[0].cron.as_deref(), Some("25 * * * *"));
}

#[test]
fn the_nightly_live_path_workflow_compiles() {
    compile_workflow(include_str!("../../workflows/nightly-live-path.ts")).unwrap();
}

#[test]
fn the_unfinished_review_workflow_compiles() {
    compile_workflow(include_str!("../../workflows/unfinished-review.ts")).unwrap();
}

#[test]
fn the_orphan_files_sweep_recipe_compiles_with_one_monthly_trigger() {
    let recipe: serde_json::Value =
        serde_json::from_str(include_str!("../../workflows/orphan-files-sweep.json")).unwrap();
    let source = recipe["source"].as_str().unwrap();
    compile_workflow(source).unwrap();
    let triggers = workflow_triggers_from_source(source).unwrap();
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].cron.as_deref(), Some("35 4 1 * *"));
}

#[test]
fn a_missing_override_falls_back_and_a_present_one_wins() {
    let paths = || ["override.js", "local.js"].into_iter().map(PathBuf::from);
    let only_local = |path: &std::path::Path| path == std::path::Path::new("local.js");
    assert_eq!(first_present(paths(), only_local), Some("local.js".into()));
    assert_eq!(first_present(paths(), |_| true), Some("override.js".into()));
}
