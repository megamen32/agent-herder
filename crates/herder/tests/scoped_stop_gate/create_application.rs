use super::*;

#[tokio::test]
async fn scoped_create_application_wire_preserves_session_and_deduplicates_prompt() {
    create_wire(&[
        "no_grant",
        "unknown_create",
        "unknown_delivery",
        "not_sent",
        "confirmed",
    ])
    .await;
}

#[tokio::test]
async fn scoped_create_application_wire_returns_before_slow_receipt() {
    create_wire(&["slow"]).await;
}

async fn create_wire(scenarios: &[&'static str]) {
    use herder::{
        application::scoped_stop::{
            create_prompt::FreshSessionGrantPolicy,
            mcp_create::ScopedCreateApplication,
            mcp_read::{ScopedMessageReader, ScopedReadApplication},
            mcp_task_server::ScopedTaskServer,
        },
        mcp::{
            catalog,
            transport::{ApplicationFuture, ApplicationPort},
        },
    };
    use rmcp::ServiceExt;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    struct Create {
        instance: InstanceRef,
        calls: AtomicUsize,
        unknown: bool,
    }
    impl BoundedFreshRootCreate for Create {
        fn instance(&self) -> &InstanceRef {
            &self.instance
        }
        fn create_root_with_options(
            &self,
            key: &str,
            prompt: &str,
            options: &herder::application::scoped_stop::CodexCreateOptions,
        ) -> Result<SessionAddress, SubmitError> {
            assert_eq!(options.cwd.as_deref(), Some("/work/approved-by-owner"));
            assert_eq!(options.reasoning_effort, None);
            assert_eq!(options.service_tier, None);
            self.create_root_bounded(key, prompt)
        }
        fn create_root_bounded(
            &self,
            _: &str,
            prompt: &str,
        ) -> Result<SessionAddress, SubmitError> {
            assert_eq!(prompt, "prompt");
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.unknown {
                Err(SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "lost".into(),
                })
            } else {
                Ok(address())
            }
        }
    }
    struct Submit {
        outcome: &'static str,
        calls: AtomicUsize,
    }
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            p: DispatchPlan,
            m: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            assert_eq!(m, "prompt");
            self.calls.fetch_add(1, Ordering::SeqCst);
            match self.outcome {
                "slow" => {
                    std::thread::sleep(std::time::Duration::from_secs(90));
                    Ok(Admission::from(NativeReceipt {
                        target: p.target,
                        native_id: "turn".into(),
                    }))
                }
                "unknown" => Err(SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "lost".into(),
                }),
                "not_sent" => Err(SubmitError::DefinitelyNotSent {
                    reason: "missing_send_message".into(),
                }),
                _ => Ok(Admission::from(NativeReceipt {
                    target: p.target,
                    native_id: "turn".into(),
                })),
            }
        }
    }
    struct Policy(std::sync::atomic::AtomicBool);
    impl FreshSessionGrantPolicy for Policy {
        fn session_write_grant(
            &self,
            p: &PrincipalId,
            _: &InstanceRef,
            s: &SessionRef,
        ) -> Result<Option<Grant>, ()> {
            Ok(self.0.load(Ordering::SeqCst).then(|| Grant {
                principal: p.clone(),
                resource: PrivateResource::Session(s.clone()),
                action: Action::Write,
            }))
        }
        fn session_read_grant(
            &self,
            p: &PrincipalId,
            _: &InstanceRef,
            s: &SessionRef,
        ) -> Result<Option<Grant>, ()> {
            Ok(self.0.load(Ordering::SeqCst).then(|| Grant {
                principal: p.clone(),
                resource: PrivateResource::Session(s.clone()),
                action: Action::Read,
            }))
        }
    }
    struct Reader;
    impl ScopedMessageReader for Reader {
        fn read_messages(&mut self, a: &SessionAddress) -> Result<Value, ()> {
            assert_eq!(*a, address());
            Ok(json!({"messages":[{"text":"fixture-read"}],"coverage":"complete"}))
        }
    }
    struct App {
        create: ScopedCreateApplication<Create, Issuer, Generation, FixtureReader, Submit, Policy>,
        db: PathBuf,
        gate: PathBuf,
        instance: InstanceRef,
        base: Vec<Grant>,
        policy: Arc<Policy>,
    }
    impl ApplicationPort for App {
        fn call<'a>(
            &'a self,
            id: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if matches!(request, catalog::Request::Create(_)) {
                    return self.create.call(id, request).await;
                }
                let catalog::Request::Session(catalog::Session::Messages {
                    ref session_ref, ..
                }) = request
                else {
                    return None;
                };
                let Caller::Principal(p) = id.caller() else {
                    return Some(rmcp::model::CallToolResult::structured_error(
                        json!({"code":"unauthorized","effect":"none"}),
                    ));
                };
                let s = SessionRef(session_ref.clone());
                let mut grants = self.base.clone();
                if let Some(g) = self
                    .policy
                    .session_read_grant(&p.id, &self.instance, &s)
                    .unwrap()
                {
                    grants.push(g)
                }
                ScopedReadApplication::new(
                    ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority-1".into())
                        .unwrap(),
                    self.instance.clone(),
                    grants,
                    Reader,
                )
                .call(id, request)
                .await
            })
        }
    }
    async fn request(
        w: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        v: Value,
    ) -> Value {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
    }
    for version in [3, 4] {
        for &scenario in scenarios {
            if scenario == "slow" && version == 3 {
                continue;
            }
            let f = Fixture::new();
            if version == 4 {
                f.migrate_v4();
            }
            let target = address();
            let authority = Arc::new(f.authority());
            let base:Vec<_>=grants().into_iter().filter(|g|matches!(&g.resource,PrivateResource::Resource(r) if r.starts_with("instance:"))).collect();
            let creator = Arc::new(Create {
                instance: target.instance.clone(),
                calls: AtomicUsize::new(0),
                unknown: scenario == "unknown_create",
            });
            let sender = Arc::new(Submit {
                outcome: if scenario == "unknown_delivery" {
                    "unknown"
                } else {
                    scenario
                },
                calls: AtomicUsize::new(0),
            });
            let policy = Arc::new(Policy(std::sync::atomic::AtomicBool::new(
                scenario != "no_grant",
            )));
            let app = Arc::new(App {
                create: ScopedCreateApplication::new(
                    authority.clone(),
                    "profile-ref".into(),
                    base.clone(),
                    creator.clone(),
                    Arc::new(Issuer),
                    Arc::new(Generation),
                    Arc::new(FixtureReader {
                        target: target.clone(),
                        reads: AtomicUsize::new(0),
                        db: f.db.clone(),
                    }),
                    sender.clone(),
                    policy.clone(),
                    "9999-12-31T23:59:59Z".into(),
                )
                .unwrap()
                .with_codex_owner("alice".into(), false),
                db: f.db.clone(),
                gate: f.gate.clone(),
                instance: target.instance,
                base: base.clone(),
                policy: policy.clone(),
            });
            let reconcile_reader = Arc::new(FixtureReader {
                target: address(),
                reads: AtomicUsize::new(0),
                db: f.db.clone(),
            });
            let reconciler = Arc::new(
                herder::application::scoped_stop::task_reconcile::ScopedReceiptReconciler::new(
                    authority.clone(),
                    reconcile_reader,
                ),
            );
            let server = ScopedTaskServer::new(identity(), base.clone(), authority, app.clone())
                .with_create_queue(app)
                .with_create_policy(policy.clone())
                .with_reconciler(reconciler);
            let (client, io) = tokio::io::duplex(65536);
            let job =
                tokio::spawn(
                    async move { server.serve(io).await.unwrap().waiting().await.unwrap() },
                );
            let (r, mut w) = tokio::io::split(client);
            let mut lines = BufReader::new(r).lines();
            let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"},"principal":"alice"});
            let args = json!({"instance_ref":"profile-ref","prompt":"prompt","project_ref":"/work/approved-by-owner","request_key":"key"});
            let create = |id| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":args}});
            if scenario == "slow" {
                let first = tokio::time::timeout(
                    std::time::Duration::from_secs(45),
                    request(&mut w, &mut lines, create(1)),
                )
                .await
                .expect("session_create must return before the client deadline");
                let task = first["result"]["taskId"].as_str().expect("working handle");
                let again = request(&mut w, &mut lines, create(2)).await;
                assert_eq!(again["result"]["taskId"], task, "{again}");
                let mut ordinary = create(4);
                ordinary["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] =
                    json!({});
                let pending = request(&mut w, &mut lines, ordinary.clone()).await;
                let body = &pending["result"]["structuredContent"];
                assert_eq!(body["task_ref"], task, "{pending}");
                assert_eq!(body["create"]["effect"], "pending", "{pending}");
                assert_eq!(body["create"]["session_ref"], "issued", "{pending}");
                let poll = || json!({"jsonrpc":"2.0","id":3,"method":"tasks/get","params":{"_meta":meta,"taskId":task}});
                let result = tokio::time::timeout(std::time::Duration::from_secs(100), async {
                    loop {
                        let reply = request(&mut w, &mut lines, poll()).await;
                        if reply["result"]["status"] == "completed" {
                            break reply;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(
                    result["result"]["result"]["structuredContent"]["create"]["session_ref"],
                    "issued",
                    "{result}"
                );
                let done = request(&mut w, &mut lines, ordinary).await;
                assert_eq!(
                    done["result"]["structuredContent"]["create"]["session_ref"], "issued",
                    "{done}"
                );
                assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
                assert_eq!(sender.calls.load(Ordering::SeqCst), 1);
                drop(w);
                job.abort();
                continue;
            }
            let no_tasks_meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"unsupported","version":"1"}});
            // Task support changes the reply envelope, not admission or the request key.
            let no_tasks=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":90,"method":"tools/call","params":{"_meta":no_tasks_meta,"name":"session_create","arguments":args}})).await;
            assert!(no_tasks.get("error").is_none(), "{no_tasks}");
            assert_eq!(no_tasks["result"]["resultType"], "complete", "{no_tasks}");
            assert!(no_tasks["result"]["taskId"].is_null(), "{no_tasks}");
            assert!(
                no_tasks["result"]["structuredContent"].is_object(),
                "{no_tasks}"
            );
            assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
            let first = request(&mut w, &mut lines, create(1)).await;
            assert_eq!(first["result"]["resultType"], "task", "{first}");
            let task = first["result"]["taskId"].as_str().unwrap().to_owned();
            if scenario == "confirmed" {
                assert_eq!(first["result"]["status"], "completed");
            }
            let poll=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{"_meta":meta,"taskId":task}})).await;
            assert_eq!(poll["result"]["status"], "completed", "{poll}");
            let data = &poll["result"]["result"]["structuredContent"];
            match scenario {
                "unknown_create" => assert_eq!(data["create"]["effect"], "unknown"),
                "no_grant" => {
                    assert_eq!(data["create"]["effect"], "confirmed");
                    assert_eq!(data["create"]["session_ref"], "issued");
                    assert_eq!(data["prompt"]["effect"], "none");
                    assert_ne!(data["effect"], "none");
                }
                "unknown_delivery" => assert_eq!(data["prompt"]["effect"], "unknown"),
                "not_sent" => {
                    assert_eq!(data["prompt"]["code"], "adapter_refused");
                    assert_eq!(data["prompt"]["reason"], "missing_send_message");
                    assert!(!data.to_string().contains("private diagnostic"));
                }
                _ => assert_eq!(data["prompt"]["outcome"], "confirmed"),
            };
            if scenario == "confirmed" {
                policy.0.store(false, Ordering::SeqCst);
                let revoked=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":80,"method":"tasks/get","params":{"_meta":meta,"taskId":task}})).await;
                assert!(
                    revoked.get("error").is_some(),
                    "revoked session read must deny cached aggregate: {revoked}"
                );
                assert!(
                    f.authority()
                        .get_create_task_with_policy(
                            &identity(),
                            &base,
                            &task,
                            Some(policy.as_ref())
                        )
                        .is_err()
                );
                assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
                assert_eq!(sender.calls.load(Ordering::SeqCst), 1);
                policy.0.store(true, Ordering::SeqCst);
            }
            if scenario == "no_grant" {
                policy.0.store(true, Ordering::SeqCst);
            }
            let again = request(&mut w, &mut lines, create(3)).await;
            assert_eq!(again["result"]["resultType"], "task", "{again}");
            if scenario == "not_sent" {
                let id = again["result"]["taskId"].as_str().unwrap();
                let replay=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":81,"method":"tasks/get","params":{"_meta":meta,"taskId":id}})).await;
                assert_eq!(
                    replay["result"]["result"]["structuredContent"]["prompt"]["code"],
                    "adapter_refused",
                    "{replay}"
                );
                assert_eq!(
                    replay["result"]["result"]["structuredContent"]["prompt"]["reason"],
                    "missing_send_message"
                );
                assert_eq!(
                    replay["result"]["result"]["structuredContent"]["create"]["session_ref"],
                    "issued"
                );
                let db = Connection::open(&f.db).unwrap();
                let child: String = db
                    .query_row(
                        "SELECT task_id FROM intents WHERE state='rejected' AND target='issued'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                drop(db);
                let mut read_grants = grants();
                read_grants.push(Grant {
                    principal: PrincipalId("alice".into()),
                    resource: PrivateResource::Session(SessionRef("issued".into())),
                    action: Action::Read,
                });
                assert!(
                    f.authority()
                        .get_delivery_task(&identity(), &read_grants, &child)
                        .unwrap()
                        .is_some()
                );
            }

            let third = request(&mut w, &mut lines, create(5)).await;
            assert_eq!(third["result"]["resultType"], "task", "{third}");
            assert_eq!(third["result"]["taskId"], task, "{third}");
            if scenario == "not_sent" {
                let id = third["result"]["taskId"].as_str().unwrap();
                let projected=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":82,"method":"tasks/get","params":{"_meta":meta,"taskId":id}})).await;
                assert_eq!(
                    projected["result"]["result"]["structuredContent"]["prompt"]["code"],
                    "adapter_refused",
                    "{projected}"
                );
                assert_eq!(
                    projected["result"]["result"]["structuredContent"]["prompt"]["reason"],
                    "missing_send_message"
                );
            }

            if scenario == "confirmed" {
                assert_eq!(third["result"]["status"], "completed");
                let repeated_task = third["result"]["taskId"].as_str().unwrap();
                let recovered=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":7,"method":"tasks/get","params":{"_meta":meta,"taskId":repeated_task}})).await;
                assert_eq!(
                    recovered["result"]["result"]["structuredContent"]["prompt"]["outcome"],
                    "confirmed"
                );
            }
            let conflict=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":"profile-ref","prompt":"prompt","project_ref":"/work/second","request_key":"key"}}})).await;
            assert_eq!(conflict["result"]["resultType"], "complete", "{conflict}");
            assert_eq!(conflict["result"]["isError"], true);
            assert!(conflict["result"]["taskId"].is_null());
            assert_eq!(
                conflict["result"]["structuredContent"]["code"], "idempotency_conflict",
                "{conflict}"
            );
            assert_eq!(conflict["result"]["structuredContent"]["effect"], "none");
            assert_eq!(
                conflict["result"]["structuredContent"]["retry"],
                "forbidden"
            );
            let original=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":6,"method":"tasks/get","params":{"_meta":meta,"taskId":task}})).await;
            assert_eq!(original["result"]["status"], "completed");
            if scenario == "no_grant" {
                assert_eq!(
                    original["result"]["result"]["structuredContent"]["prompt"]["code"],
                    "session_write_grant_required"
                );
            }
            assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                sender.calls.load(Ordering::SeqCst),
                if scenario == "unknown_create" { 0 } else { 1 }
            );
            if scenario != "unknown_create" {
                let read=request(&mut w,&mut lines,json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":"issued"}}})).await;
                assert_eq!(
                    read["result"]["structuredContent"]["page"]["messages"][0]["text"],
                    "fixture-read",
                    "{read}"
                );
            }
            drop(w);
            drop(lines);
            job.await.unwrap();
        }
    }
}

