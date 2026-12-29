use super::*;
use crate::mcp::catalog::{ADVERTISED, FLAT_ROWS_INTERNAL, discovery, dispatch, legacy_deprecation, retired};
use serde_json::json;

/// (call through the neighbour, the same call by the old name).
fn pairs() -> Vec<(&'static str, Value, &'static str, Value)> {
    vec![
        ("discover_instances", json!({"kind":"nodes"}), "discover_nodes", json!({})),
        ("discover_instances", json!({"kind":"projects","instance_ref":"i"}), "discover_projects", json!({"instance_ref":"i"})),
        ("discover_instances", json!({"kind":"projects","node_ref":null}), "discover_projects", json!({})),
        ("session_archive", json!({"session_ref":"s","request_key":"k","archived":false}), "session_unarchive", json!({"session_ref":"s","request_key":"k"})),
        ("session_messages", json!({"session_ref":"s","last_assistant":true,"cursor":null}), "session_last_assistant", json!({"session_ref":"s"})),
        ("workflow_list", json!({"kind":"block","instance_ref":"i"}), "workflow_block_list", json!({"instance_ref":"i"})),
        ("workflow_get", json!({"kind":"block","name":"b"}), "workflow_block_get", json!({"name":"b"})),
        ("workflow_get", json!({"show":"revisions","name":"w"}), "workflow_revisions", json!({"name":"w"})),
        ("workflow_get", json!({"show":"automations"}), "workflow_automations", json!({})),
        ("workflow_save", json!({"kind":"block","name":"b","source":"x","signature":"sig"}), "workflow_block_save", json!({"name":"b","source":"x","signature":"sig"})),
        ("workflow_state_set", json!({"delete":true,"name":"w","key":"k","revision":3,"value":null}), "workflow_state_delete", json!({"name":"w","key":"k","revision":3})),
        ("workflow_resume", json!({"run_id":"r","question_id":"q","answer":"yes"}), "workflow_answer", json!({"run_id":"r","question_id":"q","text":"yes"})),
        ("mailbox_share", json!({}), "mailbox_invite", json!({})),
        ("workflow_runs", json!({"jobs":true,"limit":5}), "job_list", json!({"limit":5})),
        ("workflow_status", json!({"job_id":"j"}), "job_get", json!({"jobId":"j"})),
        ("workflow_cancel", json!({"job_id":"j"}), "job_cancel", json!({"jobId":"j"})),
    ]
}

#[test]
fn a_switch_on_the_neighbour_is_the_old_call() {
    for (target, args, old, old_args) in pairs() {
        assert_eq!(joined(target, &args), Some((old, old_args.clone())), "{target} {args}");
        assert_eq!(
            dispatch(target, args.clone()).unwrap(),
            dispatch(old, old_args).unwrap(),
            "{target} {args}"
        );
    }
}

#[test]
fn every_joined_name_is_a_join_and_every_join_is_tested() {
    let tested: Vec<&str> = pairs().iter().map(|pair| pair.2).collect();
    for join in JOINS {
        assert!(tested.contains(&join.old), "{} has no test", join.old);
        assert!(ADVERTISED.iter().any(|row| row.name == join.target), "{} is not advertised", join.target);
        assert!(!ADVERTISED.iter().any(|row| row.name == join.old), "{} is still advertised", join.old);
    }
}

#[test]
fn a_switch_at_its_default_leaves_the_neighbour_alone() {
    for (name, with, without) in [
        ("session_archive", json!({"session_ref":"s","request_key":"k","archived":true}), json!({"session_ref":"s","request_key":"k"})),
        ("session_messages", json!({"session_ref":"s","last_assistant":false}), json!({"session_ref":"s"})),
        ("discover_instances", json!({"kind":"instances","instance_ref":null}), json!({})),
        ("workflow_get", json!({"name":"w","kind":"workflow","show":null}), json!({"name":"w"})),
        ("workflow_runs", json!({"jobs":false,"full":null}), json!({})),
        ("workflow_status", json!({"run_id":"r","job_id":null}), json!({"run_id":"r"})),
        ("workflow_resume", json!({"run_id":"r","answer":null,"question_id":null}), json!({"run_id":"r"})),
    ] {
        assert_eq!(dispatch(name, with.clone()).unwrap(), dispatch(name, without).unwrap(), "{name} {with}");
    }
    assert_eq!(joined("session_messages", &json!({"session_ref":"s"})), None);
    assert_eq!(joined("session_list", &json!({"kind":"nodes"})), None);
}

#[test]
fn the_advertised_neighbour_accepts_the_switch() {
    let tools = discovery();
    for (target, args, _, _) in pairs() {
        let schema = &tools.iter().find(|tool| tool.name == target).unwrap().input_schema;
        let validator = jsonschema::validator_for(schema).unwrap();
        assert!(validator.is_valid(&args), "{target} rejects {args}: {schema}");
    }
}

#[test]
fn every_old_name_answers_and_names_its_replacement() {
    for (_, _, old, args) in pairs() {
        assert!(dispatch(old, args).is_ok(), "{old}");
        let deprecated = legacy_deprecation(old, &json!({})).unwrap_or_else(|| panic!("{old} is not retired"));
        let target = JOINS.iter().find(|join| join.old == old).unwrap().target;
        assert!(deprecated["use"].as_str().unwrap().starts_with(target), "{old}: {deprecated}");
        assert_eq!(deprecated["removed_after"], "2027-04-05", "{old}");
    }
    for (old, args, use_) in [
        ("watch_list", json!({}), "watch_status"),
        ("watch_pin", json!({"target":"t","goal":"g"}), "watch_status"),
        ("watch_unpin", json!({"target":"t"}), "watch_status"),
        ("watch_mark_reported", json!({}), "watch_status"),
        ("automation_create", json!({}), "wait_register"),
        ("automation_update", json!({}), "workflow_automation_update"),
        ("automation_pause", json!({"rule_ref":"r","revision":1}), "workflow_automation_update"),
        ("automation_cancel_execution", json!({}), "workflow_cancel"),
    ] {
        let deprecated = legacy_deprecation(old, &args).unwrap_or_else(|| panic!("{old} is not retired"));
        assert!(deprecated["use"].as_str().unwrap().starts_with(use_), "{old}: {deprecated}");
        assert!(crate::mcp::catalog::FLAT.iter().any(|row| row.name == old), "{old} no longer answers");
    }
    for hidden in ["automation_get", "automation_list", "automation_delete"] {
        assert!(FLAT_ROWS_INTERNAL.iter().any(|row| row.name == hidden), "{hidden}");
        assert!(retired(hidden).is_none(), "{hidden}: herder's own code calls it");
    }
}

#[test]
fn the_old_coordination_names_also_name_their_replacement() {
    for old in ["coordination_note_list", "worker_list", "project_integration_status", "human_messages"] {
        assert!(legacy_deprecation(old, &json!({})).unwrap()["use"].is_string(), "{old}");
    }
}
