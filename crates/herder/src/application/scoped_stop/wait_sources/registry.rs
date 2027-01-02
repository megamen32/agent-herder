//! The live set of owner dependency sources, and the rules for growing it.
use super::{DependencySource, Result, SessionProof, cloud_wait_session, valid_id};
use crate::{auth::identity::ConnectionIdentity, domain::address::SessionRef};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

/// Plain facts of one owner source, read once at the edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceFacts {
    pub principal: String,
    pub instance: (String, String),
    pub gate: (u64, u64),
    pub anchor: (PathBuf, String),
}

/// Pure: the rules for owners sharing one process. One principal, distinct
/// instances, one gate per anchor, and at most `MAX_AUTOMATION_OWNERS` owners.
pub(in super::super) fn validate_source_set(facts: &[SourceFacts]) -> Result<()> {
    if facts.is_empty() || facts.len() > crate::application::scoped_stop::automation_driver::MAX_AUTOMATION_OWNERS {
        return Err("invalid_owner_count");
    }
    let principal = &facts[0].principal;
    let mut instances = std::collections::HashSet::new();
    let mut gates = BTreeMap::new();
    for fact in facts {
        if &fact.principal != principal || !instances.insert(&fact.instance) {
            return Err("ambiguous_owner_profile");
        }
        if let Some(existing) = gates.insert(fact.gate, &fact.anchor)
            && existing != &fact.anchor
        {
            return Err("ambiguous_authority_gate");
        }
    }
    Ok(())
}

/// The edge: reads the facts of each source (the gate identity is an OS query).
fn source_facts(sources: &[Arc<DependencySource>]) -> Result<Vec<SourceFacts>> {
    sources
        .iter()
        .map(|source| {
            Ok(SourceFacts {
                principal: source.principal.0.clone(),
                instance: (
                    source.instance.node.0.clone(),
                    source.instance.instance_id.clone(),
                ),
                gate: source.gate_identity()?,
                anchor: (
                    source.authority.db.clone(),
                    source.authority.generation.clone(),
                ),
            })
        })
        .collect()
}

