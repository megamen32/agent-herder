pub(crate) fn trusted_config_ancestor(owner: u32, mode: u32, directory: bool, index: usize, uid: u32) -> bool {
    (owner == uid || owner == 0) && mode & 0o022 == 0 && (index == 0 || directory)
}

pub(crate) fn private_config_file(regular: bool, links: u64, mode: u32, bytes: u64) -> bool {
    regular && links == 1 && mode & 0o077 == 0 && bytes <= 65_536
}

pub(crate) fn combined_job_list(
    owner: &serde_json::Value,
    workflows: &serde_json::Value,
    limit: Option<u32>,
) -> serde_json::Value {
    let mut records = std::collections::BTreeMap::new();
    for record in [owner, workflows]
        .into_iter()
        .filter_map(serde_json::Value::as_array)
        .flatten()
    {
        if let Some(id) = record["id"].as_str() {
            records.insert(id, record.clone());
        }
    }
    let mut records: Vec<_> = records.into_values().collect();
    records.sort_by_key(|record| std::cmp::Reverse(record["created_at_ms"].as_u64().unwrap_or(0)));
    if let Some(limit) = limit {
        records.truncate(limit as usize);
    }
    serde_json::json!(records)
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

    #[test]
    fn native_job_alias_merge_preserves_both_registries_and_applies_one_limit() {
        let owner = serde_json::json!([{"id":"legacy","created_at_ms":1},{"id":"shared","created_at_ms":2}]);
        let workflow = serde_json::json!([{"id":"native","created_at_ms":3},{"id":"shared","created_at_ms":2,"workflow":true}]);
        let all = combined_job_list(&owner, &workflow, None);
        assert_eq!(all.as_array().unwrap().len(), 3);
        assert_eq!(all[0]["id"], "native");
        assert_eq!(all[1]["workflow"], true);
        assert_eq!(
            combined_job_list(&owner, &workflow, Some(1)),
            serde_json::json!([all[0]])
        );
        assert_eq!(
            combined_job_list(&owner, &workflow, Some(0)),
            serde_json::json!([])
        );
    }
}
