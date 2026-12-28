//! Taking what a running command changes (`lease_command`): at once or not at
//! all. The command runs in any case, so it never waits in a queue.

use super::{advice, apply::apply_importing, queue::acquire_op};
use crate::domain::lease_holder::HolderInfo;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

/// Longer than most commands; whoever runs one gives the lease back at its end.
const TTL: u64 = 900;

/// What `holder` has now, and what somebody else has. The command itself is
/// written nowhere: it may hold a secret.
pub fn mark(dir: &Path, resources: &[String], holder: &str, (host, folder): (&str, &str), ttl: Option<u64>, now: Duration) -> Value {
    let info = HolderInfo { purpose: Some(format!("a command in {folder}")), host: Some(host.into()), ..HolderInfo::default() };
    let (mut taken, mut warnings) = (Vec::new(), Vec::new());
    for resource in resources {
        let op = acquire_op(holder, Some(ttl.unwrap_or(TTL)), Some(&info), None, now);
        let granted = |answer: &mut Value| answer["status"] == "granted";
        let answer = apply_importing(dir, resource, op, now.as_secs(), None, granted, false);
        if answer["status"] == "granted" {
            taken.push(json!({"resource_ref": resource, "queue_id": answer["queue_id"]}));
        } else {
            warnings.extend(advice(resource, &answer));
        }
    }
    json!({"taken": taken, "warnings": warnings})
}

#[cfg(test)]
mod tests {
    use super::super::{Operation, apply, peek};
    use super::*;

    #[test]
    fn the_second_command_is_warned_and_not_queued() {
        let dir = tempfile::tempdir().unwrap();
        let both = ["service:a/x".to_owned(), "service:a/y".to_owned()];
        let run = |who: &str, resources: &[String]| mark(dir.path(), resources, who, ("a", "/wt/1"), None, Duration::from_secs(100));
        let first = run("one", &both[..1]);
        assert_eq!((first["taken"][0]["resource_ref"].as_str(), first["warnings"].as_array().unwrap().len()), (Some("service:a/x"), 0));
        let second = run("two", &both);
        assert_eq!(second["taken"][0]["resource_ref"], "service:a/y");
        assert!(second["warnings"][0].as_str().unwrap().contains("service:a/x is taken by one"), "{second}");
        assert_eq!(peek(dir.path(), "service:a/x", 101).unwrap()["queue"], json!([]), "nobody is woken for it later");
        let id = first["taken"][0]["queue_id"].as_str().unwrap().to_owned();
        apply(dir.path(), "service:a/x", Operation::ReleaseExact("one".into(), id), 102);
        assert_eq!(run("two", &both[..1])["taken"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn unusable_leases_give_no_warning_and_no_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(mark(&file, &["r".into()], "one", ("a", "/"), None, Duration::from_secs(1)), json!({"taken":[],"warnings":[]}));
    }
}
