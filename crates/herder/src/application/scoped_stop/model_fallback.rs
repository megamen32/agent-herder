//! Model choice for a create request. Pure decisions: an unknown or unusable
//! model never refuses the create. The session starts on the default model and
//! the response carries a warning. Routine, so no owner question is asked.
use serde_json::{Value, json};

/// What the instance catalog said about a named model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Catalog {
    Listed,
    Unlisted,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Keep,
    Fallback(&'static str),
}

/// `supported`: the harness takes a model at create and the id is well formed.
/// The catalog is consulted only for a supported, named model.
pub fn verdict(model: Option<&str>, supported: bool, catalog: impl FnOnce() -> Catalog) -> Verdict {
    match (model, supported) {
        (None, _) => Verdict::Keep,
        (Some(_), false) => Verdict::Fallback("model_not_supported"),
        (Some(_), true) => match catalog() {
            Catalog::Listed => Verdict::Keep,
            Catalog::Unlisted => Verdict::Fallback("unsupported_model"),
            Catalog::Unavailable => Verdict::Fallback("model_catalog_unavailable"),
        },
    }
}

/// One warning entry for the create response. Names the requested model and
/// the reason only, never a provider handle or prompt text.
pub fn warning(reason: &'static str, requested: &str) -> Value {
    json!({
        "code": reason,
        "model": requested,
        "effect": "default_model",
        "message": "requested model was not used; the session starts on the default model",
    })
}

/// Adds `warnings` to a success body when there are any.
pub fn with_warnings(mut body: Value, warnings: &[Value]) -> Value {
    if !warnings.is_empty() {
        body["warnings"] = json!(warnings);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_never_refuses_an_unknown_model() {
        let cases: [(Option<&str>, bool, Catalog, Verdict); 6] = [
            (None, false, Catalog::Unavailable, Verdict::Keep),
            (Some("gpt-x"), true, Catalog::Listed, Verdict::Keep),
            (Some("gpt-x"), true, Catalog::Unlisted, Verdict::Fallback("unsupported_model")),
            (Some("gpt-x"), true, Catalog::Unavailable, Verdict::Fallback("model_catalog_unavailable")),
            (Some("bad model"), false, Catalog::Listed, Verdict::Fallback("model_not_supported")),
            (Some("gpt-x"), false, Catalog::Listed, Verdict::Fallback("model_not_supported")),
        ];
        for (model, supported, catalog, expected) in cases {
            assert_eq!(verdict(model, supported, || catalog), expected, "{model:?} {supported} {catalog:?}");
        }
    }

    #[test]
    fn catalog_is_not_read_without_a_supported_named_model() {
        let read = || -> Catalog { panic!("catalog must not be read") };
        assert_eq!(verdict(None, true, read), Verdict::Keep);
        assert_eq!(verdict(Some("x"), false, read), Verdict::Fallback("model_not_supported"));
    }

    #[test]
    fn warnings_are_added_only_when_present() {
        let w = warning("unsupported_model", "gpt-x");
        let cases: [(Vec<Value>, bool); 2] = [(vec![], false), (vec![w.clone()], true)];
        for (warnings, present) in cases {
            let body = with_warnings(json!({"_herder_create_task": "t"}), &warnings);
            assert_eq!(body.get("warnings").is_some(), present);
            assert_eq!(body["_herder_create_task"], "t");
        }
    }

    #[test]
    fn warning_names_model_and_reason_only() {
        let w = warning("model_catalog_unavailable", "gpt-x");
        assert_eq!(w["code"], "model_catalog_unavailable");
        assert_eq!(w["model"], "gpt-x");
        assert_eq!(w["effect"], "default_model");
    }
}
