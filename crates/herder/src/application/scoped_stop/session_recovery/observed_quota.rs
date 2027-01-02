//! Bounded, process-local display evidence from the existing recovery scanner.
//! Not a scheduler, grant, recovery receipt, or persisted source of authority.
use super::*;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::OnceLock};

const TTL_MS: u64 = 120_000;
const MAX_ROWS: usize = 1024;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct Key {
    database: PathBuf,
    generation: String,
    principal: PrincipalId,
    session: SessionRef,
    address: SessionAddress,
    scope: String,
}

impl Key {
    fn new(authority: &ScopedAuthority, principal: &PrincipalId, session: &SessionRef, address: &SessionAddress, scope: &str) -> Self {
        Self { database: authority.db.clone(), generation: authority.generation.clone(),
            principal: principal.clone(), session: session.clone(), address: address.clone(), scope: scope.into() }
    }
}

type Rows = HashMap<Key, u64>;
static OBSERVED: OnceLock<Mutex<Rows>> = OnceLock::new();

fn rows() -> &'static Mutex<Rows> { OBSERVED.get_or_init(|| Mutex::new(HashMap::new())) }
fn fresh(at: u64, now: u64) -> bool { now.checked_sub(at).is_some_and(|age| age < TTL_MS) }
fn prune(rows: &mut Rows, now: u64) { rows.retain(|_, at| fresh(*at, now)); }

pub(in crate::application::scoped_stop) fn clear(authority: &ScopedAuthority, principal: &PrincipalId, instance: &InstanceRef, session: &SessionRef) {
    if let Ok(mut cache) = rows().lock() {
        if let Some(now) = now_ms() { prune(&mut cache, now); }
        cache.retain(|key, _| !(key.database == authority.db && key.generation == authority.generation
            && &key.principal == principal && &key.session == session && &key.address.instance == instance));
    }
}

pub(super) fn clear_instance(authority: &ScopedAuthority, principal: &PrincipalId, instance: &InstanceRef) {
    if let Ok(mut cache) = rows().lock() {
        if let Some(now) = now_ms() { prune(&mut cache, now); }
        cache.retain(|key, _| !(key.database == authority.db && key.generation == authority.generation
            && &key.principal == principal && &key.address.instance == instance));
    }
}

pub(super) fn record(authority: &ScopedAuthority, principal: &PrincipalId, session: &SessionRef, address: &SessionAddress, scope: &str, boundary: &RecoveryBoundary, at: u64) {
    if boundary.failure != RecoveryFailure::Quota { return; }
    let Some(now) = now_ms().filter(|now| fresh(at, *now)) else { return; };
    if let Ok(mut cache) = rows().lock() {
        prune(&mut cache, now);
        if cache.len() >= MAX_ROWS && let Some(oldest) = cache.iter().min_by_key(|(_, at)| **at).map(|(key, _)| key.clone()) {
            cache.remove(&oldest);
        }
        cache.insert(Key::new(authority, principal, session, address, scope), at);
    }
}

/// The scanner owns this short-lived observation. It is not a grant or proof
/// of future action, and does not depend on how much history the page loaded.
pub(in crate::application::scoped_stop) fn project(authority: &ScopedAuthority, identity: &ConnectionIdentity, grants: &[Grant], session: &SessionRef, address: &SessionAddress, scope: &str) -> Option<Value> {
    let Caller::Principal(principal) = identity.caller() else { return None; };
    let now = now_ms()?;
    let key = Key::new(authority, &principal.id, session, address, scope);
    let at = {
        let mut cache = rows().lock().ok()?;
        prune(&mut cache, now);
        *cache.get(&key)?
    };
    let (current, current_scope) = authority.resolve_session_read(identity, grants, session, &address.instance).ok()?;
    if current != *address || current_scope != scope || authority.human_stop_held(identity, grants, session, &address.instance).ok()? { return None; }
    // A scan may have superseded the observation during the authority read.
    if !fresh(at, now_ms()?) || rows().lock().ok()?.get(&key) != Some(&at) { return None; }
    Some(json!({"state":"waiting_for_quota","observedAtMs":at}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observation_expires_at_two_minutes_and_rejects_clock_reversal() {
        assert!(fresh(1000, 120999));
        assert!(!fresh(1000, 121000));
        assert!(!fresh(1000, 999));
    }
    #[test]
    fn cache_key_separates_authority_principal_host_instance_session_and_scope() {
        use crate::domain::address::NodeRef;
        let key = Key {
            database: "/fixture/db".into(), generation: "g".into(), principal: PrincipalId("p".into()),
            session: SessionRef("s".into()), scope: "scope".into(),
            address: SessionAddress { instance: InstanceRef { node: NodeRef("h".into()), instance_id: "i".into() },
                native_session_id: "native".into() },
        };
        let mut cache = HashMap::from([(key.clone(), 1000)]);
        let mut foreign = key.clone(); foreign.principal = PrincipalId("foreign".into());
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.address.instance.node = NodeRef("other".into());
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.address.instance.instance_id = "other".into();
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.session = SessionRef("other".into());
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.scope = "new".into();
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.generation = "new".into();
        assert!(!cache.contains_key(&foreign));
        assert!(cache.contains_key(&key));
        prune(&mut cache, 121000);
        assert!(cache.is_empty());
    }

    #[test]
    fn missing_grant_cannot_read_projection() {
        use crate::{auth::identity::VerifiedPrincipal, domain::address::NodeRef};
        let authority = ScopedAuthority { db:"/nonexistent/quota-fixture.db".into(), gate:"/nonexistent/quota-fixture.gate".into(),
            generation:"g".into(), migration_epoch:None, owner_harness:None, caller_session:None,account_limits:None };
        let principal = PrincipalId("p".into());
        let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id:principal.clone() }), None);
        let address = SessionAddress { instance: InstanceRef { node:NodeRef("h".into()),instance_id:"i".into() },native_session_id:"n".into() };
        let session = SessionRef("s".into());
        let key = Key::new(&authority,&principal,&session,&address,"scope");
        rows().lock().unwrap().insert(key.clone(), now_ms().unwrap());
        assert!(project(&authority,&identity,&[],&session,&address,"scope").is_none());
        rows().lock().unwrap().remove(&key);
    }

}
