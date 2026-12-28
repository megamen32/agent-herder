/// Codex takes every turn setting; a model-switching adapter takes a model alone.
pub(super) fn settings_supported(
    settings: Option<&crate::domain::turn_settings::TurnSettings>,
    codex: bool,
    model_switch: bool,
) -> bool {
    use crate::domain::turn_settings::TurnSettings;
    match settings {
        None => true,
        Some(_) if codex => true,
        Some(s) => model_switch && s.model.is_some() && *s == TurnSettings { model: s.model.clone(), ..TurnSettings::default() },
    }
}

pub(super) fn refusal(settings: Option<&crate::domain::turn_settings::TurnSettings>, model: bool) -> serde_json::Value {
    use serde_json::json;
    let allowed = if model { vec!["model"] } else { vec![] };
    let supplied = json!(settings);
    let unsupported = supplied.as_object().into_iter().flat_map(|fields| fields.keys())
        .filter(|field| !allowed.contains(&field.as_str())).collect::<Vec<_>>();
    json!({"code":"turn_settings_unsupported", "effect":"none", "unsupported":unsupported, "allowed":allowed})
}

#[test]
fn only_a_model_reaches_a_model_switching_adapter() {
    use crate::domain::turn_settings::TurnSettings;
    let model = TurnSettings { model: Some("6.2 Sol Instant".into()), ..TurnSettings::default() };
    let effort = TurnSettings { reasoning_effort: Some("low".into()), ..model.clone() };
    assert_eq!(refusal(Some(&model), false)["unsupported"], serde_json::json!(["model"]));
    assert_eq!(refusal(Some(&effort), true)["unsupported"], serde_json::json!(["reasoningEffort"]));
    for (settings, codex, switch, expected) in [
        (None, false, false, true),
        (Some(&effort), true, false, true),
        (Some(&model), false, true, true),
        (Some(&model), false, false, false),
        (Some(&effort), false, true, false),
        (Some(&TurnSettings::default()), false, true, false),
    ] {
        assert_eq!(settings_supported(settings, codex, switch), expected);
    }
}
