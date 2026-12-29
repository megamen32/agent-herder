use super::*;

#[tokio::test]
async fn expired_question_is_cancelled_without_delivery_after_restart() {
    let owner = Owner::new("parent");
    let routes = registry(&[&owner]);
    let mut request = owner.timer("question", past());
    let catalog::Automation::Create {
        rule:
            catalog::AutomationRule::Timer {
                binding,
                trigger: catalog::TimerTrigger::At { at },
                ..
            },
        ..
    } = &mut request
    else {
        unreachable!()
    };
    *binding = Some(catalog::WaitBinding {
        expires_at: Some(at.clone()),
        human_request_id: Some("q".into()),
        turns: Default::default(),
    });
    let first = call(&owner.app(routes.clone()), request).await;
    let app = owner.app(routes);
    app.reconcile_registered(&identity()).await;
    let receipt = get(&app, &reference(&first)).await;
    assert_eq!(receipt["rule"]["binding"]["human_request_id"], "q");
    assert_eq!(receipt["status"], "cancelled");
    assert_eq!(owner.native.submits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn import_cannot_rebind_an_old_turn_to_the_current_one() {
    let parent = Owner::new("parent");
    let child = Owner::new("child");
    let app = parent.app(registry(&[&parent, &child]));
    let mut request = parent.depends("join", vec![child.session.clone()]);
    let catalog::Automation::Create {
        rule: catalog::AutomationRule::SessionCompletion { binding, .. },
        ..
    } = &mut request
    else {
        unreachable!()
    };
    *binding = Some(catalog::WaitBinding {
        expires_at: None,
        human_request_id: None,
        turns: [(child.session.clone(), "previous".into())].into(),
    });
    assert_eq!(call(&app, request).await["code"], "dependency_turn_changed");
}

#[tokio::test]
async fn claude_web_wait_admission_is_durable_without_a_local_claude_session() {
    let owner = Owner::new("parent");
    let routes = registry(&[&owner]);
    let request = catalog::Automation::Create {
        session_ref: "claude-web:session_probe".into(),
        rule: catalog::AutomationRule::Timer {
            binding: None,
            trigger: catalog::TimerTrigger::Delay { delay_ms: 60_000 },
            wake_message: "wake probe".into(),
        },
        request_key: "cloud-delay".into(),
    };
    let first = call(&owner.app(routes.clone()), request.clone()).await;
    assert_eq!(first["status"], "armed", "{first}");
    assert_eq!(first["owner"]["harness"], "claude");
    assert_eq!(first["owner"]["node_ref"], "claude-web");
    assert_eq!(first["owner"]["native_session_id"], "session_probe");
    let retry = call(&owner.app(routes), request).await;
    assert_eq!(retry["due_unix_ms"], first["due_unix_ms"]);
    assert_eq!(retry["rule_ref"], first["rule_ref"]);
}

#[tokio::test]
async fn explicitly_bound_completed_turn_remains_an_immediate_join() {
    let parent = Owner::new("parent");
    let child = Owner::new("child");
    child.native.set("turn-child", NativeTurnStatus::Completed);
    let app = parent.app(registry(&[&parent, &child]));
    let mut request = parent.depends("explicit-completed", vec![child.session.clone()]);
    let catalog::Automation::Create {
        rule: catalog::AutomationRule::SessionCompletion { binding, .. }, ..
    } = &mut request else { unreachable!() };
    *binding = Some(catalog::WaitBinding {
        expires_at: None,
        human_request_id: None,
        turns: [(child.session.clone(), "turn-child".into())].into(),
    });
    let first = call(&app, request).await;
    assert_eq!(first["dependencies"][0]["wait_for_next"], false);
    app.reconcile_registered(&identity()).await;
    app.reconcile_registered(&identity()).await;
    assert_eq!(get(&app, &reference(&first)).await["status"], "confirmed");
    assert_eq!(parent.native.submits.load(Ordering::SeqCst), 1);
}
