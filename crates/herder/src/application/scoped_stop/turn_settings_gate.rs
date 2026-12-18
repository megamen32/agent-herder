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

#[test]
fn only_a_model_reaches_a_model_switching_adapter() {
    use crate::domain::turn_settings::TurnSettings;
    let model = TurnSettings { model: Some("6.2 Sol Instant".into()), ..TurnSettings::default() };
    let effort = TurnSettings { reasoning_effort: Some("low".into()), ..model.clone() };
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
