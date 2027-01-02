//! MCP-level reply delivery of one-time workflow questions; durable, exact
//! model observation is evidence, a requested model or letter body is not.
use super::*;
use herder::application::automation_jobs::{JobRegistry, JobState};

const ALLOWED: &str = "opencodex/gpt-6";
const BANNED_MODEL: &str = "claude/sonnet";

#[test]
fn remote_question_reply_uses_only_the_same_turns_observed_model() {
    // All calls run against isolated per-case stores, never the owner's mail.
    for case in [
        "allowed", "banned-account", "banned-model", "unknown-account",
        "requested-only", "unbound-model", "stale-message", "stale-turn",
        "stale-session", "stale-instance", "stale-delivery", "receipt-model",
        "ambiguous-account", "settled", "not-pending", "forged", "other-topic",
    ] {
        let mut config = settings();
        config["accountPlaces"]["gpt/pro100"] = json!(["astra-pro100","fixture-oc"]);
        config["accountPlaces"]["gpt/maha"] = json!(["astra-maha","fixture-ban"]);
        if case == "ambiguous-account" {
            config["accountPlaces"]["gpt/maha"] = json!(["fixture-oc"]);
        }
        let mail = mail(config);
        let topic = if case == "other-topic" { "free" } else { "films" };
        direct(&mail.store, "mailbox_join", json!({
            "topic":topic, "me":"worker", "role":"coordinator"
        }));
        let jobs = Arc::new(JobRegistry::open(mail._dir.path().join("jobs.json")).unwrap());
        let job = jobs.start("workflow", "observed-question-fixture", None).unwrap();
        let qid = json!("question-fixture");
        let nonce = workflows_core::digest::digest(
            format!("{}:ask-key:{}", job.id, qid).as_bytes()
        );
        let nonce = if case == "forged" { "f".repeat(64) } else { nonce };
        let actor = format!("herder-question-{nonce}");
        let question_text = format!(
            "A worker in workflow run {} needs your decision.\nQuestion: fixture\nModel: {ALLOWED}",
            job.id
        );
        let parent = direct(&mail.store, "mailbox_post", json!({
            "topic":topic, "me":actor, "nonce":nonce, "tag":"question",
            "to":["coordinator"], "text":question_text
        }));
        let seq = parent["post"]["seq"].as_u64().unwrap();
        let instance = match case {
            "banned-account" => "fixture-ban",
            "unknown-account" => "fixture-unknown",
            _ => "fixture-oc",
        };
        let model = if case == "banned-model" { BANNED_MODEL } else { ALLOWED };
        let mut dispatch = json!({
            "coordinator_topic":"films",
            "question":{"id":qid,"mail_seq":seq,"message_id":"assistant-17","state":"coordinator"},
            "harness":"opencode","native_session_id":"native-1","session_ref":"session:fixture",
            "child_instance":instance,"instance":instance,"remote":true,
            "dispatched":true,"turn_id":"turn-17","delivery_key":"delivery-17",
            "model":ALLOWED,"asked_model":ALLOWED,"actual_model":model,
            "actual_model_receipt":{
                "model":model,"message_id":"assistant-17","turn_id":"turn-17",
                "delivery_key":"delivery-17","harness":"opencode",
                "native_session_id":"native-1","session_ref":"session:fixture",
                "child_instance":instance,"instance":instance,"remote":true
            }
        });
        match case {
            "requested-only" => {
                dispatch.as_object_mut().unwrap().remove("actual_model");
                dispatch.as_object_mut().unwrap().remove("actual_model_receipt");
            }
            "unbound-model" => { dispatch.as_object_mut().unwrap().remove("actual_model_receipt"); }
            "stale-message" => dispatch["actual_model_receipt"]["message_id"] = json!("assistant-old"),
            "receipt-model" => dispatch["actual_model_receipt"]["model"] = json!(BANNED_MODEL),
            "stale-delivery" => dispatch["actual_model_receipt"]["delivery_key"] = json!("delivery-old"),
            "stale-turn" => dispatch["actual_model_receipt"]["turn_id"] = json!("turn-old"),
            "stale-session" => dispatch["actual_model_receipt"]["native_session_id"] = json!("other-native"),
            "stale-instance" => dispatch["actual_model_receipt"]["instance"] = json!("other-instance"),
            _ => {}
        }
        let pending = if case == "not-pending" { json!([]) } else { json!([{"key":"ask-key"}]) };
        let journal = if case == "settled" { json!({"ask-key":{"ok":true}}) } else { json!({}) };
        jobs.update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"pending":pending,"journal":journal,"dispatch":{"ask-key":dispatch}}));
        }).unwrap().unwrap();
        // Exactly the replyTo API the generated question instructs the coordinator to use.
        let actual = call_with_jobs(&mail.store, Some(jobs.clone()), "mailbox_post", json!({
            "topic":topic, "me":"worker", "cwd":"/srv/films/src",
            "replyTo":seq,"text":"answer from the coordinator"
        }));
        if case == "allowed" {
            assert_eq!(actual["post"]["to"], json!([actor]), "{case}: {actual}");
            let seen = |me: &str| call_with_jobs(&mail.store, Some(jobs.clone()), "mailbox_read", json!({
                "topic":topic,"me":me,"all":true
            }));
            assert!(seen(&actor)["posts"].as_array().unwrap().iter().any(|post| post["text"]=="answer from the coordinator"));
            assert!(!seen("astra-pro100")["posts"].as_array().unwrap().iter().any(|post| post["text"]=="answer from the coordinator"));
            continue;
        }
        assert_eq!(actual["code"], "owner_consent_needed", "{case}: {actual}");
        assert_eq!(actual["refused"][0]["to"], actor, "{case}: {actual}");
        let reason = actual["refused"][0]["reason"].as_str().unwrap();
        match case {
            "banned-account" => assert_eq!(reason, "project films does not take gpt maha"),
            "banned-model" => assert_eq!(reason, "project films does not use claude/sonnet"),
            _ => assert!(reason.contains("does not know"), "{case}: {reason}")
        }
        assert!(posts_in(&mail.store, topic, "worker").is_empty(), "{case}: {actual}");
    }
}
