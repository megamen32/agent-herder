    use super::*;
    #[test]
    fn tool_results_keep_success_and_failure_shapes() {
        for (result, expected) in [
            (Ok(json!({"value": 4})), json!({"id":"call","ok":true,"value":{"value":4}})),
            (Err("denied".to_owned()), json!({"id":"call","ok":false,"error":"denied"})),
        ] {
            assert_eq!(tool_result("call".into(), result), expected);
        }
    }
    #[test]
    fn identical_turns_do_not_hide_a_new_answer_or_reconsume_the_old_one() {
        let results = r#"{"type":"tool_results","results":[]}"#;
        let first_prompt = turn_prompt(results, 2);
        let second_prompt = turn_prompt(results, 3);
        assert_ne!(first_prompt, second_prompt);
        let before = json!({"page":{"messages":[{"role":"user","text":first_prompt},{"role":"assistant","id":"assistant-4","text":"same answer"}]}});
        let old = deepseek_remote_answer(&before, None).unwrap().unwrap();
        assert!(
            deepseek_remote_answer(&before, Some(&old.message_id))
                .unwrap()
                .is_none()
        );
        let after = json!({"page":{"messages":[{"role":"user","text":second_prompt},{"role":"assistant","id":"assistant-4","text":"same answer"}]}});
        let new = deepseek_remote_answer(&after, Some(&old.message_id))
            .unwrap()
            .unwrap();
        assert!(
            deepseek_remote_answer(&after, Some(&new.message_id))
                .unwrap()
                .is_none()
        );
        assert!(serde_json::from_str::<Value>(&second_prompt).is_ok());
    }
    #[test]
    fn later_deepseek_answer_survives_reused_dom_position() {
        let before = json!({"page":{"messages":[{"role":"user","text":"read"},{"role":"assistant","id":"assistant-4","text":"first answer"}]}});
        let after = json!({"page":{"messages":[{"role":"user","text":"tool results"},{"role":"assistant","id":"assistant-4","text":"later answer"}]}});
        let first = deepseek_remote_answer(&before, None).unwrap().unwrap();
        assert!(
            deepseek_remote_answer(&before, Some(&first.message_id))
                .unwrap()
                .is_none()
        );
        let awaiting = json!({"page":{"messages":[{"role":"user","text":"read"},{"role":"assistant","id":"assistant-4","text":"first answer"},{"role":"user","text":"tool results"}]}});
        assert!(
            deepseek_remote_answer(&awaiting, Some(&first.message_id))
                .unwrap()
                .is_none()
        );
        let later = deepseek_remote_answer(&after, Some(&first.message_id))
            .unwrap()
            .unwrap();
        assert_eq!(later.text, "later answer");
        assert!(
            deepseek_remote_answer(&after, Some(&later.message_id))
                .unwrap()
                .is_none()
        );
    }
    use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
    use crate::mcp::catalog::Request;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeBrowser {
        sends: Arc<AtomicUsize>,
        sessions: Arc<Mutex<Vec<String>>>,
        prompts: Arc<Mutex<Vec<String>>>,
    }

    impl ApplicationPort for FakeBrowser {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    Request::Create(_) => Some(CallToolResult::structured(
                        json!({"session_ref":"deepseek:test","address":{"native_session_id":"deepseek-native"}}),
                    )),
                    Request::Deliver(catalog::Deliver::Session {
                        session_ref,
                        message,
                        ..
                    }) => {
                        self.sessions.lock().unwrap().push(session_ref);
                        self.prompts.lock().unwrap().push(message);
                        self.sends.fetch_add(1, Ordering::SeqCst);
                        Some(CallToolResult::structured(json!({"outcome":"confirmed"})))
                    }
                    _ => None,
                }
            })
        }
    }

    struct FakeAnswers {
        sends: Arc<AtomicUsize>,
        path: String,
    }
    impl WorkflowCompletionReader for FakeAnswers {
        fn completion(
            &self,
            _: &str,
            last_message_id: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            let (message_id, text) = match self.sends.load(Ordering::SeqCst) {
                1 => ("one", json!({"type":"tool_calls","calls":[
                    {"id":"a","tool":"git","arguments":{"op":"branches","path":self.path}},
                    {"id":"b","tool":"git","arguments":{"op":"branches","path":self.path}},
                    {"id":"c","tool":"callback","arguments":{"sessionId":"safe","text":"one effect"}}
                ]}).to_string()),
                n if n >= 2 => ("two", r#"{"type":"final","output":{"done":true}}"#.into()),
                _ => return Ok(None),
            };
            Ok(
                (last_message_id != Some(message_id)).then(|| WorkflowCompletion {
                    message_id: message_id.into(),
                    text,
                }),
            )
        }
    }

    struct FakeCallback(Arc<AtomicUsize>);
    impl WorkflowCallback for FakeCallback {
        fn send(&self, _: &str, _: &str, _: &str) -> Result<Value, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"delivered":true}))
        }
    }

    fn identity() -> ConnectionIdentity {
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("owner".into()),
            }),
            None,
        )
    }

    #[tokio::test]
    async fn fake_browser_resumes_one_chat_batches_reads_and_runs_one_mutation() {
        let directory = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(directory.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::write(directory.path().join("README"), "test").unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["add", "."])
                .current_dir(directory.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "-m",
                    "test",
                ])
                .current_dir(directory.path())
                .output()
                .unwrap()
                .status
                .success()
        );
        let sends = Arc::new(AtomicUsize::new(0));
        let callbacks = Arc::new(AtomicUsize::new(0));
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let browser: Arc<dyn ApplicationPort> = Arc::new(FakeBrowser {
            sends: Arc::clone(&sends),
            sessions: Arc::clone(&sessions),
            prompts: Arc::clone(&prompts),
        });
        let database = directory.path().join("owner.db");
        let make = || {
            Arc::new(
                WorkflowApplication::open(&database)
                    .unwrap()
                    .with_host(WorkflowHost {
                        identity: identity(),
                        create: Arc::clone(&browser),
                        create_resolver: None,
                        deliver: Arc::clone(&browser),
                        mcp: RelayLink::off(RelayOffReason::NoPin),
                        callback: Some(Arc::new(FakeCallback(Arc::clone(&callbacks)))),
                        reader: Arc::new(FakeAnswers {
                            sends: Arc::clone(&sends),
                            path: directory.path().to_string_lossy().into_owned(),
                        }),
                        instance_ref: "deepseek-test".into(),
                        cwd: directory.path().to_string_lossy().into_owned(),
                        reads: OnceLock::new(),
                    }),
            )
        };
        let options = json!({
            "tools": [
                {"name":"git","effect":"read","inputSchema":{"type":"object","required":["op","path"],"properties":{"op":{"const":"branches"},"path":{"const":directory.path().to_string_lossy()}},"additionalProperties":false}},
                {"name":"callback","effect":"write","inputSchema":{"type":"object","required":["sessionId","text"],"properties":{"sessionId":{"type":"string"},"text":{"type":"string"}},"additionalProperties":false}}
            ],
            "finalSchema":{"type":"object","required":["done"],"properties":{"done":{"const":true}},"additionalProperties":false}
        });
        let source = format!(
            "export default async function main() {{ return await agent(\"deepseek\").ask(\"prove tools\", JSON.parse({:?})); }}",
            options.to_string()
        );
        let first = make();
        let job = first
            .start_run("deepseek-ci".into(), source, Value::Null)
            .unwrap();
        for _ in 0..400 {
            first.tick();
            if callbacks.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert_eq!(callbacks.load(Ordering::SeqCst), 1);
        for _ in 0..200 {
            if first.inflight.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(first.inflight.lock().unwrap().is_empty());
        drop(first); // restart after the accepted mutation, before tool results are delivered
        let resumed = make();
        for _ in 0..400 {
            resumed.tick();
            if resumed
                .jobs
                .get(&job.id)
                .unwrap()
                .is_some_and(|job| job.state.terminal())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let done = resumed.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(done.state, JobState::Completed, "{done:?}");
        assert_eq!(done.result, Some(json!({"done":true})));
        assert_eq!(callbacks.load(Ordering::SeqCst), 1);
        assert_eq!(sends.load(Ordering::SeqCst), 2);
        let tool_results: Value = serde_json::from_str(&prompts.lock().unwrap()[1]).unwrap();
        for id in ["a", "b"] {
            assert!(
                tool_results["results"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|result| { result["id"] == id && result["ok"] == true })
            );
        }
        assert_eq!(
            sessions.lock().unwrap().as_slice(),
            ["deepseek:test", "deepseek:test"]
        );
    }

    #[test]
    fn oversized_tool_results_are_explicitly_compacted_below_browser_limit() {
        let prompt = tool_results_prompt(&[
            json!({"id":"small","ok":false,"error":"keep this error"}),
            json!({"id":"large","ok":true,"value":format!("prefix:{}", "x".repeat(20_000))}),
        ])
        .unwrap();
        assert!(prompt.len() < 16_000);
        assert!(prompt.contains("\"truncated\":true"));
        assert!(prompt.contains("keep this error"));
        assert!(prompt.contains("prefix:"));

        let two_large = tool_results_prompt(&[
            json!({"id":"first","ok":true,"value":"a".repeat(15_700)}),
            json!({"id":"second","ok":true,"value":"b".repeat(20_000)}),
        ])
        .unwrap();
        assert!(two_large.len() < 16_000);
        assert_eq!(two_large.matches("\"truncated\":true").count(), 2);

        let mut mixed: Vec<_> = (0..24)
            .map(|index| json!({"id":format!("e{index}"),"ok":false,"error":format!("short-{index}-{}", "p".repeat(300))}))
            .collect();
        mixed.push(json!({"id":"huge","ok":true,"value":"z".repeat(20_000)}));
        let mixed = tool_results_prompt(&mixed).unwrap();
        assert!(mixed.len() < 16_000);
        assert!(mixed.contains("short-0-"));
        assert!(mixed.contains("\"truncated\":true"));
    }
