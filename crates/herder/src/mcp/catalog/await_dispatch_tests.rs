use super::*;

    use super::*;
    use serde_json::json;

    #[test]
    fn await_is_a_read_with_session_and_workflow_targets() {
        let session = dispatch("wait", json!({"action":"await","target":{"kind":"session","session_ref":"session:a"},"timeout_ms":1000})).unwrap();
        assert_eq!(session.access, Access::Read);
        assert!(matches!(
            session.request,
            Request::Wait(Wait::Await {
                target: AwaitKind::Session { .. },
                timeout_ms: Some(1000)
            })
        ));
        let run = dispatch(
            "wait",
            json!({"action":"await","target":{"kind":"workflow_run","run_id":"r"}}),
        )
        .unwrap();
        assert!(matches!(
            run.request,
            Request::Wait(Wait::Await {
                target: AwaitKind::WorkflowRun { .. },
                timeout_ms: None
            })
        ));
    }
