//! Platform-independent bounded display text.
/// Limit JSON-escaped bytes as quotes, control characters and Unicode differ in cost.
pub fn excerpt(text: &str, budget: usize) -> String {
    let mut size = 0;
    let mut end = 0;
    for (i, c) in text.char_indices() {
        size += match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            c if c < ' ' => 6,
            c => c.len_utf8(),
        };
        if size <= budget.saturating_sub(3) {
            end = i + c.len_utf8()
        }
        if size > budget {
            return format!("{}…", &text[..end]);
        }
    }
    text.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_and_unicode_excerpts_preserve_the_original_contract() {
        assert_eq!(excerpt("short", 5), "short");
        assert_eq!(excerpt("abcde", 4), "a…");
        assert_eq!(excerpt("абв", 5), "а…");
        assert_eq!(excerpt("a\\bc", 4), "a…");
        assert_eq!(excerpt("a\u{1}b", 7), "a…");
    }
}
