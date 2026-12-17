use super::*;

#[test]
fn legacy_finalization_requires_journal_evidence() {
    for (has_marker, expected) in [(true, true), (false, false)] {
        let journal = if has_marker { json!({"key":{"ok":false,"error":UNCONFIRMED_EXTERNAL_EFFECT}}) } else { json!({}) };
        let job = JobRecord { id:"run".into(), kind:"workflow".into(), request_key:"key".into(), state:JobState::Cancelling, created_at_ms:1, updated_at_ms:2, owner_session_id:None, progress:0, status_message:None, metadata:Some(json!({"native_finalization":{"state":"failed","error":UNCONFIRMED_EXTERNAL_EFFECT},"journal":journal})), error:None, result:None };
        assert_eq!(finalization_drains_ai(&job), expected);
    }
}
