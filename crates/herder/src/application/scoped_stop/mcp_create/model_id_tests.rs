    use super::{first_message_settings, valid_owner_model};
    use crate::domain::turn_settings::TurnSettings;
    #[test]
    fn provider_qualified_model_ids_are_valid() {
        assert!(valid_owner_model("opencodex/gpt-5.6-sol"));
        assert!(valid_owner_model(
            "opencodex/omniroute/opencode/glm-5.3-flash-free"
        ));
        assert!(valid_owner_model("openai:gpt-5.6-sol"));
        assert!(valid_owner_model("bigmodel-api/GLM-5.3-Flash$low"));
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
