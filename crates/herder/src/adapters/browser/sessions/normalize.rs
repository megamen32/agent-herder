pub(super) fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end_matches('\n').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_chatgpt_text() {
        for (input, expected) in [
            ("a\r\nb", "a\nb"),
            ("a\n", "a"),
            ("a\n\n\n", "a"),
            ("a\n\nb", "a\n\nb"),
            ("a", "a"),
            ("\n", ""),
        ] {
            assert_eq!(normalize(input), expected);
        }
    }
}
