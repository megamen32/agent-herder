use crate::application::automation_jobs::JobRecord;
use serde_json::Value;

#[derive(Clone, Copy)]
pub(super) struct DefaultReceiptKeys<'a> {
    pub(super) request: &'a str,
    pub(super) normalized: &'a str,
    pub(super) previous_raw: &'a str,
    pub(super) legacy_raw: &'a str,
    pub(super) previous_normalized: &'a str,
    pub(super) legacy_normalized: &'a str,
}

pub(super) fn select_default_receipt<'a>(
    records: &'a [JobRecord],
    keys: DefaultReceiptKeys<'_>,
    definition_revision: u64,
    lifetime: Option<u64>,
    allow_normalized: bool,
) -> Option<&'a JobRecord> {
    let find_current = |key: &str| {
        records.iter().find(|job| {
            job.kind == "workflow"
                && job.request_key == key
                && is_in_definition_lifetime(job, lifetime)
        })
    };
    let find_legacy_manual = |key: &str| {
        records.iter().find(|job| {
            job.kind == "workflow"
                && job.request_key == key
                && is_legacy_manual_receipt(job, definition_revision, lifetime)
        })
    };

    find_current(keys.request)
        .or_else(|| find_legacy_manual(keys.previous_raw))
        .or_else(|| find_legacy_manual(keys.legacy_raw))
        .or_else(|| {
            allow_normalized
                .then(|| find_current(keys.normalized))
                .flatten()
        })
        .or_else(|| {
            allow_normalized
                .then(|| find_legacy_manual(keys.previous_normalized))
                .flatten()
        })
        .or_else(|| {
            allow_normalized
                .then(|| find_legacy_manual(keys.legacy_normalized))
                .flatten()
        })
}

fn is_in_definition_lifetime(job: &JobRecord, lifetime: Option<u64>) -> bool {
    lifetime.is_none_or(|deleted| {
        job.metadata.as_ref().is_some_and(|metadata| {
            metadata["definition_lifetime"].as_u64() == Some(deleted)
                || metadata["definition_revision"]
                    .as_u64()
                    .is_some_and(|revision| revision > deleted)
        })
    })
}

fn is_legacy_manual_receipt(
    job: &JobRecord,
    definition_revision: u64,
    lifetime: Option<u64>,
) -> bool {
    is_in_definition_lifetime(job, lifetime)
        && job.kind == "workflow"
        && !job
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata["cron_automation_revision"].is_u64())
        && job
            .metadata
            .as_ref()
            .and_then(|metadata| metadata["definition_revision"].as_u64())
            .unwrap_or(0)
            == definition_revision
}

