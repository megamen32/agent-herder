use super::*;
use serde_json::json;

const fn session<'a>(key: &'a str, native: &'a str, workspace: &'a str) -> Candidate<'a> {
    Candidate {
        key,
        native,
        workspace,
    }
}
const A: Candidate = session("a:1", "one", "a");
const B: Candidate = session("a:2", "1", "a");
const C: Candidate = session("b:1", "one", "b");
const D: Candidate = session("a:3", "three", "a");

fn done(id: &str) -> Group {
    Group {
        sources: vec![id.into()],
        primary: id.into(),
        verdict: Verdict::Completed,
        confidence: 1.,
        topic: id.into(),
        reason: "verified".into(),
        handoff: String::new(),
    }
}

#[test]
fn width_and_workspace_order_are_independent() {
    assert_eq!(batch_plan_chunk_size(4096, 2), 2);
    assert_eq!(batch_plan_chunk_size(4095, 32), 7);
    assert_eq!(batch_plan_chunk_size(0, 0), 1);
    assert_eq!(batch_plan_chunk_size(65536, 99), 32);
    assert_eq!(batch_plan_chunk_size(4096, 0), 8);
    let chunks = partition(&[A, C, B, D], 4096, 2);
    assert_eq!(chunks, [vec![A, B], vec![D], vec![C]]);
}

#[test]
fn cut_chunk_falls_back_without_replacing_healthy_decisions() {
    let fourth = session("a:4", "four", "a");
    let chunks = partition(&[A, B, D, fourth], 4096, 2);
    let healthy = vec![done(D.key), done(fourth.key)];
    let cut = Reply::Unavailable("truncated_output");
    let good = (Reply::Plan(&healthy), None);
    let first = collect(&chunks, &[(cut, None), good]);
    assert_eq!(first, Err("retry unavailable chunk"));
    let batch = collect(&chunks, &[(cut, Some(cut)), good]).unwrap();
    assert_eq!(batch.groups, healthy);
    assert_eq!(batch.omissions, [A, B]);
    assert_eq!(batch.reconcile, ["a"]);
    let repaired = [done(A.key)];
    let repair = (Reply::Plan(&[]), Some(Reply::Plan(&repaired)));
    let batch = collect(&chunks, &[repair, (Reply::Plan(&healthy), None)]).unwrap();
    assert_eq!(batch.omissions, [B]);
    assert_eq!(batch.groups[0], repaired[0]);
    let fatal = (Reply::Unavailable("cancelled"), Some(cut));
    assert!(collect(&chunks, &[fatal, (Reply::Plan(&healthy), None)]).is_err());
}

#[test]
fn aliases_cannot_steal_a_native_id() {
    let s = &[A, B, C];
    for (id, key) in [(json!(1), A.key), (json!("2"), B.key), (json!("S3"), C.key)] {
        assert_eq!(resolve(&id, s, true), Ok(key));
    }
    for id in [json!("1"), json!("one"), json!(4), json!("unknown")] {
        assert!(resolve(&id, s, true).is_err());
    }
    assert_eq!(resolve(&json!("1"), s, false), Ok(B.key));
    assert_eq!(resolve(&json!(C.key), s, false), Ok(C.key));
}
#[test]
fn mixed_workspace_resets_action_but_keeps_duplicates_together() {
    let mut g = done(B.key);
    g.sources = vec![A.key.into(), C.key.into(), B.key.into()];
    g.handoff = "unsafe".into();
    let s = &[A, B, C];
    let parts = enforce_plan_workspace_boundaries(&[g], s).unwrap();
    assert_eq!(parts[0].sources, [A.key, B.key]);
    assert_eq!(parts[0].primary, B.key);
    assert_eq!(parts[1].primary, C.key);
    for p in &parts {
        assert_eq!(p.verdict, Verdict::NeedsHuman);
        assert_eq!(p.confidence, 0.);
        assert!(p.handoff.is_empty());
    }
    coverage(&parts, s).unwrap();
    assert_eq!(missing(&parts[..1], s).unwrap(), [C]);
    assert!(coverage(&parts[..1], s).is_err());
    assert!(missing(&[done(A.key), done(A.key)], s).is_err());
    assert!(missing(&[done(D.key)], s).is_err());
}
#[test]
fn normalization_checks_primary_before_topic_merge() {
    let raw = |id, topic| {
        json!({"source_session_ids":[id],"primary_session_id":id,"topic":topic,
        "verdict":"unfinished","confidence":0.7,"reason":"work"})
    };
    let mut p = json!({"groups":[raw(1,"Ｔask"),raw(2,"task!")]});
    let groups = normalize_plan(&p, &[A, B]).unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].sources, [A.key, B.key]);
    assert_eq!(rank(&groups[0]), 1);
    p["groups"][0]["primary_session_id"] = json!(2);
    assert!(normalize_plan(&p, &[A, B]).is_err());
}
#[test]
fn reconciliation_is_exact_and_human_gate_wins() {
    let mut work = done(A.key);
    work.verdict = Verdict::Unfinished;
    let mut gate = done(B.key);
    gate.verdict = Verdict::NeedsHuman;
    gate.confidence = 0.;
    let mut groups = [work, gate];
    let both = vec!["G1".into(), "G2".into()];
    for bad in [
        vec![],
        vec!["G1".into()],
        vec!["G1".into(); 2],
        vec!["G3".into()],
    ] {
        assert!(reconcile(&groups, &[A, B], &[bad]).is_err());
    }
    let clusters = &[both];
    let merged = reconcile(&groups, &[A, B], clusters).unwrap();
    assert_eq!(merged[0].verdict, Verdict::Unfinished);
    groups[1].confidence = 0.4;
    let merged = reconcile(&groups, &[A, B], clusters).unwrap();
    assert_eq!(merged[0].primary, B.key);
    assert_eq!(merged[0].confidence, 0.4);
    assert!(reconcile(&[done(A.key), done(C.key)], &[A, C], clusters).is_err());
}
#[test]
fn named_executor_and_route_contracts() {
    let title = continuation_title("дубль задачи: проверки API");
    assert_eq!(title, "Автопродолжение — Проверка API");
    assert_eq!(continuation_title(&title), title);
    assert_eq!(clip("a😀", 2), "a");
    assert_eq!(combine("abc", "bc", ";", 3), "abc");
    let live = &[("a", "idle"), ("b", "error")];
    assert_eq!(executor(Ok(live), None), Ok(Some("a")));
    assert_eq!(executor(Ok(&live[1..]), Some(true)), Ok(None));
    assert!(executor(Ok(live), Some(false)).is_err());
    assert!(executor(Ok(&[live[0]; 2]), None).is_err());
    assert!(executor(Err("search failed"), None).is_err());
    for (model, host) in [
        ("glm-5.3-flash", "api.z.ai"),
        ("MiniMax-M3.1-Flash", "api.minimax.io"),
    ] {
        let d = json!({"model":model,"endpoint":format!("https://{host}/v1")});
        let label = route_label(&format!("failed {d}"));
        assert_eq!(label, format!("{model} ({host})"));
    }
    assert_eq!(route_label("oops"), "планировщик");
}
