//! JSON on its way to a file or a pipe that has no buffer of its own.
use serde::Serialize;
use std::io::Write;

/// Same result as `serde_json::to_writer`, which writes token by token: on a
/// plain file each token is a system call of its own. Here the whole value goes
/// out in one write, and nothing at all when it cannot be serialized.
pub fn to_writer(mut out: impl Write, value: &(impl Serialize + ?Sized)) -> serde_json::Result<()> {
    out.write_all(&serde_json::to_vec(value)?).map_err(serde_json::Error::io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Calls(Vec<Vec<u8>>);
    impl Write for Calls {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.push(bytes.to_vec());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_value_goes_out_in_one_write() {
        let value = serde_json::json!({"text": "a \"quoted\"\nline", "list": [1, 2, 3]});
        let mut calls = Calls::default();
        to_writer(&mut calls, &value).unwrap();
        assert_eq!(calls.0, [serde_json::to_vec(&value).unwrap()]);
    }

    #[test]
    fn a_value_that_cannot_be_serialized_writes_nothing() {
        let mut calls = Calls::default();
        let keyed_by_list = std::collections::BTreeMap::from([(vec![1], 1)]);
        assert!(to_writer(&mut calls, &keyed_by_list).is_err());
        assert!(calls.0.is_empty());
    }
}
