//! Read the actual durable wait rules after admission, not a synthetic graph.
use super::*;
use herder::application::scoped_stop::wait_automation::armed_session_wait_edges;
use serde_json::json;
use std::collections::BTreeSet;

struct MultiPolicy {
    instance: InstanceRef,
    refs: BTreeSet<String>,
}
impl FreshSessionGrantPolicy for MultiPolicy {
    fn session_read_grant(
        &self,
        p: &PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok(
            (p.0 == "alice" && i == &self.instance && self.refs.contains(&s.0)).then(|| Grant {
                principal: p.clone(),
                resource: PrivateResource::Session(s.clone()),
                action: Action::Read,
            }),
        )
    }
    fn session_write_grant(
        &self,
        p: &PrincipalId,
        i: &InstanceRef,
        s: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok(self.session_read_grant(p, i, s)?.map(|mut g| {
            g.action = Action::Write;
            g
        }))
    }
}
struct Turns(AtomicBool);
impl NativeTurnReader for Turns {
    fn current_turn(&self, target: &SessionAddress) -> Result<Option<NativeTurn>, ReadError> {
        let completed = target.native_session_id == "native-a" && self.0.load(Ordering::SeqCst);
        Ok(Some(NativeTurn {
            turn_id: format!("turn-{}", target.native_session_id),
            status: if completed {
                NativeTurnStatus::Completed
            } else {
                NativeTurnStatus::Running
            },
            last_assistant: None,
            failure: None,
        }))
    }
}
fn add_session(parent: &Owner, label: &str) -> String {
    let name = format!("session-{label}");
    let issuer = Issuer(name.clone());
    let created = parent
        .store
        .authority()
        .create_fresh_root(
            &identity(),
            &Owner::grants_for(&parent.instance),
            &Creator(SessionAddress {
                instance: parent.instance.clone(),
                native_session_id: format!("native-{label}"),
            }),
            &issuer,
            &issuer,
            CreateRequest {
                intent_id: &format!("create-{label}"),
                task_id: &format!("create-task-{label}"),
                request_key: label,
                specification: "fixture",
                now: "now",
                retain_until: "later",
            },
        )
        .unwrap();
    assert_eq!(created, CreateResult::Created(SessionRef(name.clone())));
    name
}
fn project(
    parent: &Owner,
    already: &BTreeSet<(String, String)>,
    authorized: impl FnMut(&str) -> bool,
) -> Value {
    let db =
        Connection::open_with_flags(&parent.store.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    db.execute_batch("BEGIN").unwrap();
    armed_session_wait_edges(
        &parent.store.authority(),
        &db,
        "alice",
        &parent.instance,
        "fixture-harness",
        already,
        authorized,
    )
    .unwrap()
}

#[tokio::test]
async fn armed_wait_projection_reads_only_current_pending_dependencies_and_deduplicates() {
    let parent = Owner::new("parent");
    let a = add_session(&parent, "a");
    let b = add_session(&parent, "b");
    let refs = BTreeSet::from([parent.session.clone(), a.clone(), b.clone()]);
    let policy = Arc::new(MultiPolicy {
        instance: parent.instance.clone(),
        refs: refs.clone(),
    });
    let turns = Arc::new(Turns(AtomicBool::new(false)));
    let authority = parent.store.authority();
    let source = Arc::new(DependencySource::new(
        authority.clone(),
        parent.instance.clone(),
        "fixture-harness".into(),
        PrincipalId("alice".into()),
        Owner::grants_for(&parent.instance),
        policy.clone(),
        turns.clone(),
    ));
    let routes = Arc::new(DependencyRegistry::new());
    routes.configure(vec![source.clone()]).unwrap();
    let deliver = Arc::new(
        ScopedDeliverApplication::new(
            authority.clone(),
            parent.instance.clone(),
            Owner::grants_for(&parent.instance),
            parent.native.clone(),
            parent.native.clone(),
            "9999-12-31T23:59:59Z".into(),
        )
        .unwrap()
        .with_delivery_mode(SendMode::Start)
        .unwrap()
        .with_policy(policy.clone()),
    );
    let app = WaitAutomationApplication::new(
        source,
        routes,
        deliver,
        catalog::DeliveryMode::Start,
        Arc::new(ScopedReceiptReconciler::new(
            authority,
            parent.native.clone(),
        )),
        policy,
    );
    let first = call(&app, parent.depends("armed", vec![a.clone(), b.clone()])).await;
    assert_eq!(first["status"], "armed");
    let duplicate = call(&app, parent.depends("duplicate", vec![a.clone()])).await;
    assert_eq!(duplicate["status"], "armed");
    let non_session = call(
        &app,
        parent.timer("timer", catalog::TimerTrigger::Delay { delay_ms: 60_000 }),
    )
    .await;
    assert_eq!(non_session["status"], "armed");
    let edge = |target: &str| json!({"waiter":parent.session,"target":target,"armed":true});
    let empty = BTreeSet::new();
    let visible = |r: &str| refs.contains(r);
    let all = project(&parent, &empty, visible);
    assert_eq!(
        all,
        json!({"scope":"authorized_armed_session_waits","complete":true,"edges":[edge(&a), edge(&b)],"external_waits":[{"waiter":parent.session,"kind":"timer","target_ref":reference(&non_session),"due_unix_ms":non_session["due_unix_ms"]}]})
    );
    let queued = BTreeSet::from([(parent.session.clone(), a.clone())]);
    assert_eq!(
        project(&parent, &queued, visible)["edges"],
        json!([edge(&b)])
    );
    let denied = project(&parent, &empty, |r| visible(r) && r != b);
    assert_eq!(denied["complete"], false);
    assert_eq!(denied["edges"], json!([edge(&a)]));
    assert!(!denied.to_string().contains(&b));
    let paused = call(
        &app,
        catalog::Automation::Pause {
            rule_ref: reference(&duplicate),
            revision: duplicate["revision"].as_u64().unwrap(),
        },
    )
    .await;
    assert_eq!(paused["status"], "paused");
    turns.0.store(true, Ordering::SeqCst);
    app.reconcile_registered(&identity()).await;
    assert_eq!(get(&app, &reference(&first)).await["status"], "armed");
    assert_eq!(
        project(&parent, &empty, visible)["edges"],
        json!([edge(&b)])
    );
    // Missing durable state is not absence of waits or an opportunity to infer
    // a phase from the registration alone.
    parent.store.change(&format!("DELETE FROM settings WHERE scope='automation:canonical-wait:alice' AND setting_key='state:{}'", reference(&first)));
    assert_eq!(
        project(&parent, &empty, visible),
        json!({"scope":"authorized_armed_session_waits","complete":false,"edges":[],"external_waits":[{"waiter":parent.session,"kind":"timer","target_ref":reference(&non_session),"due_unix_ms":non_session["due_unix_ms"]}]})
    );
}

#[tokio::test]
async fn armed_projection_does_not_expose_a_dependency_owned_by_another_instance() {
    let parent = Owner::new("parent");
    let foreign = Owner::new("foreign");
    let app = parent.app(registry(&[&parent, &foreign]));
    let created = call(
        &app,
        parent.depends("foreign-wait", vec![foreign.session.clone()]),
    )
    .await;
    assert_eq!(created["status"], "armed");
    // A caller which erroneously says yes to every reference still cannot
    // expand the snapshot's per-instance authority.
    assert_eq!(
        project(&parent, &BTreeSet::new(), |_| true),
        json!({"scope":"authorized_armed_session_waits","complete":false,"edges":[],"external_waits":[]})
    );
}


#[tokio::test]
async fn armed_external_waits_show_only_authorized_admitted_timer_and_workflow() {
    use herder::application::automation_jobs::JobRegistry;
    let parent = Owner::new("parent");
    let jobs = Arc::new(JobRegistry::open(parent.store.root.join("jobs.json")).unwrap());
    let run = jobs.start("workflow", "fixture", Some(parent.session.clone())).unwrap();
    jobs.update(&run.id, |job| {
        job.metadata = Some(json!({
            "owner_principal":"alice",
            "owner_instance_id":parent.instance.instance_id,
            "native_exec_policy":"fixture"
        }));
    }).unwrap().unwrap();
    let app = Arc::try_unwrap(parent.app(registry(&[&parent]))).ok().unwrap()
        .with_workflow_jobs(Some(jobs));
    let timer = call(&app, parent.timer("timer", catalog::TimerTrigger::Delay { delay_ms: 60_000 })).await;
    assert_eq!(timer["status"], "armed");
    let workflow = call(&app, catalog::Automation::Create {
        session_ref: parent.session.clone(),
        request_key: "workflow".into(),
        rule: catalog::AutomationRule::WorkflowRunCompletion {
            run_id: run.id.clone(),
            wake_message: "private-message-canary".into()
        }
    }).await;
    assert_eq!(workflow["status"], "armed");
    let empty = BTreeSet::new();
    let visible = |r: &str| r == parent.session.as_str();
    let result = project(&parent, &empty, visible);
    assert_eq!(result["edges"], json!([]));
    assert_eq!(result["complete"], true);
    assert_eq!(result["external_waits"], json!([
        {"waiter":parent.session,"kind":"timer","target_ref":reference(&timer),"due_unix_ms":timer["due_unix_ms"]},
        {"waiter":parent.session,"kind":"workflow_run","target_ref":run.id}
    ]));
    assert!(!result.to_string().contains("private-message-canary"));
    let denied = project(&parent, &empty, |_| false);
    assert_eq!(denied["complete"], false);
    assert_eq!(denied["external_waits"], json!([]));
    assert!(!denied.to_string().contains(&run.id));
    assert_eq!(call(&app, catalog::Automation::Pause {
        rule_ref: reference(&workflow),
        revision: workflow["revision"].as_u64().unwrap()
    }).await["status"], "paused");
    assert_eq!(project(&parent, &empty, visible)["external_waits"], json!([
        {"waiter":parent.session,"kind":"timer","target_ref":reference(&timer),"due_unix_ms":timer["due_unix_ms"]}
    ]));
    // STOP cancels the existing registration and it must disappear.
    parent.stop_and_release();
    let stale = project(&parent, &empty, visible);
    assert_eq!(stale["external_waits"], json!([]));
}
