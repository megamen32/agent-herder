use super::*;

const FOLDER: &str = "/home/roomhacker/ServersAdministartion";
const CHILD: &str = "session:repair-worker";
const REPLY: &str = "На сервере уже есть резервная копия.";
const DONE: &str = r#"{"outcome":"done","summary":"Проверка источника проходит.","options":[]}"#;

struct NoticePlace {
    clock: u64,
    row: Option<Value>,
    item: Option<Value>,
    severity: &'static str,
    enabled: bool,
    take_at_cancel: bool,
    filing_failures: usize,
    filed: usize,
    claims: usize,
    heartbeats: usize,
    relayed: usize,
    direct: usize,
    report: Option<Value>,
}

impl NoticePlace {
    fn new(severity: &'static str) -> Self {
        Self {
            clock: 1_800_000_000_000, row: None, item: None, severity, enabled: true,
            take_at_cancel: false, filing_failures: 0, filed: 0, claims: 0, heartbeats: 0, relayed: 0,
            direct: 0, report: None,
        }
    }

    fn run(&mut self, source: &str) -> Value {
        let config = json!({"enabled":true, "npUrl":"https://np.example", "tokenFile":"/mock/token",
            "herderUrl":"https://herder.example", "projects":{"fleet-health": FOLDER},
            "route":[{"instance":"banned","model":"banned"}]});
        let mut journal = Journal::new();
        for _ in 0..100 {
            let calls = match run_step(source, &journal, &Value::Null) {
                StepResult::Completed(value) => return value,
                StepResult::Suspended(calls) => calls,
                other => panic!("np-repair: {other:?}"),
            };
            for call in calls {
                let args = &call.args["args"];
                let value = match (call.kind.as_str(), call.args["tool"].as_str()) {
                    ("state.get", _) => Ok(config.clone()),
                    ("state.list", _) => Ok(json!(self.row.iter().map(|row|
                        json!({"key":"job:fleet-health", "value":row,"revision":1,"last_writer_run":"last-np"}))
                        .collect::<Vec<_>>())),
                    ("state.set", _) => {
                        self.row = Some(call.args["value"].clone());
                        Ok(json!({"revision":1}))
                    }
                    ("now", _) => Ok(json!(self.clock)),
                    ("sleep", _) | ("log", _) => Ok(Value::Null),
                    ("exec", _) => {
                        let url = call.args["argv"][5].as_str().unwrap();
                        let body: Value = serde_json::from_str(call.args["stdin"].as_str().unwrap()).unwrap();
                        let response = if url.ends_with("/claim") {
                            self.claims += 1;
                            json!({"job":{"job_id":"dlv_one","kind":"repair","project":"fleet-health",
                                "incident":{"id":"inc-many","severity":self.severity,"title":"Сбой группы","body":"hosts one and two"}}})
                        } else if url.ends_with("/heartbeat") {
                            self.heartbeats += 1;
                            json!({"operator_replies":[{"id":"reply-one","text": REPLY}]})
                        } else {
                            assert!(url.ends_with("/report"), "{url}");
                            self.report = Some(body);
                            json!({"recorded":true})
                        };
                        Ok(json!({"stdout":format!("{response}\n200"),"exitCode":0}))
                    }
                    (_, Some("workflow_status")) if args["run_id"] == "last-np" =>
                        Ok(json!({"run":{"state":"completed"}})),
                    (_, Some("workflow_status")) => {
                        assert_eq!(args["run_id"], "hand-run");
                        Ok(json!({"run":{"state":"waiting","named_ask_sessions":{"native-np-repair-dlv_one":CHILD}}}))
                    }
                    (_, Some("workflow_get")) => Ok(json!({"automations":[{"enabled": self.enabled,"trigger":{"cron":"* * * * *"}}]})),
                    (_, Some("goal_set")) if args["guard"] == "file_once" && self.filing_failures > 0 => {
                        self.filing_failures -= 1;
                        Err("fixture filing refused before admission".into())
                    }
                    (_, Some("goal_set")) if args["guard"] == "file_once" => {
                        if self.item.is_none() {
                            self.filed += 1;
                            assert_eq!(args["cwd"], FOLDER);
                            assert_eq!(args["id"], "np-repair-dlv_one");
                            assert_eq!(args["size"], "M");
                            assert_eq!(args["nativeOnly"], true);
                            assert!(args.get("urgent").is_none());
                            let text = args["text"].as_str().unwrap();
                            assert!(text.contains("hosts one and two") && text.contains("https://np.example/admin/?history=inc-many"));
                            assert!(text.contains("Never delete data") && text.contains("result"));
                            assert!(args["check"].as_str().unwrap().contains("source"));
                            self.item = Some(json!({"id":args["id"],"state":args["state"],"note":args["note"],"route":[{"instance":"allowed","model":"allowed"}]}));
                        }
                        Ok(json!({"task":self.item}))
                    }
                    (_, Some("goal_set")) if args["guard"] == "cancel_unheld" => {
                        let item = self.item.as_mut().unwrap();
                        if self.take_at_cancel {
                            item["assignee"] = json!("herder-hands-hand-run");
                            item["state"] = json!("active");
                            Ok(json!({"task":item,"guardedOut":true}))
                        } else {
                            assert_eq!(item["state"], "open");
                            item["state"] = json!("cancelled");
                            item["note"] = args["note"].clone();
                            Ok(json!({"task":item}))
                        }
                    }
                    (_, Some("goal_list")) => self.item.as_ref().map(|item| json!({"item":item}))
                        .ok_or_else(|| "herder goal_list was refused: task_not_found".into()),
                    ("deliver", _) => {
                        assert!(call.args.to_string().contains(REPLY));
                        assert!(call.args.to_string().contains(CHILD));
                        self.relayed += 1;
                        Ok(Value::Null)
                    }
                    ("agent.ask", _) => {
                        assert_eq!(self.item.as_ref().unwrap()["state"], "cancelled");
                        assert_eq!(call.args["model"], "allowed");
                        self.direct += 1;
                        Ok(serde_json::from_str(DONE).unwrap())
                    }
                    other => panic!("unexpected {other:?}: {}", call.args),
                };
                journal.insert(call.key, match value {
                    Ok(value) => JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 },
                    Err(error) => JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 },
                });
            }
        }
        panic!("np-repair did not settle")
    }
}