#[tokio::test]
async fn native_create_attribution_uses_authenticated_parent_session() {
    check_native_create_attribution(false, None).await;
}

#[tokio::test]
async fn native_create_preserves_bound_creator_and_explicit_cloud_parent() {
    check_native_create_attribution(true, None).await;
}

#[tokio::test]
async fn recovered_create_keeps_stored_opt_out_and_warns_on_conflicting_enrollment() {
    check_native_create_attribution(false, Some(catalog::OnComplete::None)).await;
}

async fn check_native_create_attribution(explicit: bool, initial: Option<catalog::OnComplete>) {
    use herder::application::scoped_stop::{
        create_prompt::NoAdditionalGrant, mcp_create::ScopedCreateApplication,
    };
    use herder::mcp::transport::ApplicationPort;
    struct Submit;
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            plan: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            Ok(Admission::from(NativeReceipt {
                target: plan.target,
                native_id: "turn-1".into(),
            }))
        }
    }
    let f = Fixture::new();
    let authority = Arc::new(f.authority());
    let app = ScopedCreateApplication::new(
        authority,
        "isolated".into(),
        grants(),
        Arc::new(Creator(address().instance.clone())),
        Arc::new(Issuer),
        Arc::new(Generation),
        Arc::new(FixtureReader {
            target: address(),
            reads: AtomicUsize::new(0),
            db: f.db.clone(),
        }),
        Arc::new(Submit),
        Arc::new(NoAdditionalGrant),
        "9999-12-31T23:59:59Z".into(),
    )
    .unwrap();
    let parent = catalog::DeliveryPeer {
        host_id: "lead-host".into(),
        harness: "openchamber".into(),
        native_session_id: "lead-session".into(),
    };
    let identity = identity().with_caller_session(Some(parent.clone()));
    let cloud = catalog::DeliveryPeer {
        host_id: "claude-web".into(),
        harness: "claude".into(),
        native_session_id: "session_01abc".into(),
    };
    let request = |sender, on_complete| catalog::Request::Create(catalog::Create::Create {
        on_complete,
        sender,
        settings: None,
        instance_ref: "isolated".into(),
        project_ref: None,
        model: None,
        reasoning_effort: None,
        service_tier: None,
        prompt: "prompt".into(),
        attachments: None,
        request_key: "callback-parent".into(),
    });
    let muted = initial.is_some();
    let result = app.call(&identity, request(explicit.then(|| cloud.clone()), initial)).await.unwrap();
    assert_eq!(result.is_error, Some(false));
    let db = Connection::open(&f.db).unwrap();
    let raw: String = db.query_row(
        "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
        rusqlite::params![serde_json::json!(["attribution", "issued"]).to_string(), "created_by"],
        |row| row.get(0),
    ).unwrap();
    let record: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(record["created_by_session"], serde_json::to_value(&parent).unwrap());
    assert_eq!(record["parent_session"], serde_json::to_value(if explicit { &cloud } else { &parent }).unwrap());
    if explicit { return; }
    if muted {
        assert_eq!(record["callback_disabled"], true);
    } else {
        let callback = herder::application::completion::callback_descriptor(&db, "issued", None).unwrap();
        assert_eq!(callback["parent"], serde_json::to_value(parent).unwrap());
        assert_ne!(callback["reason"], "no_parent", "{callback}");
    }

    // Recover the same receipt with a cloud sender. The stored parent is local.
    let retry = app.call(&identity, request(Some(cloud.clone()), None)).await.unwrap();
    assert_eq!(retry.is_error, Some(false));
    let enrolled: String = db.query_row(
        "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='turn-1'",
        [r#"["cloud-completion","issued"]"#],
        |row| row.get(0),
    ).unwrap();
    let callback: herder::application::claude_web_parent::CloudCompletion =
        serde_json::from_str(&enrolled).unwrap();
    assert_eq!(callback.sender, cloud);
    if muted {
        let other = catalog::DeliveryPeer { native_session_id: "session_02abc".into(), ..cloud };
        let conflict = app.call(&identity, request(Some(other), None)).await.unwrap();
        assert_eq!(conflict.is_error, Some(false));
        assert_eq!(conflict.structured_content.unwrap()["warnings"][0]["code"], "callback_enrollment_failed");
    }
}
