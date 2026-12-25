//! Versioned identity of the named-step key grammar.
//!
//! A host must persist the codec with admission, before any journal or pending
//! call exists, and use exactly that value for every replay and resume. An
//! absent historical value means Legacy; an unknown stored value must fail
//! closed (do not default on a decode error). Never infer a codec from keys or
//! rewrite an old journal. Do not admit encoded runs until every possible
//! owner/rollback runtime enforces the stored version. Herder currently keeps
//! the legacy default; this crate does not activate the new format.
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKeyCodec {
    #[default]
    Legacy,
    PercentEncodedV1,
}

impl StepKeyCodec {
    /// A truly absent historical field is Legacy. Present but null, invalid,
    /// or future versions are not equivalent to absence.
    pub fn from_persisted(value: Option<&serde_json::Value>) -> Result<Self, &'static str> {
        match value {
            None => Ok(Self::Legacy),
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|_| "workflow_step_key_codec_unknown"),
        }
    }

    /// Legacy interpolation is intentionally unchanged. V1 uses the exact
    /// UTF-8 percent-encoding of JavaScript encodeURIComponent on a string.
    pub fn name_segment(self, name: &str) -> String {
        if self == Self::Legacy {
            return name.to_owned();
        }
        let mut encoded = String::new();
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                encoded.push(char::from(byte));
            } else {
                write!(&mut encoded, "%{byte:02X}").expect("writing to String cannot fail");
            }
        }
        encoded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_identity_is_explicit_and_unknown_version_is_rejected() {
        assert_eq!(StepKeyCodec::default(), StepKeyCodec::Legacy);
        assert_eq!(serde_json::from_str::<StepKeyCodec>("\"percent_encoded_v1\"").unwrap(),
            StepKeyCodec::PercentEncodedV1);
        assert!(serde_json::from_str::<StepKeyCodec>("\"percent_encoded_v9\"").is_err());
        assert_eq!(StepKeyCodec::from_persisted(None), Ok(StepKeyCodec::Legacy));
        assert_eq!(StepKeyCodec::from_persisted(Some(&serde_json::json!("percent_encoded_v1"))),
            Ok(StepKeyCodec::PercentEncodedV1));
        for value in [serde_json::Value::Null, serde_json::json!("percent_encoded_v9"), serde_json::json!(true)] {
            assert_eq!(StepKeyCodec::from_persisted(Some(&value)), Err("workflow_step_key_codec_unknown"));
        }
        assert_eq!(StepKeyCodec::PercentEncodedV1.name_segment("a/b#c:é😀% @"),
            "a%2Fb%23c%3A%C3%A9%F0%9F%98%80%25%20%40");
        assert_eq!(StepKeyCodec::Legacy.name_segment("a/b#c:é"), "a/b#c:é");
    }
}
