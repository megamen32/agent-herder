use super::*;
use crate::application::coordination::{
    channel::{GoalState, Task},
    hand_out::{self, Answer},
};

struct LateWorker {
    chat: Arc<MissingReceiptChat>,
    lookups: AtomicUsize,
}

impl ApplicationPort for LateWorker {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if matches!(&request, catalog::Request::Deliver(catalog::Deliver::Receipt { .. })) {
                self.lookups.fetch_add(1, Ordering::SeqCst);
            }
            if matches!(&request, catalog::Request::Session(catalog::Session::Messages { .. }))
                && self.lookups.load(Ordering::SeqCst) == 1
            {
                return Some(CallToolResult::structured_error(
                    json!({"code":"temporarily_unreadable"}),
                ));
            }
            let mut result = self.chat.call(identity, request).await;
            if let Some(page) = result.as_mut().and_then(|r| r.structured_content.as_mut())
                .and_then(|content| content.get_mut("page"))
                && let Some(reply) = page["messages"].as_array_mut()
                    .and_then(|rows| rows.iter_mut().find(|row| row["id"] == "new-answer"))
            {
                reply["text"] = json!(r#"{"outcome":"done","result":"original worker result"}"#);
            }
            result
        })
    }
}

#[tokio::test]
async fn late_worker_receipt_keeps_original_result_without_handback() {
    let directory = tempfile::tempdir().unwrap();
    let chat = Arc::new(MissingReceiptChat {
        case: EvidenceCase::Unique,
        state: Mutex::new(TranscriptState::default()),
    });
    let worker = Arc::new(LateWorker { chat: chat.clone(), lookups: AtomicUsize::new(0) });
    let app = reopen_ask_host(directory.path(), worker.clone(), chat.clone());
    let source = format!(r#"
        async function main() {{
            try {{
                return await ask("work", {{session:"{SESSION}", route:[{{harness:"opencode"}}],
                    schema:{{type:"object",properties:{{outcome:{{type:"string"}},
                        result:{{type:"string"}}}},required:["outcome","result"]}}, maxMs:60000}});
            }} catch (error) {{
                return {{outcome:"lost",result:String(error)}};
            }}
        }}
    "#);
    let run = app.start_run("late-worker".into(), source, Value::Null).unwrap();
    wait_for_dispatch(&app, &run.id, "awaiting_receipt").await;
    app.jobs.update(&run.id, |job| {
        let dispatch = &mut job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"];
        dispatch["dispatched_at"] = json!(1);
    }).unwrap();

    let done = terminal_with_ticks(&app, &run.id).await;
    let answer: Answer = serde_json::from_value(done.result.unwrap()).unwrap();
    // At the last try the Lost path would block the item and return it to its filer.
    let change = hand_out::change(&Task { tries: 2, ..Task::default() }, &answer, 0);
    assert_eq!(change.state, GoalState::Done);
    assert_eq!(change.note, "original worker result");
    assert_eq!(change.assignee, None, "no handback to notify the filer");
    assert_eq!(chat.state.lock().unwrap().sent.len(), 1);
    assert_eq!(worker.lookups.load(Ordering::SeqCst), 2);
}
