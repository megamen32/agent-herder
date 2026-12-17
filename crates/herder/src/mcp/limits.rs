#[cfg(test)]
mod tests {
    use super::resolve_limit;

    #[test]
    fn resolves_and_clamps_limits() {
        for (raw, expected) in [
            (None, 4),
            (Some(""), 4),
            (Some("garbage"), 4),
            (Some("0"), 4),
            (Some("1"), 2),
            (Some("100"), 16),
            (Some("7"), 7),
        ] {
            assert_eq!(resolve_limit(raw, 4, 2, 16), expected);
        }
    }
}
pub const DEFAULT_NODE_LIST_SLOTS: usize = 4;
pub const MAX_CONFIGURED_LIMIT: usize = 64;

pub fn resolve_limit(raw: Option<&str>, default: usize, min: usize, max: usize) -> usize {
    raw.and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value != 0)
        .map_or(default, |value| value.clamp(min, max))
}