/// The owners of one process, growable while it runs. A reader takes the list
/// it sees at call time; `add` swaps in a whole new list or keeps the old one.
#[derive(Default)]
pub struct DependencyRegistry {
    sources: RwLock<Option<Arc<Vec<Arc<DependencySource>>>>>,
}
impl DependencyRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn configure(
        &self,
        sources: Vec<Arc<DependencySource>>,
    ) -> std::result::Result<(), &'static str> {
        validate_source_set(&source_facts(&sources)?)?;
        let mut guard = self.write();
        if guard.is_some() {
            return Err("dependency_registry_already_configured");
        }
        *guard = Some(Arc::new(sources));
        Ok(())
    }
    /// Adds one owner to a configured registry. The whole resulting list gets the
    /// same validation as `configure`; on error the previous list stays in place.
    pub fn add(&self, source: Arc<DependencySource>) -> std::result::Result<(), &'static str> {
        let mut guard = self.write();
        let current = guard.as_ref().ok_or("dependency_registry_unavailable")?;
        let mut next: Vec<Arc<DependencySource>> = current.iter().cloned().collect();
        next.push(source);
        validate_source_set(&source_facts(&next)?)?;
        *guard = Some(Arc::new(next));
        Ok(())
    }
    /// Replaces the source of the same instance. The whole resulting list gets the same
    /// validation as `configure`; on error the previous list stays in place.
    pub fn replace(&self, source: Arc<DependencySource>) -> std::result::Result<(), &'static str> {
        self.replace_after(source, || Ok(()))
    }
    pub(crate) fn replace_after(&self, source: Arc<DependencySource>, admit: impl FnOnce() -> std::result::Result<(), &'static str>) -> std::result::Result<(), &'static str> {
        let mut guard = self.write();
        let current = guard.as_ref().ok_or("dependency_registry_unavailable")?;
        let same = |other: &DependencySource| {
            other.instance.node.0 == source.instance.node.0
                && other.instance.instance_id == source.instance.instance_id
        };
        let index = current
            .iter()
            .position(|other| same(other))
            .ok_or("dependency_registry_unavailable")?;
        let mut next: Vec<Arc<DependencySource>> = current.iter().cloned().collect();
        next[index] = source;
        validate_source_set(&source_facts(&next)?)?;
        admit()?;
        *guard = Some(Arc::new(next));
        Ok(())
    }
    fn read(&self) -> RwLockReadGuard<'_, Option<Arc<Vec<Arc<DependencySource>>>>> {
        // The list is replaced whole, so a poisoned lock still holds a usable value.
        self.sources.read().unwrap_or_else(|poison| poison.into_inner())
    }
    fn write(&self) -> RwLockWriteGuard<'_, Option<Arc<Vec<Arc<DependencySource>>>>> {
        self.sources.write().unwrap_or_else(|poison| poison.into_inner())
    }
    fn sources(&self) -> Result<Arc<Vec<Arc<DependencySource>>>> {
        self.read().clone().ok_or("dependency_registry_unavailable")
    }
    pub fn lists_local_projects(&self, host: &str, instance: &str) -> bool {
        self.sources().is_ok_and(|sources| sources.iter().any(|source| {
            source.instance.node.0 == host && source.instance.instance_id == instance
                && source.lists_local_projects
        }))
    }
    pub(in super::super) fn all_sources(&self) -> Result<Vec<Arc<DependencySource>>> {
        Ok(self.sources()?.to_vec())
    }
    pub(in super::super) fn by_session(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
    ) -> Result<Arc<DependencySource>> {
        let mut found = None;
        for source in self.sources()?.iter() {
            if source.maybe_address(identity, session)?.is_some() {
                if found.is_some() {
                    return Err("ambiguous_session");
                }
                found = Some(source.clone());
            }
        }
        found.ok_or("session_unavailable")
    }
    pub(in super::super) fn for_proof(
        &self,
        identity: &ConnectionIdentity,
        proof: &SessionProof,
        write: bool,
    ) -> Result<Arc<DependencySource>> {
        let source = if cloud_wait_session(&proof.session_ref).is_some() {
            let sources = self.sources()?;
            let source = sources
                .iter()
                .find(|source| source.instance == proof.owner.address().instance)
                .ok_or("session_unavailable")?;
            source.principal(identity)?;
            source.clone()
        } else {
            let source = self.by_session(identity, &SessionRef(proof.session_ref.clone()))?;
            source.grants(identity, &SessionRef(proof.session_ref.clone()), write)?;
            source
        };
        if source.instance != proof.owner.address().instance
            || source.harness != proof.owner.harness
            || source.authority_ref() != Ok(proof.authority_ref.clone())
        {
            return Err("session_binding_changed");
        }
        Ok(source)
    }
    /// Native name for a previously recorded work receipt, using the same
    /// read grant and unambiguous owner lookup as session observation.
    pub fn recorded_work_session(&self, identity: &ConnectionIdentity, session: &str) -> Option<(String, String)> {
        let session = SessionRef(session.into());
        let source = self.by_session(identity, &session).ok()?;
        let (address, _) = source.maybe_address(identity, &session).ok()??;
        Some((source.harness.clone(), address.native_session_id))
    }

    /// Canonical metadata only. In particular, active HumanStop does not conceal
    /// an authorized native mapping needed for read-only receipt reconciliation.
    pub fn resolve_native(
        &self,
        identity: &ConnectionIdentity,
        harness: &str,
        native: &str,
        node: Option<&str>,
    ) -> Result<Value> {
        if !valid_id(harness) || !valid_id(native) || node.is_some_and(|v| !valid_id(v)) {
            return Err("invalid_native_session");
        }
        let mut found = None;
        for source in self.sources()?.iter() {
            if source.harness != harness || node.is_some_and(|n| n != source.instance.node.0) {
                continue;
            }
            if let Some(value) = source.resolve_native(identity, native, node)? {
                if found.is_some() {
                    return Err("ambiguous_native_session");
                }
                found = Some(value);
            }
        }
        found.ok_or("native_session_not_registered")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(principal: &str, instance: &str, gate: u64, generation: &str) -> SourceFacts {
        SourceFacts {
            principal: principal.into(),
            instance: ("node".into(), instance.into()),
            gate: (1, gate),
            anchor: (PathBuf::from("/db"), generation.into()),
        }
    }

    #[test]
    fn source_set_rules_table() {
        let many: Vec<SourceFacts> = (0..65)
            .map(|i| fact("p", &format!("i{i}"), 9, "g"))
            .collect();
        let at_limit: Vec<SourceFacts> = many[..64].to_vec();
        let cases: Vec<(&str, Vec<SourceFacts>, Result<()>)> = vec![
            ("empty", vec![], Err("invalid_owner_count")),
            ("over the limit", many, Err("invalid_owner_count")),
            ("at the limit", at_limit, Ok(())),
            ("one owner", vec![fact("p", "a", 9, "g")], Ok(())),
            (
                "two instances, two gates",
                vec![fact("p", "a", 9, "g"), fact("p", "b", 10, "g")],
                Ok(()),
            ),
            (
                "another principal",
                vec![fact("p", "a", 9, "g"), fact("q", "b", 10, "g")],
                Err("ambiguous_owner_profile"),
            ),
            (
                "same instance twice",
                vec![fact("p", "a", 9, "g"), fact("p", "a", 10, "g")],
                Err("ambiguous_owner_profile"),
            ),
            (
                "one gate, one anchor",
                vec![fact("p", "a", 9, "g"), fact("p", "b", 9, "g")],
                Ok(()),
            ),
            (
                "one gate, two generations",
                vec![fact("p", "a", 9, "g"), fact("p", "b", 9, "h")],
                Err("ambiguous_authority_gate"),
            ),
        ];
        for (name, facts, want) in cases {
            assert_eq!(validate_source_set(&facts), want, "{name}");
        }
    }
}
