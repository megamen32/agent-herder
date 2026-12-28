use super::*;

pub fn execution_ref_for(principal_ref: &str, session_ref: &str, request_key: &str) -> String {
    let mut h = Sha256::new();
    for part in [principal_ref, session_ref, request_key] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    format!("exec-{}", hex(&h.finalize()))
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|v| format!("{v:02x}")).collect()
}
