use super::*;
use Effect::*;
use Plan::*;

fn call(op: Op) -> Call {
    Call {
        harness: "alias",
        id: "thread",
        op,
    }
}

#[test]
fn forwards_original_arguments_and_preserves_receipts() {
    let input = json!({"inputId":"one","cwd":"/project","title":"title","humanRequested":false,"extension":[1,2]});
    let yes = Checks {
        adapter: Some("ZCode"),
        supported: true,
        ..Default::default()
    };
    for op in [Create(&input), Named(&input), Convert(&input), Models] {
        assert_eq!(plan(call(op), &Checks::default()), Invoke(call(op)));
    }
    for op in [
        ChangeModel("zai/GLM-5.3-Flash$high"),
        GetTier,
        SetTier("fast"),
        Queue,
        ResumeQueue(&input),
        PermissionState,
    ] {
        assert_eq!(plan(call(op), &yes), Invoke(call(op)));
    }
    let mode = json!({"hostId":"host","inputId":"one","expectedCurrentMode":"ask","mode":"auto"});
    assert!(matches!(plan(call(Mode(&mode)),&yes),Return(v) if v["state"]=="not_attempted"));
    let yes = Checks {
        can_read_permissions: true,
        ..yes
    };
    assert_eq!(
        plan(call(Mode(&mode)), &yes),
        SetModeOnce(
            json!({"hostId":"host","inputId":"one","expectedCurrentMode":"ask","mode":"auto","harness":"alias","sessionId":"thread"})
        )
    );
    for (op, receipt) in [
        (
            Convert(&input),
            json!({"ok":false,"visibilityCause":"database-mismatch","stayed":{"harness":"codex"}}),
        ),
        (
            ResumeQueue(&input),
            json!({"ok":true,"pending":true,"inputId":"one"}),
        ),
        (
            ResumeQueue(&input),
            json!({"ok":false,"admissionUnknown":true}),
        ),
    ] {
        assert_eq!(read_result(call(op), receipt.clone()), receipt);
        if receipt["ok"] == false {
            assert!(finish(call(op), &receipt, "now").is_empty())
        }
    }
}

#[test]
fn missing_capabilities_are_terminal() {
    let no = Checks {
        adapter: Some("ZCode"),
        ..Default::default()
    };
    assert_eq!(
        plan(call(Queue), &Checks::default()),
        Missing("Harness 'alias' is not configured".into())
    );
    for op in [Queue, PermissionState] {
        assert_eq!(plan(call(op), &no), Return(Value::Null))
    }
    let options = json!({"inputId":"one"});
    for (op, key, expected) in [
        (
            ChangeModel("m"),
            "error",
            json!("ZCode does not expose model switching"),
        ),
        (GetTier, "canSet", json!(false)),
        (SetTier("normal"), "appliesTo", json!("subsequent-turns")),
        (ResumeQueue(&options), "inputId", json!("one")),
        (ResumeQueue(&options), "status", json!("not-submitted")),
        (Mode(&options), "state", json!("not_attempted")),
    ] {
        let Return(result) = plan(call(op), &no) else {
            panic!()
        };
        assert_eq!(result[key], expected);
    }
}

#[test]
fn fork_checks_both_admissions_and_records_before_publish() {
    let c = call(Fork {
        message: Some("task"),
        human: false,
    });
    let mut checks = Checks {
        adapter: Some("A"),
        supported: true,
        ..Default::default()
    };
    for (first, held, final_check) in [
        (Err("a"), true, Ok(())),
        (Ok(()), true, Ok(())),
        (Ok(()), false, Err("b")),
        (Ok(()), false, Ok(())),
    ] {
        checks.fork = Some(ForkChecks {
            first,
            held,
            final_check,
        });
        let decision = plan(c, &checks);
        if let Err(reason) = first.and(final_check) {
            assert_eq!(
                decision,
                Return(json!({"ok":false,"notSubmitted":true,"nonRetryable":true,"error":reason}))
            )
        } else if held {
            assert!(matches!(decision,Return(v) if v["ok"]==false))
        } else {
            assert_eq!(decision, Invoke(c))
        }
    }
    let human = call(Fork {
        message: None,
        human: true,
    });
    assert_eq!(plan(human, &checks), ReleaseStopThenInvoke(human));
    checks.supported = false;
    assert!(
        matches!(plan(human,&checks),ReleaseStopThenReturn(v) if v["error"]=="A does not expose native session forking")
    );
    let result = json!({"ok":true,"sessionId":"copy"});
    assert_eq!(
        finish(c, &result, "now"),
        vec![
            Record(
                json!({"provider":"alias","sessionKey":"alias:copy","parentKey":"alias:thread","role":"fork","task":"task","source":"supervisor","createdAt":"now"})
            ),
            Publish("alias", "copy", "created")
        ]
    );
    assert_eq!(
        finish(c, &json!({"ok":true}), "now"),
        vec![Publish("alias", "thread", "changed")]
    );
}

