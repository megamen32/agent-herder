//! Explicit per-session RAG scope. The operator provides a dedicated manifest;
//! broad automatic enrollment is intentionally not supported.
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Component, Path},
};

#[derive(Default)]
pub struct IndexScope {
    allowed: BTreeMap<(String, String), String>,
    denied: Vec<String>,
}

impl IndexScope {
    pub fn configured() -> Result<Self, &'static str> {
        let path = env::var_os("AGENT_HERDER_RAG_SCOPE_FILE").ok_or("RAG scope required")?;
        let manifest = fs::read_to_string(path).map_err(|_| "RAG scope unavailable")?;
        Self::parse(&manifest)
    }
    fn valid_absolute(value: &str) -> bool {
        let path = Path::new(value);
        path.is_absolute()
            && path.components().any(|c| matches!(c, Component::Normal(_)))
            && !path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    }
    fn parse(manifest: &str) -> Result<Self, &'static str> {
        let mut scope = Self::default();
        for line in manifest.lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<_> = line.split('\t').collect();
            match fields.as_slice() {
                ["deny", project] if Self::valid_absolute(project) => {
                    scope.denied.push((*project).into())
                }
                ["allow", harness, source, project]
                    if matches!(*harness, "codex" | "zcode" | "opencode")
                        && !source.is_empty()
                        && (*harness != "codex" || Self::valid_absolute(source))
                        && Self::valid_absolute(project) =>
                {
                    if scope
                        .allowed
                        .insert(((*harness).into(), (*source).into()), (*project).into())
                        .is_some()
                    {
                        return Err("duplicate RAG scope source");
                    }
                }
                _ => return Err("invalid RAG scope manifest"),
            }
        }
        if scope.denied.is_empty() || scope.allowed.is_empty() {
            return Err("explicit RAG allowed sources and excluded roots required");
        }
        Ok(scope)
    }
    fn project(&self, harness: &str, source: &str) -> Result<&str, &'static str> {
        let expected = self
            .allowed
            .get(&(harness.to_owned(), source.to_owned()))
            .ok_or("RAG scope denied")?;
        if self
            .denied
            .iter()
            .any(|root| Path::new(expected).starts_with(root))
        {
            return Err("RAG scope denied");
        }
        Ok(expected)
    }
    pub fn verify_project(expected: &str, actual: &str) -> Result<(), &'static str> {
        if Self::valid_absolute(expected)
            && Self::valid_absolute(actual)
            && Path::new(expected) == Path::new(actual)
        {
            Ok(())
        } else {
            Err("RAG project scope mismatch")
        }
    }
    pub fn require(&self, harness: &str, source: &str, actual: &str) -> Result<(), &'static str> {
        Self::verify_project(self.project(harness, source)?, actual)
    }
    pub fn authorize_load<T, E: From<&'static str>>(
        &self,
        harness: &str,
        source: &str,
        load: impl FnOnce(&str) -> Result<T, E>,
    ) -> Result<T, E> {
        let project = self.project(harness, source).map_err(E::from)?;
        load(project)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    const ALLOW: &str = "deny\t/synthetic/restricted\nallow\tcodex\t/synthetic/allowed.jsonl\t/synthetic/approved\nallow\topencode\tallowed-session\t/synthetic/approved\n";
    #[test]
    fn unknown_sources_never_open_content() {
        let scope = IndexScope::parse(ALLOW).unwrap();
        let invoked = Cell::new(false);
        let result: Result<(), &'static str> =
            scope.authorize_load("codex", "/synthetic/unknown.jsonl", |_| {
                invoked.set(true);
                Ok(())
            });
        assert!(result.is_err());
        assert!(!invoked.get());
    }
    #[test]
    fn explicit_source_and_project_can_open() {
        let scope = IndexScope::parse(ALLOW).unwrap();
        assert_eq!(
            scope
                .authorize_load(
                    "codex",
                    "/synthetic/allowed.jsonl",
                    |p| Ok::<_, &'static str>(p.to_string())
                )
                .unwrap(),
            "/synthetic/approved"
        );
        assert!(scope
            .require("opencode", "allowed-session", "/synthetic/approved")
            .is_ok());
    }
    #[test]
    fn project_mismatch_relative_and_traversal_fail_closed() {
        let scope = IndexScope::parse(ALLOW).unwrap();
        for path in [
            "",
            "/synthetic/restricted",
            "/synthetic/approved/child",
            "/synthetic/approved/../restricted",
            "synthetic/approved",
        ] {
            assert!(scope.require("opencode", "allowed-session", path).is_err());
        }
    }
    #[test]
    fn deny_overrides_explicit_allow_and_prevents_loader() {
        let scope = IndexScope::parse("deny\t/synthetic/restricted\nallow\topencode\tblocked\t/synthetic/restricted/subproject\n").unwrap();
        let invoked = Cell::new(false);
        let result: Result<(), &'static str> = scope.authorize_load("opencode", "blocked", |_| {
            invoked.set(true);
            Ok(())
        });
        assert!(result.is_err());
        assert!(!invoked.get());
    }
    #[test]
    fn invalid_duplicate_or_missing_deny_manifest_rejected() {
        for input in ["", "allow\topencode\ta\t/synthetic/approved\n", "deny\t/synthetic/restricted\nallow\topencode\ta\t/synthetic/approved\nallow\topencode\ta\t/synthetic/other\n", "deny\t/synthetic/restricted\nallow\tcodex\t../secret\t/synthetic/approved\n", "deny\t/\n"] {
            assert!(IndexScope::parse(input).is_err(), "accepted malformed scope");
        }
    }
}
