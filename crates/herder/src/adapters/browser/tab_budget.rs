//! Conservative lifetime budget: a failed create may still have opened a tab.

pub(super) const MAX_CREATED_TABS: usize = 3;

pub(super) fn reserve(created: usize) -> Option<usize> {
    (created < MAX_CREATED_TABS).then(|| created + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_creation_budget_table() {
        for (created, expected) in [(0, Some(1)), (1, Some(2)), (2, Some(3)), (3, None), (4, None)] {
            assert_eq!(reserve(created), expected);
        }
        assert_eq!(MAX_CREATED_TABS, 3);
    }
}
