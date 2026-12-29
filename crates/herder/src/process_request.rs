//! Portable process request schema. Validation does not grant or reserve scratch storage.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScratchRequest {
    /// A policy installed by the runtime owner, never a caller-selected path.
    pub policy_ref: String,
    /// Conservative peak; retained in full until the original tree is stopped.
    pub peak_bytes: u64,
}
impl ScratchRequest {
    pub fn validate(&self) -> io::Result<()> {
        if self.policy_ref.is_empty()
            || self.policy_ref.len() > 128
            || self.policy_ref.contains('\0')
            || self.peak_bytes == 0
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid scratch request"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scratch_wire_request_keeps_exact_shape_and_validation() {
        let expected = json!({"policy_ref":"installed","peak_bytes":1024});
        let request: ScratchRequest = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), expected);
        assert!(request.validate().is_ok());
        for request in [
            ScratchRequest { policy_ref: String::new(), peak_bytes: 1 },
            ScratchRequest { policy_ref: "bad\0ref".into(), peak_bytes: 1 },
            ScratchRequest { policy_ref: "installed".into(), peak_bytes: 0 },
        ] {
            assert_eq!(request.validate().unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        assert!(serde_json::from_value::<ScratchRequest>(json!({
            "policy_ref":"installed","peak_bytes":1024,"path":"/tmp/not-authorized"
        })).is_err());
    }
}
