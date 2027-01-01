pub(crate) fn trusted_config_ancestor(owner: u32, mode: u32, directory: bool, index: usize, uid: u32) -> bool {
    (owner == uid || owner == 0) && mode & 0o022 == 0 && (index == 0 || directory)
}

pub(crate) fn private_config_file(regular: bool, links: u64, mode: u32, bytes: u64) -> bool {
    regular && links == 1 && mode & 0o077 == 0 && bytes <= 65_536
}

#[cfg(test)]
mod native_boundary_tests {
    use super::*;

    #[test]
    fn native_config_boundary_decisions_are_pure() {
        for (owner, mode, directory, index, expected) in [
            (1001, 0o700, true, 1, true),
            (0, 0o755, true, 1, true),
            (1002, 0o700, true, 1, false),
            (1001, 0o770, true, 1, false),
            (1001, 0o600, false, 1, false),
            (1001, 0o600, false, 0, true),
        ] {
            assert_eq!(
                trusted_config_ancestor(owner, mode, directory, index, 1001),
                expected
            );
        }
        for (regular, links, mode, bytes, expected) in [
            (true, 1, 0o600, 65_536, true),
            (true, 1, 0o600, 65_537, false),
            (true, 2, 0o600, 10, false),
            (false, 1, 0o600, 10, false),
            (true, 1, 0o644, 10, false),
        ] {
            assert_eq!(private_config_file(regular, links, mode, bytes), expected);
        }
    }
}
