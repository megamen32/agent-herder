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

/// A requested model absent from the actual wire options was not applied.
pub(super) fn unapplied_warning(settings: Option<&crate::domain::turn_settings::TurnSettings>, applied: bool) -> Option<Value> {
    let model = settings?.model.as_ref()?;
    (!applied).then(|| serde_json::json!({"code":"model_not_applied", "text":"Requested model was not applied; the provider's own choice is used.", "requested_model":model}))
}

pub(super) fn combine_warning(local: Option<Value>, adapter: Option<Value>) -> Option<Value> {
    match (local, adapter) {
        (Some(mut local), Some(adapter)) => { local["previous_warning"] = adapter; Some(local) }
        (local, adapter) => local.or(adapter),
    }
}

#[test]
fn warning_decisions_preserve_provider_warning() {
    use crate::domain::turn_settings::TurnSettings;
    let settings = TurnSettings { model: Some("wanted".into()), ..Default::default() };
    assert!(unapplied_warning(None, false).is_none());
    assert!(unapplied_warning(Some(&settings), true).is_none());
    let local = unapplied_warning(Some(&settings), false).unwrap();
    assert_eq!(local["code"], "model_not_applied");
    let adapter = json!({"code":"existing"});
    assert_eq!(combine_warning(None, Some(adapter.clone())), Some(adapter.clone()));
    assert_eq!(combine_warning(Some(local.clone()), None), Some(local.clone()));
    assert_eq!(combine_warning(Some(local), Some(adapter.clone())).unwrap()["previous_warning"], adapter);
}
