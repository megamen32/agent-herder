use super::*;

#[tokio::test]
async fn uncertain_or_read_only_observed_ask_never_sends_or_stops_again() {
    for case in [EvidenceCase::Duplicate, EvidenceCase::MissingAnchor, EvidenceCase::ReadError,
        EvidenceCase::WrongSchema, EvidenceCase::PendingAnswer] {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(MissingReceiptChat {
            case,
            state: Mutex::new(TranscriptState {
                rows: vec![
                    json!({"role":"user","id":"old-prompt","text":wire_prompt(),"timestamp":"2020-01-01T00:00:00Z"}),
                    json!({"role":"assistant","id":"old-answer","text":"{\"ok\":false}","timestamp":"2020-01-01T00:00:01Z",
                        "endTurn":true,"completionStatus":"finished_successfully"}),
                ],
                ..Default::default()
            }),
        });
        let mut application = hosted(directory.path(), child.clone());
        Arc::get_mut(Arc::get_mut(&mut application).unwrap().host.as_mut().unwrap())
            .unwrap().reader = child.clone();
        application.attach_reads(child.clone());
        let run = application.start_run(
            "ask-uncertain-negative".into(),
            format!("export default async function main() {{ return await ask('continue', {{session:'{SESSION}', route:[{{harness:'chatgpt'}}], schema:{}, maxMs:1500, retries:2}}); }}", schema()),
            Value::Null,
        ).unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, JobState::Failed, "{case:?}: {done:?}");
        let state = child.state.lock().unwrap();
        assert_eq!(state.sent.len(), 1, "{case:?}: no retries/schema corrections");
        assert_eq!(state.stops, 0, "{case:?}: no unauthorized interruption");
        assert_eq!(state.sent[0].1, wire_prompt());
        assert_eq!(state.baseline_reads, 1);
        assert!(state.later_reads > 0);
        let dispatch = &done.metadata.as_ref().unwrap()["dispatch"]["0:agent.ask"];
        assert!(dispatch["turn_id"].is_null(), "{case:?}: never a fabricated native receipt");
        if matches!(case, EvidenceCase::WrongSchema | EvidenceCase::PendingAnswer) {
            assert_eq!(dispatch["observed_delivery"]["prompt_id"], "new-prompt", "{case:?}");
        } else {
            assert!(dispatch["observed_delivery"].is_null(), "{case:?}: evidence remains unknown");
        }
    }
}
