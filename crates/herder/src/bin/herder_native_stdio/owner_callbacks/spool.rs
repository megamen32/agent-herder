use std::sync::Arc;
use super::*;

/// Cloud-completion enrollments the local TypeScript daemon spooled on this
/// host. Ingesting them here keeps callback registration free of any network
/// hop (GPTAdmin is not on the path); the owner identity, policy and authority
/// gate are the same ones a remote `session register` call would use.
pub(super) const SPOOL_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

pub(super) fn spool_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(|home| {
        std::path::PathBuf::from(home).join(".local/state/agent-herder/cloud-completion-spool")
    })
}

#[derive(Debug, PartialEq)]
pub(super) enum SpoolEntry {
    Drop(&'static str),
    Register {
        instance_ref: String,
        arguments: Value,
    },
}

pub(super) fn spool_entry(raw: &[u8], now_ms: u64) -> SpoolEntry {
    let Ok(Value::Object(mut value)) = serde_json::from_slice::<Value>(raw) else {
        return SpoolEntry::Drop("invalid_json");
    };
    let created = value
        .remove("created_at_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if created == 0 || now_ms.saturating_sub(created) > SPOOL_MAX_AGE_MS {
        return SpoolEntry::Drop("expired");
    }
    if value.get("action").and_then(Value::as_str) != Some("register")
        || value
            .get("native_session_id")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || value
            .get("request_key")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        || value.get("cloud_completion").is_none()
    {
        return SpoolEntry::Drop("invalid_entry");
    }
    let Some(instance_ref) = value
        .get("instance_ref")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return SpoolEntry::Drop("invalid_entry");
    };
    value.remove("action");
    SpoolEntry::Register {
        instance_ref,
        arguments: Value::Object(value),
    }
}

pub(super) async fn ingest_spool(owners: &[Arc<BoundOwner>]) {
    let Some(dir) = spool_dir() else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let (instance_ref, arguments) = match spool_entry(&raw, now()) {
            SpoolEntry::Drop(reason) => {
                herder::application::log_queue::line(format!(
                    "cloud completion spool dropped {}: {reason}",
                    path.display()
                ));
                let _ = std::fs::remove_file(&path);
                continue;
            }
            SpoolEntry::Register {
                instance_ref,
                arguments,
            } => (instance_ref, arguments),
        };
        // Another owner process on this host may own that instance.
        let Some(owner) = owners
            .iter()
            .find(|o| o.instance.instance_id == instance_ref)
        else {
            continue;
        };
        let request = match herder::mcp::catalog::dispatch("session_register", arguments) {
            Ok(request) => request,
            Err(error) => {
                herder::application::log_queue::line(format!(
                    "cloud completion spool dropped {}: {error:?}",
                    path.display()
                ));
                let _ = std::fs::remove_file(&path);
                continue;
            }
        };
        let result = owner.server.panel_call(request).await;
        let enrolled = result.as_ref().is_some_and(|r| {
            r.is_error != Some(true)
                && r.structured_content
                    .as_ref()
                    .and_then(|v| v.get("cloud_completion_enrolled"))
                    .and_then(Value::as_bool)
                    == Some(true)
        });
        if enrolled {
            let _ = std::fs::remove_file(&path);
        } else {
            let detail = result
                .and_then(|r| r.structured_content)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unsupported".into());
            herder::application::log_queue::line(format!(
                "cloud completion spool enrollment pending {}: {}",
                path.display(),
                detail.chars().take(300).collect::<String>()
            ));
        }
    }
}
