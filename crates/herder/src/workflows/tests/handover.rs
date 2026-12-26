use super::*;

struct Channel(Mutex<Vec<String>>);
impl ApplicationPort for Channel {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let (target, access) = fleet_route::fleet_route(&request)?;
            assert_eq!(target, fleet_route::FleetTarget::Session("claude-web:chan_01Room"));
            assert_eq!(access, catalog::Access::Mutate);
            let catalog::Request::Deliver(catalog::Deliver::Session { request_key, .. }) = request else { panic!() };
            let mut keys = self.0.lock().unwrap();
            keys.push(request_key);
            Some(if keys.len() == 1 {
                CallToolResult::structured_error(json!({"code":"cloud_session_archived","effect":"none"}))
            } else { CallToolResult::structured(json!({"outcome":"delivered"})) })
        })
    }
}

#[tokio::test]
async fn native_channel_retry_keeps_the_key_across_run_and_position_changes() {
    let dir = tempfile::tempdir().unwrap();
    let port = Arc::new(Channel(Mutex::new(vec![])));
    let app = hosted(dir.path(), port.clone());
    for id in ["one", "two"] {
        let run = app.jobs.admit("workflow", id, None, Some(json!({"workflow":"recipe"})), |_| false).unwrap().0;
        let result = app.execute_immediate(&run.id, &PendingCall {
            key:id.into(), kind:"deliver".into(), issued_rev:0,
            args:json!({"session_ref":"claude-web:chan_01Room","message":"report","request_key":"reset"}),
        }).await;
        if id == "one" { assert!(result.unwrap_err().contains("cloud_session_archived")); }
        else { assert_eq!(result.unwrap()["outcome"], "delivered"); }
    }
    let keys = port.0.lock().unwrap();
    assert_eq!(keys[0], keys[1]);
}

#[test]
fn recorded_refusal_starts_one_deputy_then_returns_one_report_after_restart() {
    let source = compile_workflow(include_str!("../../../workflows/limit-handover.ts")).unwrap();
    let channel = "claude-web:chan_01Room";
    let reset = 1798260000000_u64;
    let events = json!({"data":[
        {"payload":{"type":"result","api_error":"usage_limit_reached","api_error_status":429}},
        {"created_at":"2026-12-26T03:25:30Z","payload":{"type":"rate_limit_event","rate_limit_info":{
            "status":"rejected","rateLimitType":"five_hour","resetsAt":1798260000,
            "unifiedWindows":{"five_hour":{"status":"rejected","utilization":1,"resetsAt":1798260000}}}}}
    ]});
    let mut rows = json!([]);
    let mut sends = vec![];
    let mut letters = vec![];
    let mut asks = 0;
    for time in [reset - 720000, reset, reset + 60000] {
        let mut journal = Journal::new();
        for step in 0..30 {
            let calls = match run_step(&source, &journal, &Value::Null) {
                StepResult::Completed(_) => break,
                StepResult::Suspended(calls) => calls,
                other => panic!("{other:?}"),
            };
            assert!(step < 29);
            for call in calls {
                let args = &call.args;
                let value = match call.kind.as_str() {
                    "state.get" => json!({"enabled":true,"channel":channel,"brief":"rules","folder":"/repo",
                        "project":"project","route":[{"instance_ref":"worker","model":"model"}]}),
                    "state.list" => rows.clone(),
                    "state.set" => {
                        let rev = rows[0]["revision"].as_u64().unwrap_or(0);
                        assert_eq!(args["expectedRevision"], rev);
                        rows = json!([{"key":args["key"],"revision":rev+1,"last_writer_run":"run","value":args["value"]}]);
                        rows[0].clone()
                    }
                    "now" => json!(time),
                    "agent.ask" => {
                        assert_eq!(rows[0]["value"]["phase"], "asking");
                        assert_eq!(args["questions"], false);
                        asks += 1;
                        json!("done: repaired")
                    }
                    "herder" => match args["tool"].as_str().unwrap() {
                        "session_status" => json!({"limit":crate::adapters::claude::limit_observation(&events, time as i64)}),
                        "workflow_status" => json!({"run":{"child_session_ref":"session:worker"}}),
                        "mailbox_post" => { letters.push(args["args"].clone()); json!({"seq":1}) },
                        "goal_list" | "mailbox_read" => json!({}),
                        _ => panic!("{args}"),
                    },
                    "deliver" => { assert_eq!(time,reset); sends.push(args.clone()); Value::Null },
                    _ => panic!("{call:?}"),
                };
                add(&mut journal, &call.key, value);
            }
            journal = serde_json::from_slice(&serde_json::to_vec(&journal).unwrap()).unwrap();
        }
    }
    assert_eq!((asks, sends.len(), letters.len()), (1,1,1));
    assert_eq!(sends[0]["session_ref"], channel);
    assert_eq!(sends[0]["request_key"], letters[0]["nonce"]);
    assert!(sends[0]["message"].as_str().unwrap().contains("done: repaired"));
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
#[test]
fn handover_zero_retries_only_advances_on_proven_unsent_fallback() {
    let source = "async function main() { try { return await ask('work', {onlyUnsent:true, retries:0, route:[{model:'first'},{model:'second'}]}); } catch(e) { return e.unsent === true; } }";
    for (action, unsent) in [("fallback", true), ("fallback", false), ("fail", true)] {
        let mut journal = Journal::new();
        let StepResult::Suspended(first) = run_step(source, &journal, &Value::Null) else { panic!() };
        let failure = JournalValue::Err { ok:false, rev:0, issued_rev:0,
            error:format!("workflow_ask:{}", json!({"action":action,"unsent":unsent,"error":"opaque"})) };
        journal.insert(first[0].key.clone(), failure.clone());
        if unsent && action == "fallback" {
            let StepResult::Suspended(second) = run_step(source, &journal, &Value::Null) else { panic!() };
            assert_eq!(second[0].args["model"], "second");
            journal.insert(second[0].key.clone(), failure);
        }
        assert!(matches!(run_step(source, &journal, &Value::Null), StepResult::Completed(v) if v == unsent));
    }
}
