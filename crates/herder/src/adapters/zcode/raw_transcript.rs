//! Pure response shaping for `getRawTranscript`: base64 export, the 4 MiB AHAP
//! frame budget and the closed failure faults. Export is all-or-nothing: an
//! oversized transcript is refused, never truncated, so `complete` is always true.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::native_transcript::Failure;
use crate::adapters::ahap_dispatch::Fault;

/// AHAP frame limit including the LF terminator (`ahap-legacy-read.ts`, stdio `MAX`).
pub const FRAME_BUDGET_BYTES: usize = 4 * 1024 * 1024;
/// Reserve for the JSON-RPC envelope and an id of up to 4096 bytes.
const ENVELOPE_RESERVE_BYTES: usize = 4096 + 512;
pub const LIMITATION: &str = "Complete persisted current conversation in one native SQLite snapshot; runtime readiness and pending input queue are not asserted.";

/// Standard base64 length of `raw_len` bytes, padding included.
pub fn encoded_len(raw_len: usize) -> usize {
    raw_len.div_ceil(3) * 4
}

/// Refuses before encoding when the base64 text alone cannot fit the frame.
pub fn fits_before_encoding(raw_len: usize) -> bool {
    encoded_len(raw_len).saturating_add(ENVELOPE_RESERVE_BYTES) < FRAME_BUDGET_BYTES
}

/// Exact check on the serialized result against the same budget.
pub fn fits_frame(result: &Value) -> bool {
    serde_json::to_vec(result)
        .map(|bytes| bytes.len().saturating_add(ENVELOPE_RESERVE_BYTES) < FRAME_BUDGET_BYTES)
        .unwrap_or(false)
}

pub fn frame_fault() -> Fault {
    Fault {
        code: -32001,
        message: "AHAP response exceeds 4 MiB frame limit; request a smaller read or use the legacy native export path. No truncated transcript was returned.",
        data: None,
    }
}

/// Native failures surface as the TS adapter does: -32000 with the closed code only.
pub fn failure_fault(failure: Failure) -> Fault {
    Fault {
        code: -32000,
        message: "ZCode adapter call failed",
        data: Some(json!({
            "outcome": "read_failed",
            "method": "getRawTranscript",
            "diagnostic": {"source": "zcode-native-transcript", "persisted": failure.code()},
        })),
    }
}

/// Builds the RawTranscriptExport wire value. `bytes_base64` is standard base64.
/// `kind` is `native-api` for the snapshot read or `native-file` for the SQLite store.
pub fn export(bytes: &[u8], kind: &str, location: &str) -> Result<Value, Fault> {
    if !fits_before_encoding(bytes.len()) {
        return Err(frame_fault());
    }
    let result = json!({
        "bytes_base64": STANDARD.encode(bytes),
        "complete": true,
        "source": {"kind": kind, "location": location, "format": "json"},
        "timestampCoverage": "native",
        "limitations": [LIMITATION],
    });
    if fits_frame(&result) {
        Ok(result)
    } else {
        Err(frame_fault())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_length_counts_padding() {
        let cases = [(0, 0), (1, 4), (2, 4), (3, 4), (4, 8), (6, 8)];
        for (raw, want) in cases {
            assert_eq!(encoded_len(raw), want, "raw {raw}");
        }
    }

    #[test]
    fn budget_refuses_bytes_whose_encoding_cannot_fit() {
        let limit = FRAME_BUDGET_BYTES - ENVELOPE_RESERVE_BYTES;
        assert!(fits_before_encoding(limit / 4 * 3 - 3));
        assert!(!fits_before_encoding(FRAME_BUDGET_BYTES));
    }

    #[test]
    fn result_budget_is_exact_on_the_serialized_value() {
        assert!(fits_frame(&json!({"a": "b"})));
        let huge = json!({"a": "x".repeat(FRAME_BUDGET_BYTES)});
        assert!(!fits_frame(&huge));
    }

    #[test]
    fn export_is_complete_base64_with_native_source() {
        let result = export(b"{\"a\":1}", "native-file", "/state/native.db").unwrap();
        assert_eq!(result["bytes_base64"], "eyJhIjoxfQ==");
        assert_eq!(result["complete"], true);
        assert_eq!(
            result["source"],
            json!({"kind": "native-file", "location": "/state/native.db", "format": "json"})
        );
        assert_eq!(result["timestampCoverage"], "native");
        assert_eq!(result["limitations"], json!([LIMITATION]));
    }

    #[test]
    fn export_reports_the_native_api_source_kind() {
        let result = export(b"{}", "native-api", "zcode app-server session/read").unwrap();
        assert_eq!(
            result["source"],
            json!({"kind": "native-api", "location": "zcode app-server session/read", "format": "json"})
        );
    }

    #[test]
    fn export_refuses_instead_of_truncating() {
        let big = vec![b'x'; FRAME_BUDGET_BYTES];
        let fault = export(&big, "native-file", "/state/native.db").unwrap_err();
        assert_eq!(fault.code, -32001);
        assert_eq!(fault.data, None);
    }

    #[test]
    fn failure_fault_carries_only_the_closed_code() {
        let fault = failure_fault(Failure::SessionNotFound);
        assert_eq!(fault.code, -32000);
        assert_eq!(
            fault.data.unwrap()["diagnostic"],
            json!({"source": "zcode-native-transcript", "persisted": "session_not_found"})
        );
    }
}