fn source() -> String {
    compile_workflow(include_str!("../../../workflows/np-repair.ts")).unwrap()
}

#[test]
fn claimed_job_is_one_item_across_runs_and_returns_the_closed_result() {
    let source = source();
    let mut np = NoticePlace::new("warning");
    np.run(&source);
    np.clock += 900_000;
    np.run(&source);
    assert_eq!((np.claims, np.filed, np.direct), (1, 1, 0));
    assert!(np.heartbeats >= 2);
    np.item.as_mut().unwrap()["assignee"] = json!("herder-hands-hand-run");
    np.item.as_mut().unwrap()["state"] = json!("active");
    np.run(&source);
    assert_eq!(np.relayed, 1);
    np.item.as_mut().unwrap()["state"] = json!("done");
    np.item.as_mut().unwrap()["session"] = json!(CHILD);
    np.item.as_mut().unwrap()["note"] = json!(DONE);
    np.run(&source);
    let report = np.report.as_ref().unwrap();
    assert_eq!(report["outcome"], "done");
    assert_eq!(report["session"]["id"], CHILD);
    // Notice Place repeats the same job after a completed run.
    np.run(&source);
    assert_eq!((np.claims, np.filed, np.direct), (2, 1, 0));
}

#[test]
fn critical_timeout_or_disabled_handout_reserves_only_an_unheld_item() {
    let source = source();
    for (severity, enabled, take_at_cancel, direct) in [
        ("critical", true, false, 1), ("critical", false, false, 1),
        ("emergency", true, true, 0), ("warning", false, false, 0), ("unknown", false, false, 0),
    ] {
        let mut np = NoticePlace::new(severity);
        np.enabled = enabled;
        np.take_at_cancel = take_at_cancel;
        np.run(&source);
        if enabled {
            assert_eq!(np.direct, 0);
            np.clock += 180_000;
            np.run(&source);
        }
        assert_eq!((np.filed, np.direct), (1, direct), "{severity}");
        if severity == "warning" || severity == "unknown" {
            np.clock += 900_000;
            np.run(&source);
            assert_eq!((np.claims, np.filed, np.direct), (1, 1, 0), "{severity}");
            assert_eq!(np.item.as_ref().unwrap()["state"], "open");
            assert!(np.heartbeats >= 2);
        }
    }
}