#[test]
fn named_intro_and_arming_follow_result_identity() {
    let req = json!({"humanRequested":false});
    let mut result = json!({"ok":true,"sessionId":"child","harness":"resolved","adopted":true});
    assert_eq!(
        finish(call(Create(&req)), &result, "now"),
        vec![
            Publish("resolved", "child", "created"),
            IntroBestEffort("resolved", "child", true)
        ]
    );
    assert_eq!(
        finish(call(Named(&req)), &result, "now"),
        vec![
            IntroBestEffort("resolved", "child", false),
            ArmIfFound("resolved", "child"),
            Publish("resolved", "child", "changed")
        ]
    );
    result["ok"] = json!(false);
    assert_eq!(
        finish(call(Named(&req)), &result, "now"),
        vec![IntroBestEffort("resolved", "child", false)]
    );
    assert!(finish(call(Create(&req)), &result, "now").is_empty());
}

#[test]
fn permission_requires_exact_fresh_pending_request_and_never_replays() {
    let c = call(Reply {
        host: "h",
        request: "p",
        response: "allow",
        remember: true,
    });
    let mut state = json!({"target":{"hostId":"h","harness":"alias","sessionId":"thread"},"pendingRequests":[{"id":"p","canRespond":true}]});
    assert!(exact(c, &state));
    assert_eq!(read_result(call(PermissionState), state.clone()), state);
    let first = state.clone();
    let decide = |state: &Value, prior| {
        plan(
            c,
            &Checks {
                adapter: Some("A"),
                supported: true,
                can_read_permissions: true,
                reply: Some(ReplyChecks {
                    first_read: &first,
                    locked_state: Ok(state),
                    prior,
                }),
                fork: None,
            },
        )
    };
    assert_eq!(decide(&state, None), Invoke(c));
    assert_eq!(
        finish(c, &json!({"ok":true}), "now"),
        vec![Publish("alias", "thread", "changed")]
    );
    state["pendingRequests"] = json!([]);
    assert_eq!(
        decide(&state, Some(("allow", true))),
        Return(json!({"ok":true}))
    );
    for prior in [None, Some(("deny", true)), Some(("allow", false))] {
        assert!(matches!(decide(&state,prior),Return(v) if v["ok"]==false))
    }
    for key in ["hostId", "sessionId", "harness"] {
        let mut wrong = state.clone();
        wrong["target"][key] = json!("other");
        assert!(matches!(decide(&wrong,Some(("allow",true))),Return(v) if v["ok"]==false));
        if key != "hostId" {
            assert_eq!(read_result(call(PermissionState), wrong), Value::Null)
        }
    }
}

#[test]
fn catalog_preserves_selected_model_and_metadata() {
    let cache = json!({"models":["m",{"id":"other"}],"observedAtMs":1});
    assert_eq!(
        read_result(call(Models), cache)["models"],
        json!(["m", "other"])
    );
    let id = "zai/GLM-5.3-Flash$high";
    assert_eq!(
        read_result(
            call(Models),
            json!({"models":[{"id":id}],"observedAtMs":1,"provider":"alias"})
        ),
        json!({"models":[id],"observedAtMs":1,"provider":"alias","refreshedAt":"1970-01-01T00:00:00.001Z","refreshing":false,"stale":false})
    );
}

#[test]
fn native_lineage_uses_native_ids_and_keeps_role() {
    let input = json!({"provider":"claude-acp","sessionId":"child","nativeSessionId":"native-child","parentProvider":"claude-acp","parentSessionId":"root","parentNativeSessionId":"native-root","role":"worker"});
    assert_eq!(
        spawn(&input, "now"),
        json!({"sessionKey":"claude-acp:native-child","parentKey":"claude-acp:native-root","provider":"claude-acp","role":"worker","source":"supervisor","createdAt":"now"})
    );
}