pub(super) fn request_key_conflicts(
    existing: Option<&Value>,
    requested: &Value,
    definition_revision: u64,
    lifetime: Option<u64>,
) -> bool {
    let Some(existing) = existing else {
        return true;
    };
    let existing_cpu = existing
        .get("requested_cpu_limit_ms")
        .or_else(|| existing.get("cpu_limit_ms"));
    !metadata_values_equal(existing.get("args"), requested.get("args"))
        || !metadata_values_equal(existing_cpu, requested.get("requested_cpu_limit_ms"))
        || !metadata_values_equal(existing.get("leader"), requested.get("leader"))
        || existing
            .get("definition_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            != definition_revision
        || existing.get("definition_lifetime").and_then(Value::as_u64) != lifetime
}

fn metadata_values_equal(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) | (None, Some(Value::Null)) | (Some(Value::Null), None) => true,
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::automation_jobs::JobState;
    use serde_json::json;

    fn record(id: &str, request_key: &str, metadata: Value) -> JobRecord {
        JobRecord {
            id: id.into(),
            kind: "workflow".into(),
            request_key: request_key.into(),
            state: JobState::Queued,
            created_at_ms: 0,
            updated_at_ms: 0,
            owner_session_id: None,
            progress: 0,
            status_message: None,
            result: None,
            metadata: Some(metadata),
            error: None,
        }
    }

    fn legacy_metadata(revision: Option<u64>, lifetime: Option<u64>, is_cron: bool) -> Value {
        let mut metadata = json!({});
        if let Some(revision) = revision {
            metadata["definition_revision"] = json!(revision);
        }
        if let Some(lifetime) = lifetime {
            metadata["definition_lifetime"] = json!(lifetime);
        }
        if is_cron {
            metadata["cron_automation_revision"] = json!(1);
        }
        metadata
    }

    #[test]
    fn default_receipt_selection_is_revision_and_lifetime_aware() {
        let keys = DefaultReceiptKeys {
            request: "sample:revision:4:default:raw",
            normalized: "sample:revision:4:default:normalized",
            previous_raw: "sample:default:raw",
            legacy_raw: "sample:raw",
            previous_normalized: "sample:default:normalized",
            legacy_normalized: "sample:normalized",
        };
        let cases = vec![
            (
                "revisioned request key",
                vec![record(
                    "revisioned",
                    keys.request,
                    legacy_metadata(Some(4), None, false),
                )],
                4,
                None,
                false,
                Some("revisioned"),
            ),
            (
                "pre-revision default raw key",
                vec![record(
                    "previous-raw",
                    keys.previous_raw,
                    legacy_metadata(Some(4), None, false),
                )],
                4,
                None,
                false,
                Some("previous-raw"),
            ),
            (
                "older legacy raw key",
                vec![record(
                    "legacy-raw",
                    keys.legacy_raw,
                    legacy_metadata(Some(4), None, false),
                )],
                4,
                None,
                false,
                Some("legacy-raw"),
            ),
            (
                "pre-revision normalized key",
                vec![record(
                    "previous-normalized",
                    keys.previous_normalized,
                    legacy_metadata(Some(4), None, false),
                )],
                4,
                None,
                true,
                Some("previous-normalized"),
            ),
            (
                "older legacy normalized key",
                vec![record(
                    "legacy-normalized",
                    keys.legacy_normalized,
                    legacy_metadata(Some(4), None, false),
                )],
                4,
                None,
                true,
                Some("legacy-normalized"),
            ),
            (
                "revisioned normalized key has priority",
                vec![
                    record(
                        "old",
                        keys.previous_normalized,
                        legacy_metadata(Some(4), None, false),
                    ),
                    record(
                        "new",
                        keys.normalized,
                        legacy_metadata(Some(4), None, false),
                    ),
                ],
                4,
                None,
                true,
                Some("new"),
            ),
            (
                "old definition revision is not replayed",
                vec![record(
                    "old-revision",
                    keys.previous_raw,
                    legacy_metadata(Some(3), None, false),
                )],
                4,
                None,
                false,
                None,
            ),
            (
                "missing legacy revision means revision zero",
                vec![record(
                    "revision-zero",
                    keys.previous_raw,
                    legacy_metadata(None, None, false),
                )],
                0,
                None,
                false,
                Some("revision-zero"),
            ),
            (
                "matching lifetime is retained",
                vec![record(
                    "same-lifetime",
                    keys.previous_raw,
                    legacy_metadata(Some(4), Some(10), false),
                )],
                4,
                Some(10),
                false,
                Some("same-lifetime"),
            ),
            (
                "older deleted lifetime is not replayed",
                vec![record(
                    "old-lifetime",
                    keys.previous_raw,
                    legacy_metadata(Some(4), Some(9), false),
                )],
                4,
                Some(10),
                false,
                None,
            ),
            (
                "cron receipt is not a manual receipt",
                vec![record(
                    "cron",
                    keys.previous_raw,
                    legacy_metadata(Some(4), None, true),
                )],
                4,
                None,
                false,
                None,
            ),
            (
                "normalized keys are not used with cpu or leader",
                vec![record(
                    "normalized",
                    keys.previous_normalized,
                    legacy_metadata(Some(4), None, false),
                )],
                4,
                None,
                false,
                None,
            ),
        ];

        for (name, records, revision, lifetime, allow_normalized, expected_id) in cases {
            let selected =
                select_default_receipt(&records, keys, revision, lifetime, allow_normalized)
                    .map(|job| job.id.as_str());
            assert_eq!(selected, expected_id, "{name}");
        }
    }

    #[test]
    fn explicit_request_key_conflicts_are_purely_decided() {
        let requested = json!({
            "args": {"value": 1},
            "requested_cpu_limit_ms": null,
            "cpu_limit_ms": null,
            "leader": {"session_ref": "s1"},
            "definition_revision": 4,
            "definition_lifetime": null,
        });
        let cases = vec![
            ("matching receipt", Some(requested.clone()), 4, None, false),
            (
                "legacy cpu field fallback",
                Some(json!({
                    "args": {"value": 1},
                    "cpu_limit_ms": null,
                    "leader": {"session_ref": "s1"},
                    "definition_revision": 4,
                    "definition_lifetime": null,
                })),
                4,
                None,
                false,
            ),
            (
                "different arguments",
                Some(json!({
                    "args": {"value": 2},
                    "requested_cpu_limit_ms": null,
                    "leader": {"session_ref": "s1"},
                    "definition_revision": 4,
                    "definition_lifetime": null,
                })),
                4,
                None,
                true,
            ),
            (
                "different cpu limit",
                Some(json!({
                    "args": {"value": 1},
                    "requested_cpu_limit_ms": 100,
                    "leader": {"session_ref": "s1"},
                    "definition_revision": 4,
                    "definition_lifetime": null,
                })),
                4,
                None,
                true,
            ),
            (
                "different leader",
                Some(json!({
                    "args": {"value": 1},
                    "requested_cpu_limit_ms": null,
                    "leader": {"session_ref": "s2"},
                    "definition_revision": 4,
                    "definition_lifetime": null,
                })),
                4,
                None,
                true,
            ),
            (
                "different definition revision",
                Some(json!({
                    "args": {"value": 1},
                    "requested_cpu_limit_ms": null,
                    "leader": {"session_ref": "s1"},
                    "definition_revision": 3,
                    "definition_lifetime": null,
                })),
                4,
                None,
                true,
            ),
            (
                "different definition lifetime",
                Some(json!({
                    "args": {"value": 1},
                    "requested_cpu_limit_ms": null,
                    "leader": {"session_ref": "s1"},
                    "definition_revision": 4,
                    "definition_lifetime": 10,
                })),
                4,
                None,
                true,
            ),
            ("missing receipt metadata", None, 4, None, true),
        ];

        for (name, existing, revision, lifetime, expected_conflict) in cases {
            assert_eq!(
                request_key_conflicts(existing.as_ref(), &requested, revision, lifetime),
                expected_conflict,
                "{name}",
            );
        }
    }
}