#[test]
fn ordinary_filing_failure_retries_the_same_item_without_tombstone_or_direct_start() {
    let source = source();
    let mut np = NoticePlace::new("warning");
    np.filing_failures = 1;
    np.run(&source);
    assert_eq!((np.claims, np.filed, np.direct), (1, 0, 0));
    assert!(np.item.is_none(), "ordinary failure must not file a reserve tombstone");
    np.clock += 900_000;
    np.run(&source);
    assert_eq!((np.claims, np.filed, np.direct), (1, 1, 0));
    assert_eq!(np.item.as_ref().unwrap()["state"], "open");
    assert!(np.heartbeats >= 2);
}

#[test]
fn the_queue_policy_and_report_protocol_are_pure() {
    let source = include_str!("../../../workflows/np-repair.ts")
        .replace("export default async function main(", "async function workflow(") + r#"
export default function main() {
  const job = { job_id: "dlv_one", project: "fleet-health", incident: { severity: "critical" } };
  const open = { id: "np-repair-dlv_one", state: "open" };
  const kinds = (["diagnosis", "repair", "continuation"] as const)
    .map(kind => itemBrief({npUrl: "https://np.example"} as Config, {...job, kind}).size);
  const known = {...job, kind: "repair" as const};
  const move = (item: Item, ms: number) => queueMove(item, "k", known, 0, ms, true);
  const answer = answerFromText('{"outcome":"needs_owner","summary":"Что выбрать?","options":[' +
    Array.from({length: 5}, (_, i) => JSON.stringify({id: String(i), title: "Вариант"})).join(",") + ']}');
  const route = reserveRoute({...open, availableRoute: [], route: [{instance: "oc", model: "allowed"}]}, "/repo");
  return { kinds, moves: [
    move(open, 179999), move(open, 180000),
    move({...open, state: "active", assignee: "worker"}, 180000),
    move({...open, state: "cancelled", note: "np-repair: direct reserve (another key)"}, 180000),
    move({...open, state: "cancelled", note: "np-repair: direct reserve (k)"}, 180000),
    queueMove(open, "k", {...known, incident: {severity: "warning"}}, 0, 900000, false),
    queueMove({...open, state: "cancelled", note: "np-repair: direct reserve (k)"}, "k", {...known, incident: {severity: "warning"}}, 0, 900000, false),
  ], report: reportBody("k", answer, known), route };
}
"#;
    let source = compile_workflow(&source).unwrap();
    let StepResult::Completed(value) = run_step(&source, &Journal::new(), &Value::Null) else {
        panic!("pure np-repair policy did not complete");
    };
    assert_eq!(value["kinds"], json!(["S", "M", "L"]));
    assert_eq!(value["moves"], json!(["wait", "cancel", "wait", "report", "direct", "wait", "report"]));
    assert_eq!(value["report"]["outcome"], "needs_owner");
    assert_eq!(value["report"]["options"].as_array().unwrap().len(), 4);
    assert_eq!(value["route"], json!([]));
}
