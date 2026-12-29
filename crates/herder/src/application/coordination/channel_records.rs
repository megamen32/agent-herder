//! Shared pure JSONL record framing and topic-name grammar.
pub(crate) fn valid_topic(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

pub(crate) fn append_bytes(content: &str, line: &str) -> Vec<u8> {
    let repair = !content.is_empty() && !content.ends_with('\n');
    let mut bytes = Vec::with_capacity(line.len() + 1 + usize::from(repair));
    if repair { bytes.push(b'\n'); }
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_separator_and_topic_contract() {
        assert_eq!(append_bytes("", "one"), b"one\n");
        assert_eq!(append_bytes("old\n", "one"), b"one\n");
        assert_eq!(append_bytes("old", "one\ntwo"), b"\none\ntwo\n");
        assert!(valid_topic("topic-1_name"));
        for bad in ["", ".hidden", "UPPER", "../x", "a:b"] { assert!(!valid_topic(bad)); }
    }
}
