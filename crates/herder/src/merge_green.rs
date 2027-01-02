const THREE_HOURS_MS: i64 = 3 * 60 * 60 * 1_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JoinerHealth {
    pub created_ms: i64,
    pub committed_ms: i64,
    pub draft: bool,
    pub mergeable: String,
    pub has_failed_check: bool,
    pub integration_batch_failed: bool,
}

/// Whether this stale, unhealthy joiner should stop holding its listed members.
pub fn should_release_members(now_ms: i64, joiner: &JoinerHealth) -> bool {
    let age_anchor_ms = joiner.created_ms.max(joiner.committed_ms);
    now_ms.saturating_sub(age_anchor_ms) > THREE_HOURS_MS
        && (joiner.draft
            || joiner.mergeable == "CONFLICTING"
            || joiner.has_failed_check
            || joiner.integration_batch_failed)
}

#[cfg(test)]
mod tests {
    use super::{should_release_members, JoinerHealth, THREE_HOURS_MS};

    fn joiner(created_ms: i64, committed_ms: i64) -> JoinerHealth {
        JoinerHealth {
            created_ms,
            committed_ms,
            draft: false,
            mergeable: "MERGEABLE".to_owned(),
            has_failed_check: false,
            integration_batch_failed: false,
        }
    }

    #[test]
    fn releases_stale_joiners_for_each_existing_failure_kind() {
        let now_ms = 24 * 60 * 60 * 1_000;
        let old = now_ms - 4 * 60 * 60 * 1_000;

        let mut draft = joiner(old, old);
        draft.draft = true;
        assert!(should_release_members(now_ms, &draft));

        let mut conflicting = joiner(old, old);
        conflicting.mergeable = "CONFLICTING".to_owned();
        assert!(should_release_members(now_ms, &conflicting));

        let mut red_check = joiner(old, old);
        red_check.has_failed_check = true;
        assert!(should_release_members(now_ms, &red_check));

        let mut red_batch = joiner(old, old);
        red_batch.integration_batch_failed = true;
        assert!(should_release_members(now_ms, &red_batch));
    }

    #[test]
    fn healthy_or_not_yet_stale_joiners_keep_their_members() {
        let now_ms = 24 * 60 * 60 * 1_000;
        let old = now_ms - 4 * 60 * 60 * 1_000;
        let mut healthy = joiner(old, old);
        assert!(!should_release_members(now_ms, &healthy));

        healthy.has_failed_check = true;
        let fresh = now_ms - 60 * 60 * 1_000;
        healthy.created_ms = fresh;
        healthy.committed_ms = fresh;
        assert!(!should_release_members(now_ms, &healthy));
    }

    #[test]
    fn the_existing_three_hour_threshold_is_strict() {
        let now_ms = 24 * 60 * 60 * 1_000;
        let mut broken = joiner(now_ms - THREE_HOURS_MS, now_ms - THREE_HOURS_MS);
        broken.has_failed_check = true;
        assert!(!should_release_members(now_ms, &broken));

        broken.created_ms -= 1;
        broken.committed_ms -= 1;
        assert!(should_release_members(now_ms, &broken));
    }

    #[test]
    fn age_begins_at_the_later_of_pr_creation_and_latest_commit() {
        let now_ms = 24 * 60 * 60 * 1_000;
        let old = now_ms - 24 * 60 * 60 * 1_000;
        let recent = now_ms - 60 * 60 * 1_000;

        let mut created_recently = joiner(recent, old);
        created_recently.has_failed_check = true;
        assert!(!should_release_members(now_ms, &created_recently));

        let mut committed_recently = joiner(old, recent);
        committed_recently.has_failed_check = true;
        assert!(!should_release_members(now_ms, &committed_recently));
    }
}
