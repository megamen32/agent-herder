use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_turn_observations_use_native_creation_order_only_when_proven() {
        let rows = [
            json!({"id":"a2","role":"assistant","text":"latest","created":4000}),
            json!({"id":"u2","role":"user","text":"second","created":3000}),
            json!({"id":"a1","role":"assistant","text":"first answer","created":2000}),
            json!({"id":"u1","role":"user","text":"first","created":1000}),
        ];
        let mut observed = message_observations(&rows);
        chronological_observations(&mut observed);
        assert_eq!(
            observed
                .iter()
                .map(|row| row.message.message_id.as_str())
                .collect::<Vec<_>>(),
            ["u1", "a1", "u2", "a2"]
        );
        let mut unknown = message_observations(&[
            rows[0].clone(),
            json!({"id":"unknown","role":"user","text":"unknown"}),
        ]);
        chronological_observations(&mut unknown);
        assert_eq!(
            unknown
                .iter()
                .map(|row| row.message.message_id.as_str())
                .collect::<Vec<_>>(),
            ["a2", "unknown"]
        );
    }

    #[test]
    fn known_truncated_jsonl_retains_only_the_valid_prefix() {
        let source = b"{\"id\":\"a\",\"role\":\"user\",\"text\":\"prefix needle\"}\n{\"id\":\"b\",\"role\":\"assistant\",\"text\":\"unfinished";
        let partial = transcript_observation_with_truncation(source, true);
        assert!(partial.recognized);
        assert_eq!(partial.messages.len(), 1);
        assert_eq!(partial.messages[0].message.message_id, "a");
        assert_eq!(partial.messages[0].message.text, "prefix needle");
        let full = transcript_observation_with_truncation(source, false);
        assert!(!full.recognized);
        assert!(full.messages.is_empty());
        let corrupted = b"{\"id\":\"a\",\"role\":\"user\",\"text\":\"prefix\"}\nnot-json\n";
        assert!(!transcript_observation_with_truncation(corrupted, true).recognized);
        assert!(!transcript_observation_with_truncation(b"{\"id\":", true).recognized);
    }

    #[test]
    fn completed_chatgpt_without_channel_is_final_but_explicit_intermediate_is_not() {
        for (phase, expected) in [
            (None, true),
            (Some("final"), true),
            (Some("analysis"), false),
            (Some("commentary"), false),
        ] {
            for camel_case in [false, true] {
                let mut value = json!({"id":"answer","role":"assistant","text":"finished fixture"});
                if let Some(phase) = phase {
                    value["channel"] = json!(phase);
                }
                if camel_case {
                    value["completionStatus"] = json!("finished_successfully");
                    value["endTurn"] = json!(true);
                } else {
                    value["status"] = json!("finished_successfully");
                    value["end_turn"] = json!(true);
                }
                let result = message(&value, 0).unwrap();
                assert_eq!(
                    result.is_final, expected,
                    "phase={phase:?}, camel_case={camel_case}"
                );
                assert!(result.finished_at.is_none());
            }
        }
        for value in [
            json!({"id":"a","role":"assistant","text":"stream","completionStatus":"in_progress","endTurn":false}),
            json!({"id":"a","role":"assistant","text":"partial","completionStatus":"finished_successfully","endTurn":true,"partial":true}),
            json!({"id":"a","role":"assistant","text":"tool","completionStatus":"finished_successfully","endTurn":true,"running_tool":true}),
        ] {
            assert!(!message(&value, 0).unwrap().is_final);
        }
    }

    #[test]
    fn terminal_evidence_skips_intermediate_tool_and_streaming_rows() {
        let rows = json!([
            {"id":"a","role":"assistant","text":"working","phase":"commentary","completed":1700000000000_i64},
            {"id":"b","role":"assistant","text":"tool stage","finish":"tool-calls","time":{"completed":1700000000000_i64}},
            {"id":"c","role":"assistant","text":"done","phase":"stop","completed":1700000000000_i64},
            {"id":"d","role":"assistant","text":"still streaming","phase":"final","completionStatus":"in_progress","endTurn":false},
            {"id":"e","role":"assistant","text":"final","phase":"final","completionStatus":"finished_successfully","endTurn":true},
            {"id":"f","role":"tool","text":"tool output","index_final":true}
        ]);
        let found = messages(rows.as_array().unwrap());
        assert_eq!(
            found
                .iter()
                .filter(|m| m.is_final)
                .map(|m| m.message_id.as_str())
                .collect::<Vec<_>>(),
            ["c", "e"]
        );
        assert!(
            found[4].finished_at.is_none(),
            "creation time is not a finish timestamp"
        );
    }

    #[test]
    fn codex_final_requires_completed_turn_and_exact_final_phase() {
        let thread = json!({"turns":[
            {"id":"one","status":"completed","completedAt":1700000000,"items":[{"id":"u","type":"userMessage","content":[{"type":"text","text":"go"}]},{"id":"a","type":"agentMessage","phase":"commentary","text":"progress"},{"id":"f","type":"agentMessage","phase":"final_answer","text":"done"}]},
            {"id":"two","status":"inProgress","items":[{"id":"a","type":"agentMessage","phase":"final_answer","text":"partial"}]}
        ]});
        let rows = codex_turns(&thread);
        assert_eq!(rows.iter().filter(|m| m.is_final).count(), 1);
        assert_eq!(rows[2].message_id, "turn:one:f");
        assert!(rows[2].finished_at.is_some());
        assert!(!rows[3].is_final);
    }

    #[test]
    fn jsonl_deduplicates_mirrors_and_attaches_only_matching_completion() {
        let rows = [
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"go"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"working"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"done"}]}}),
            json!({"timestamp":"2026-12-10T12:00:00Z","type":"event_msg","payload":{"type":"task_complete"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","text":"later progress"}}),
        ];
        let bytes = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let rows = transcript(bytes.as_bytes());
        assert_eq!(rows.len(), 4);
        assert!(rows[2].is_final);
        assert_eq!(
            rows[2].finished_at.as_deref(),
            Some("2026-12-10T12:00:00+00:00")
        );
        assert!(!rows[3].is_final);
    }

    #[test]
    fn another_turn_or_failed_terminal_does_not_finalize_a_candidate() {
        for completion in [
            json!({"type":"task_complete","turn_id":"other"}),
            json!({"type":"task_complete","turn_id":"current","status":"failed"}),
            json!({"type":"turn_failed","turn_id":"current"}),
        ] {
            let rows = [
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"current"}}),
                json!({"type":"response_item","payload":{"role":"assistant","type":"message","phase":"final_answer","text":"candidate"}}),
                json!({"timestamp":"2026-12-10T12:00:00Z","type":"event_msg","payload":completion}),
            ];
            let bytes = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!transcript(bytes.as_bytes())[0].is_final);
        }
    }

    #[test]
    fn known_empty_is_distinct_from_malformed_and_unsupported_source() {
        for source in [b"[]".as_slice(), br#"{"messages":[]}"#, br#"{"data":[]}"#] {
            let observed = transcript_observation(source);
            assert!(observed.recognized);
            assert!(observed.messages.is_empty());
        }
        for source in [
            b"{".as_slice(),
            b"plain text",
            br#"{"arbitrary":"metadata"}"#,
        ] {
            assert!(!transcript_observation(source).recognized);
        }
    }

    #[test]
    fn private_metadata_is_indexed_and_removed_from_public_message_pages() {
        let public = json!({"messages":[{"id":"a","role":"assistant","text":"done","timestamp":"2026-12-10T12:00:00Z"}],"next_cursor":null,"complete":false});
        let mut internal = public.clone();
        internal["messages"][0]["_herder_index"] =
            json!({"phase":"final","completionStatus":"finished_successfully","endTurn":true});
        let rows = message_observations(internal["messages"].as_array().unwrap());
        assert!(rows[0].message.is_final);
        assert!(rows[0].finality_known);
        assert_eq!(rows[0].message.timestamp_ms, Some(1796904000000));
        assert_eq!(public_page(internal), public);
    }

    #[test]
    fn terminal_event_cannot_promote_reasoning_partial_or_error_content() {
        for content in [
            json!({"role":"assistant","phase":"final_answer","content":[{"type":"reasoning","text":"internal thought"}]}),
            json!({"role":"assistant","phase":"final_answer","text":"partial","partial":true}),
            json!({"role":"assistant","phase":"final_answer","text":"errored","error":{"message":"failed"}}),
            json!({"role":"assistant","phase":"final_answer","text":"tool in progress","running_tool":true}),
            json!({"role":"assistant","phase":"final_answer","text":"tool recipient","recipient":"python"}),
            json!({"role":"assistant","phase":"final_answer","text":"unfinished","endTurn":false}),
            json!({"role":"assistant","phase":"final_answer","text":"tool stage","finish":"tool-calls"}),
        ] {
            let rows = [
                json!({"type":"response_item","payload":content}),
                json!({"type":"event_msg","payload":{"type":"task_complete"}}),
            ];
            let bytes = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            let observed = transcript(bytes.as_bytes());
            assert_eq!(
                observed.len(),
                1,
                "intermediate text should remain searchable"
            );
            assert!(!observed[0].is_final);
        }
    }
}
