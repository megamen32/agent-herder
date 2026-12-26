//! Qwen collection and activation decisions have no I/O.
use super::{COLLECTION, DIMENSIONS, MODEL};
use serde_json::Value;

pub(super) fn collection_compatible(status: u16, body: &Value) -> bool {
    status == 200
        && body["status"] == "ok"
        && body["result"]["config"]["params"]["vectors"]["size"].as_u64() == Some(DIMENSIONS as u64)
        && body["result"]["config"]["params"]["vectors"]["distance"] == "Cosine"
}

pub(super) fn activated(state: &Value) -> bool {
    let activation = &state["qwen_activation"];
    activation["collection"] == COLLECTION
        && activation["model"] == MODEL
        && activation["dimensions"].as_u64() == Some(DIMENSIONS as u64)
        && activation["verified"] == true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn collection_requires_exact_qwen_metadata() {
        let valid = json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}}}});
        let mut wrong_size = valid.clone();
        wrong_size["result"]["config"]["params"]["vectors"]["size"] = json!(3840);
        let mut wrong_distance = valid.clone();
        wrong_distance["result"]["config"]["params"]["vectors"]["distance"] = json!("Dot");
        let mut error = valid.clone();
        error["status"] = json!("error");
        for (status, body, expected) in [
            (200, valid.clone(), true),
            (204, valid.clone(), false),
            (202, valid.clone(), false),
            (307, valid.clone(), false),
            (401, valid.clone(), false),
            (503, valid, false),
            (200, wrong_size, false),
            (200, wrong_distance, false),
            (200, error, false),
            (200, json!({}), false),
            (200, json!(null), false),
        ] {
            assert_eq!(
                collection_compatible(status, &body),
                expected,
                "{status}: {body}"
            );
        }
    }

    #[test]
    fn activation_is_explicit_separate_from_inherited_optin() {
        let good =
            json!({"collection":COLLECTION,"model":MODEL,"dimensions":DIMENSIONS,"verified":true});
        let mut wrong_model = good.clone();
        wrong_model["model"] = json!("legacy");
        let mut wrong_dims = good.clone();
        wrong_dims["dimensions"] = json!(3840);
        let mut wrong_collection = good.clone();
        wrong_collection["collection"] = json!("legacy");
        let mut unverified = good.clone();
        unverified["verified"] = json!(false);
        for (state, expected) in [
            (json!({"options":{"enabled":true}}), false),
            (
                json!({"options":{"enabled":true},"qwen_activation":good.clone()}),
                true,
            ),
            (
                json!({"options":{"enabled":false},"qwen_activation":good.clone()}),
                true,
            ),
            (json!({"qwen_activation":wrong_model}), false),
            (json!({"qwen_activation":wrong_dims}), false),
            (json!({"qwen_activation":wrong_collection}), false),
            (json!({"qwen_activation":unverified}), false),
            (json!({"qwen_activation":true}), false),
            (json!({}), false),
        ] {
            assert_eq!(activated(&state), expected, "{state}");
        }
    }
}
