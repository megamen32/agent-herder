use serde_json::Value;
#[cfg(test)]
use serde_json::json;

/// The adapter declares in initialize that it selects a model on every send.
pub(super) fn declared(capabilities: &Value) -> bool {
    capabilities["browserFeatures"]["modelSwitch"] == true
}

/// An adapter that selects a model on every send (`browserFeatures.modelSwitch`)
/// receives the requested session or workflow model as is; it selects it or
/// falls back to its own default and says so; an empty model keeps the page choice. Other adapters keep their rules.
pub(super) fn requested_model<'a>(
    capabilities: &Value,
    settings: Option<&'a crate::domain::turn_settings::TurnSettings>,
) -> Option<&'a str> {
    declared(capabilities)
        .then(|| settings?.model.as_deref())
        .flatten()
}

#[test]
fn requested_model_reaches_only_adapters_that_switch_models() {
    use crate::domain::turn_settings::TurnSettings;
    let settings = |model: Option<&str>| TurnSettings {
        model: model.map(str::to_owned),
        ..TurnSettings::default()
    };
    let switch = json!({"browserFeatures":{"modelSwitch":true}});
    let wanted = settings(Some("6.3 Astra Лёгкий"));
    assert_eq!(requested_model(&switch, Some(&wanted)), Some("6.3 Astra Лёгкий"));
    assert_eq!(requested_model(&json!({"browserFeatures":{"modelSwitch":false}}), Some(&wanted)), None);
    assert_eq!(requested_model(&json!({}), Some(&wanted)), None);
    assert_eq!(requested_model(&switch, None), None);
    assert_eq!(requested_model(&switch, Some(&settings(None))), None);
    assert_eq!(requested_model(&switch, Some(&settings(Some(" ")))), Some(" "));
    assert_eq!(requested_model(&switch, Some(&settings(Some("")))), Some(""));
}
