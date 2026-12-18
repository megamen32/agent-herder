pub(super) fn valid_phrase(query: &str) -> bool {
    query.chars().count() <= 1024 && !query.contains('\0') && query.chars().any(char::is_alphanumeric)
}

#[cfg(test)]
mod tests {
    use super::valid_phrase;

    #[test]
    fn phrase_validation_treats_repeated_words_as_one_expression() {
        assert!(valid_phrase(&"word ".repeat(40)));
        assert!(!valid_phrase(&"x".repeat(1025)));
        assert!(!valid_phrase("word\0word"));
        assert!(!valid_phrase(" ! "));
        assert!(valid_phrase("привет мир"));
    }
}
