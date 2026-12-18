use serde_json::{Value, json};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Native,
    HiddenByHerder(String),
}

pub(super) fn decide(receipt: Result<Value, String>) -> Decision {
    match receipt {
        Ok(value) if value["effect"] == "confirmed" && value["archived"] == true => {
            Decision::Native
        }
        Ok(value) => {
            Decision::HiddenByHerder(value["code"].as_str().unwrap_or("unknown").to_owned())
        }
        Err(error) => Decision::HiddenByHerder(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_outcomes_choose_native_or_reversible_local_archive() {
        for (receipt, expected) in [
            (
                Ok(json!({"effect":"confirmed","archived":true})),
                Decision::Native,
            ),
            (
                Err("Cross-device link".to_string()),
                Decision::HiddenByHerder("Cross-device link".to_string()),
            ),
            (
                Err("unknown".to_string()),
                Decision::HiddenByHerder("unknown".to_string()),
            ),
            (
                Ok(json!({"code":"unsupported_archive"})),
                Decision::HiddenByHerder("unsupported_archive".to_string()),
            ),
        ] {
            assert_eq!(decide(receipt), expected);
        }
    }
}
