    use super::{
        EffortRefusal, REASONING_EFFORTS, effort_without_owner_error, first_message_settings, model_accepted,
        reasoning_effort_refusal, unknown_effort_error, valid_owner_model,
    };
    use crate::domain::turn_settings::TurnSettings;
    #[test]
    fn provider_qualified_model_ids_are_valid() {
        assert!(valid_owner_model("opencodex/gpt-5.6-sol"));
        assert!(valid_owner_model(
            "opencodex/omniroute/opencode/glm-5.3-flash-free"
        ));
        assert!(valid_owner_model("openai:gpt-5.6-sol"));
        assert!(valid_owner_model("bigmodel-api/GLM-5.3-Flash$low"));
        assert!(valid_owner_model("responses.gpt-6.3-astra?reasoning=low"));
        assert!(valid_owner_model("anthropic.claude-sonnet-5-6"));
        assert!(!valid_owner_model("--model"));
        assert!(!valid_owner_model("$low"));
        assert!(!valid_owner_model("/gpt-5.6-sol"));
        assert!(!valid_owner_model("openai/gpt 5.6"));
    }
    #[test]
    fn opencode_model_is_a_create_option_not_a_first_message_setting() {
        let settings = TurnSettings {
            model: Some("opencodex/gpt-5.6-sol".into()),
            ..Default::default()
        };
        assert_eq!(first_message_settings(Some(settings.clone()), true), None);
        assert_eq!(
            first_message_settings(Some(settings.clone()), false),
            Some(settings)
        );
    }
    #[test]
    fn a_picker_label_is_accepted_only_where_a_send_selects_the_model() {
        let long = "x".repeat(201);
        for (owner, per_send, model, expected) in [
            (true, false, "opencodex/gpt-5.6-sol", true),
            (true, false, "6.2 Sol Medium", false),
            (false, true, "6.2 Sol Medium", true),
            (false, true, "6.2 Sol Средний", true),
            (false, true, " ", false),
            (false, true, "a\nb", false),
            (false, true, long.as_str(), false),
            (false, false, "6.2 Sol Medium", false),
            (false, false, "opencodex/gpt-5.6-sol", false),
        ] {
            assert_eq!(model_accepted(owner, per_send, model), expected, "{owner} {per_send} {model}");
        }
    }
    #[test]
    fn reasoning_effort_is_decided_from_one_list_of_accepted_values() {
        for effort in REASONING_EFFORTS {
            assert_eq!(reasoning_effort_refusal(true, Some(effort)), None, "{effort}");
        }
        for (has_owner, effort, expected) in [
            (true, None, None),
            (false, None, None),
            (true, Some("turbo"), Some(EffortRefusal::Unknown)),
            (true, Some(""), Some(EffortRefusal::Unknown)),
            (true, Some("LOW"), Some(EffortRefusal::Unknown)),
            (false, Some("low"), Some(EffortRefusal::InstanceTakesNoEffort)),
            (false, Some("turbo"), Some(EffortRefusal::InstanceTakesNoEffort)),
        ] {
            assert_eq!(reasoning_effort_refusal(has_owner, effort), expected, "{has_owner} {effort:?}");
        }
    }
    #[test]
    fn an_effort_refusal_names_the_accepted_values_or_says_there_are_none() {
        let unknown = unknown_effort_error().structured_content.unwrap();
        assert_eq!(unknown["code"], "invalid_reasoning_effort");
        assert_eq!(unknown["expected"], serde_json::json!(REASONING_EFFORTS));
        let without = effort_without_owner_error().structured_content.unwrap();
        assert_eq!(without["expected"], serde_json::json!(["this instance takes no reasoning effort"]));
    }
