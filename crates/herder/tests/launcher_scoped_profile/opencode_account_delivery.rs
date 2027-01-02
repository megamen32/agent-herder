use super::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[test]
fn opencode_letter_admission_uses_the_recorded_provider_without_quota() {
    for (provider, refusal) in [
        ("minimax-coding-plan", None),
        ("minimax", Some("does not take minimax banned")),
        ("unlisted-provider", Some("account could not be determined")),
        ("", Some("account could not be determined")),
    ] {
        let f = Fixture::new();
        let folder = f.root.join("telegramauto");
        fs::create_dir(&folder).unwrap();
        let channels = f.root.join("channels");
        fs::create_dir_all(&channels).unwrap();
        fs::write(channels.join("worker-models.json"), json!({
            "projects": {"telegramauto": {
                "folder": folder, "exceptAccounts": ["minimax/banned"]
            }},
            "places": {"Flash": {
                "instance": "native-opencode", "model": "minimax-coding-plan/DeepSeek-Flash"
            }},
            "accountPlaces": {"minimax/banned": ["native-opencode/minimax"]}
        }).to_string()).unwrap();

        let prompts = Arc::new(Mutex::new(Vec::new()));
        let seen = prompts.clone();
        let mut fake = fake_opencode::session(fake_opencode::SESSION);
        fake["location"]["directory"] = json!(folder);
        fake["model"] = if provider.is_empty() {
            Value::Null
        } else {
            json!({"providerID":provider,"id":"DeepSeek-Flash"})
        };
        let port = fake_opencode::start(move |request| match (request.method.as_str(), request.target.as_str()) {
            ("GET", "/api/session/ses_Interrupted") => Some((200, json!({"data":fake}))),
            ("GET", "/api/session/ses_Interrupted/inbox") => {
                // Only an accepted prompt creates a native receipt to read back.
                let inbox: Vec<_> = seen.lock().unwrap().iter().map(|_: &Value| json!({
                    "id":"msg_Letter", "sessionID":fake_opencode::SESSION,
                    "type":"user", "delivery":"queue"
                })).collect();
                Some((200, json!({"data":inbox})))
            }
            ("POST", "/api/session/ses_Interrupted/prompt") => {
                seen.lock().unwrap().push(request.body.clone());
                Some((200, json!({"data":{"id":"msg_Letter",
                    "sessionID":fake_opencode::SESSION,"delivery":"queue"}})))
            }
            _ => None,
        });
        let (mut owner, session) = start_opencode_owner(&f, fake_opencode::SESSION, port);

        if provider.starts_with("minimax") {
            let status = call_opencode_fixture(&mut owner.0, "session_status", json!({"session_ref":session}));
            assert_eq!(status["model"], format!("{provider}/DeepSeek-Flash"), "{status}");
            assert_eq!(status["interfaceQuota"]["state"], "unknown", "{status}");
            assert_eq!(status["interfaceQuota"]["backends"][0]["error_class"], "credential_unavailable", "{status}");
        }
        let letter = "A fixture letter for the coordinator";
        let reply = call_opencode_fixture(&mut owner.0, "deliver_message", json!({
            "session_ref":session,"request_key":"fixture-letter","mode":"queue","message":letter
        }));
        stop_opencode_fixture_owner(owner);

        let prompts = prompts.lock().unwrap();
        if let Some(expected) = refusal {
            assert_eq!(reply["code"], "adapter_refused", "{reply}");
            let reason = reply["reason"].as_str().unwrap();
            assert!(reason.starts_with("account_not_allowed"), "{reply}");
            assert!(reason.contains(expected), "{reply}");
            let provider = if provider.is_empty() { "none recorded" } else { provider };
            assert!(reason.contains(&format!("OpenCode provider: {provider}")), "{reply}");
            assert!(prompts.is_empty(), "{prompts:?}");
        } else {
            assert_eq!(reply["outcome"], "confirmed", "{reply}");
            assert_eq!(reply["native_receipt_id"], "msg_Letter", "{reply}");
            assert_eq!(prompts.len(), 1, "{reply}: {prompts:?}");
            assert!(prompts[0].to_string().contains(letter), "{prompts:?}");
        }
    }
}
