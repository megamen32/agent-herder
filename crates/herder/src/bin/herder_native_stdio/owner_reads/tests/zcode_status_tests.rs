use super::*;

    #[tokio::test]
    async fn zcode_status_shows_the_callbacks_of_the_child() {
        let mut f = Fixture::new();
        f.policy.harness = "zcode".into();
        f.own();
        let key = herder::application::completion::outbox_key("owned", "turn-1");
        let record = json!({"item":{"child":"owned","parent":"callback-parent:opencode:node:ses_parent","event_id":"turn-1",
            "request_key":key,"payload":{"message":"[Herder] Child owned finished this turn: completed"}},
            "created_at":1,"attempts":1,"ready_at":1,"finished":true,"receipt":{"outcome":"confirmed","native_receipt_id":"msg_1"}});
        Writer::open_file(&f.policy.db).unwrap().connection().execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES ('completion-outbox-v1',?1,?2,1,'now')",
            rusqlite::params![key, record.to_string()],
        ).unwrap();
        let result = super::super::super::owner_zcode::status(&identity("alice"), &f.policy, None, None, "owned").await;
        let status = payload(result);
        assert_eq!(status["callbacks"].as_array().map(Vec::len), Some(1), "{status}");
        assert_eq!(status["callbacks"][0]["delivery_outcome"], "delivered");
        assert_eq!(status["session_ref"], "owned");
    }
