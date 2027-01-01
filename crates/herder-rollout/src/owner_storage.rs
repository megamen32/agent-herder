//! Advisory check: a successful rollout must not quietly leave its owner state in a cache.
use serde_json::Value;
use std::path::{Component, Path};

fn is_build_storage(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(component, Component::Normal(name) if name == "builds" || name == "ci-runs")
    })
}

pub fn warn(profile_path: &Path, profile: &Value) {
    let owner = profile["owner"]["instance"].as_str().unwrap_or("(unnamed)");
    let authority = ["database", "gate"]
        .into_iter()
        .filter_map(|field| profile[field].as_str().map(Path::new));
    // Check both the logical path (the cleanup may remove the link) and its
    // target (as with ~/herder-artifacts/ci-runs -> /srv/storage/builds/...).
    for path in authority.chain(std::iter::once(profile_path)) {
        let resolved = path.canonicalize().ok();
        let risky = resolved.as_deref().filter(|target| is_build_storage(target))
            .or_else(|| is_build_storage(path).then_some(path));
        if let Some(risky) = risky {
            crate::steps::say(&format!(
                "warning: owner {owner} uses build/CI storage: {} (profile {}); preserve it during cleanup and move it on a regular rollout",
                risky.display(), profile_path.display()
            ));
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_build_or_ci_components_match() {
        for path in ["/srv/storage/builds/herder/a/state.db", "/var/tmp/ci-runs/a/state.db"] {
            assert!(is_build_storage(Path::new(path)));
        }
        for path in ["/srv/storage/builds-archive/a", "/home/ci-runs-old/a", "/home/installed/a"] {
            assert!(!is_build_storage(Path::new(path)));
        }
    }
}
