//! Stable hex digest used for effect keys and deterministic jitter.

/// Lowercase hex SHA-256 of `value`.
pub fn digest(value: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    Sha256::digest(value)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::digest;

    #[test]
    fn digest_is_lowercase_hex_sha256() {
        for (input, expected) in [
            ("", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            ("abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        ] {
            assert_eq!(digest(input.as_bytes()), expected);
        }
    }
}
