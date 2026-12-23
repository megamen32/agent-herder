//! Stderr contract of the release bridge. Pure decision: no I/O, no clock.
//! A diagnostic line may only be a known advisory warning, and it must never
//! carry the claim token of the request. A line cut off at process exit is
//! still the same warning, so the check compares lines without their newline.

const ADVISORY_LINE: &str = "release lease unavailable_proceeding";
const ADVISORY_PREFIX: &str = "lease unavailable_proceeding: ";

/// 1-based number of the first stderr line that breaks the contract, or `None`.
/// The number is returned instead of the line so a failure never prints a token.
pub fn first_violation(stderr: &str, token: Option<&str>) -> Option<usize> {
    stderr
        .lines()
        .position(|line| !is_allowed_line(line, token))
        .map(|index| index + 1)
}

fn is_allowed_line(line: &str, token: Option<&str>) -> bool {
    let known = line == ADVISORY_LINE || line.starts_with(ADVISORY_PREFIX);
    let carries_token = token.is_some_and(|t| !t.is_empty() && line.contains(t));
    known && !carries_token
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "f0f1f2f3f4f5f6f7f8f9";

    #[test]
    fn stderr_contract_decision_table() {
        let cases: [(&str, Option<&str>, Option<usize>); 10] = [
            ("", Some(TOKEN), None),
            ("release lease unavailable_proceeding\n", Some(TOKEN), None),
            ("release lease unavailable_proceeding", Some(TOKEN), None),
            (
                "release lease unavailable_proceeding\nrelease lease unavailable_proceeding\n",
                Some(TOKEN),
                None,
            ),
            (
                "lease unavailable_proceeding: BrokenPipe [\"/tmp/leases\"]\n",
                Some(TOKEN),
                None,
            ),
            (
                "release lease unavailable_proceeding\nlease unavailable_proceeding: Other []\n",
                None,
                None,
            ),
            ("panicked at src/main.rs:1\n", Some(TOKEN), Some(1)),
            (
                "release lease unavailable_proceeding\nreleased f0f1f2f3f4f5f6f7f8f9\n",
                Some(TOKEN),
                Some(2),
            ),
            (
                "lease unavailable_proceeding: InvalidData f0f1f2f3f4f5f6f7f8f9\n",
                Some(TOKEN),
                Some(1),
            ),
            (
                "lease unavailable_proceeding: InvalidData []\n",
                Some(""),
                None,
            ),
        ];
        for (stderr, token, expected) in cases {
            assert_eq!(
                first_violation(stderr, token),
                expected,
                "stderr={stderr:?}"
            );
        }
    }

    #[test]
    fn line_carrying_the_token_is_rejected_even_with_a_known_prefix() {
        let line = format!("{ADVISORY_PREFIX}Other {TOKEN}\n");
        assert_eq!(first_violation(&line, Some(TOKEN)), Some(1));
        assert_eq!(first_violation(&line, None), None);
    }
}
