//! Canonical word-search candidates and exact current registration proof.
use super::{Record,DiscoveredSource,supports_semantic,excluded,paths,valid_id,discovered,corpus};
use crate::{
    application::{scoped_stop::registration,target::SessionRegistry},
    domain::address::{InstanceRef,NodeRef,SessionAddress,SessionRef},
    local_owner::scoped_profile,
    search::index::canonical_session_ref,
};
use rusqlite::{Connection,params};
use std::{collections::BTreeSet,path::{Path,PathBuf}};

pub(in super::super) const EXCLUDED:&str="project is in an excluded folder";
pub(in super::super) const AMBIGUOUS:&str="native session ID registered more than once";
pub(in super::super) const INVALID_ID:&str="native session ID unusable";
pub(in super::super) const UNSUPPORTED:&str="harness not supported by the semantic index";

/// Bounded newest-first registry view for listing and date-history sampling.
pub fn registered_candidates(db:&Connection,principal:&str,instance:&InstanceRef,generation:&str,limit:usize)
    ->rusqlite::Result<(Vec<(SessionRef,String)>,bool)>
{
    let bound=i64::try_from(limit.checked_add(1).ok_or(rusqlite::Error::InvalidQuery)?).map_err(|_|rusqlite::Error::InvalidQuery)?;
    let mut stmt=db.prepare("SELECT b.session_ref,b.native_session_id FROM session_bindings b JOIN lineage l ON l.session_ref=b.session_ref JOIN humanstop_sessions h ON h.session_ref=b.session_ref WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4 ORDER BY b.rowid DESC LIMIT ?5")?;
    let mut rows=stmt.query_map(params![principal,instance.node.0,instance.instance_id,generation,bound],|r|Ok((SessionRef(r.get(0)?),r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated=rows.len()>limit;
    rows.truncate(limit);
    Ok((rows,truncated))
}

/// Harnesses without explicit-owner enrollment: the lexical ListingProofs
/// member verdict is their exact grant predicate, including
/// contradictory/hidden/enrolled registrations.
pub fn registered_visible(db:&Connection,principal:&str,instance:&InstanceRef,generation:&str,harness:&str,limit:usize)
    ->Result<(Vec<(SessionRef,SessionAddress)>,bool),&'static str>
{
    if !supports_semantic(harness) { return Err("RAG scope denied"); }
    let (candidates,truncated)=registered_candidates(db,principal,instance,generation,limit).map_err(|_|"scope_unavailable")?;
    let proofs=registration::ListingProofs::load(db,principal,instance,generation,harness).map_err(|_|"scope_unavailable")?;
    let mut visible=Vec::new();
    for (session,native) in candidates {
        if proofs.member(&session).map_err(|_|"scope_unavailable")? {
            visible.push((session,SessionAddress{instance:instance.clone(),native_session_id:native}));
        }
    }
    Ok((visible,truncated))
}

/// This reads only registration workspace metadata for a previously proved
/// member. An undeclared workspace is not excluded.
pub(super) fn workspace_allowed(db:&Connection,session:&SessionRef,denied:&[PathBuf])->Result<bool,&'static str>{
    if denied.is_empty() { return Ok(true); }
    let state=registration::read_workspace(db,session).map_err(|_|"scope_unavailable")?;
    Ok(allowed_workspace_project(state.workspace.as_ref(),denied).is_some())
}

fn allowed_workspace_project(workspace:Option<&registration::WorkspaceDeclaration>,denied:&[PathBuf])->Option<PathBuf>{
    match workspace {
        None=>Some(PathBuf::new()),
        Some(workspace)=>registration::canonical_nested_workspace_path(&workspace.path)
            .map(PathBuf::from).filter(|path| !excluded(denied,path,path)),
    }
}

// A private observation carried only through one bounded SELECT-only
// transaction, not a grant or a cache across resolver calls. With no
// exclusions, keep the original later workspace read (and its errors).
enum BoundedWorkspace<'a> {
    Deferred,
    Observed { db:&'a Connection, session:SessionRef, project:PathBuf },
}

fn bounded_workspace<'a>(db:&'a Connection,session:&SessionRef,denied:&[PathBuf])->Result<Option<BoundedWorkspace<'a>>,&'static str>{
    if denied.is_empty() { return Ok(Some(BoundedWorkspace::Deferred)); }
    if db.is_autocommit() { return Err("scope_unavailable"); }
    let state=registration::read_workspace(db,session).map_err(|_|"scope_unavailable")?;
    Ok(allowed_workspace_project(state.workspace.as_ref(),denied).map(|project|
        BoundedWorkspace::Observed{db,session:session.clone(),project}))
}

impl BoundedWorkspace<'_> {
    fn project(self,db:&Connection,session:&SessionRef)->Result<PathBuf,&'static str>{
        match self {
            Self::Deferred=>workspace_project(db,session),
            Self::Observed{db:observed,session:registered,project}
                if std::ptr::eq(db,observed) && !db.is_autocommit() && &registered==session=>Ok(project),
            Self::Observed{..}=>Err("RAG scope changed"),
        }
    }
}

/// The project a session is filed under: its declared registration workspace,
/// or empty when none was declared.
pub(super) fn workspace_project(db:&Connection,session:&SessionRef)->Result<PathBuf,&'static str>{
    let state=registration::read_workspace(db,session).map_err(|_|"scope_unavailable")?;
    Ok(state.workspace.and_then(|workspace|registration::canonical_nested_workspace_path(&workspace.path))
        .map(PathBuf::from).unwrap_or_default())
}

fn opened(path:&Path,denied:&[PathBuf])->Result<scoped_profile::OpenedOwner,&'static str>{
    if excluded(denied,path,path) { return Err("RAG scope denied"); }
    let _profile=paths::private_file(path)?;
    scoped_profile::open_read_owner(path).map_err(|_|"RAG owner authority unavailable")
}
fn instance(owner:&scoped_profile::OpenedOwner)->InstanceRef {
    InstanceRef{node:NodeRef(owner.owner.node.clone()),instance_id:owner.owner.instance.clone()}
}

/// What one sweep learned about one owner's registered sessions. Refusals
/// carry their reason; nothing is dropped silently.
#[derive(Default)]
pub(in super::super) struct Discovery {
    pub(in super::super) sources:Vec<DiscoveredSource>,
    pub(in super::super) refused:Vec<&'static str>,
    /// More candidates exist beyond the bounded registry snapshot.
    pub(in super::super) truncated:bool,
}

/// One current bounded registration snapshot per owner, read in one
/// transaction together with the word index revisions. Only changed sources
/// later acquire a full SourcePermit; these observations grant no content or
/// effect authority. No message text is read here.
pub(super) fn discovered_sources(path:&Path,denied:&[PathBuf])->Result<Discovery,&'static str>{
    let owner=opened(path,denied)?;
    let harness=&owner.owner.kind;
    if !supports_semantic(harness) { return Err(UNSUPPORTED); }
    if !super::super::indexing::enabled(harness) { return Ok(Discovery::default()); }
    let store=owner.authority.read_snapshot().map_err(|_|"scope_unavailable")?;
    let db=store.connection();
    db.execute_batch("BEGIN").map_err(|_|"scope_unavailable")?;
    corpus::schema_ready(db)?;
    let instance = instance(&owner);
    let principal = &owner.owner.principal;
    let generation = &owner.generation;
    let proofs = registration::ListingProofs::load(db, principal, &instance, generation, harness)
        .map_err(|_| "scope_unavailable")?;
    let mut found = Discovery::default();
    let mut seen = BTreeSet::new();
    let mut rejected = BTreeSet::new();
    let mut selected = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    db.progress_handler(1_000, Some(move || std::time::Instant::now() >= deadline))
        .map_err(|_| "scope_unavailable")?;
    let walked = super::walk_registration_candidates(
        db, principal, &instance, generation,
        || std::time::Instant::now() >= deadline,
        |session, native, _| {
            if !proofs.member(&session).map_err(|_| "scope_unavailable")? {
                return Ok(());
            }
            if !valid_id(native) {
                found.refused.push(INVALID_ID);
                return Ok(());
            }
            if !workspace_allowed(db, &session, denied)? {
                found.refused.push(EXCLUDED);
                return Ok(());
            }
            let address = SessionAddress {
                instance: instance.clone(),
                native_session_id: native.to_owned(),
            };
            if !seen.insert(native.to_owned())
                || store.resolve(&session).map_err(|_| "scope_unavailable")?.as_ref() != Some(&address)
            {
                rejected.insert(native.to_owned());
                found.refused.push(AMBIGUOUS);
                return Ok(());
            }
            selected.push((session, address));
            Ok(())
        },
    );
    db.progress_handler(0, None::<fn() -> bool>).map_err(|_| "scope_unavailable")?;
    found.truncated = walked?;
    for (session,address) in selected {
        if rejected.contains(&address.native_session_id) { found.refused.push(AMBIGUOUS); continue; }
        let key=canonical_session_ref(&address).map_err(|_|"scope_unavailable")?;
        let Some((revision, partial))=corpus::revision(db,&key)? else { found.refused.push(corpus::NO_TEXT); continue; };
        let project=workspace_project(db,&session)?;
        let record=Record{harness:harness.clone(),source:address.native_session_id.clone(),project,owner_profile:path.into(),
            principal:owner.owner.principal.clone(),address,session_ref:session};
        found.sources.push(discovered(record,&owner.generation,&revision,partial)?);
    }
    Ok(found)
}

/// The protected launcher identity still names the same owner.
pub(super) fn owner_matches(expected:&super::SemanticOwner<'_>,address:&SessionAddress,denied:&[PathBuf])->Result<(),&'static str>{
    let path=expected.profile.ok_or("RAG current project unavailable")?;
    let owner=opened(path,denied)?;
    opened_matches(&owner,expected,address)
}

fn opened_matches(owner:&scoped_profile::OpenedOwner,expected:&super::SemanticOwner<'_>,address:&SessionAddress)->Result<(),&'static str>{
    if owner.owner.principal!=expected.principal || owner.owner.kind!=expected.harness
        || owner.generation!=expected.generation || instance(owner)!=address.instance
        || owner.database!=expected.db || owner.gate!=expected.gate
    {
        return Err("RAG owner authority changed");
    }
    Ok(())
}

// Shared private validation, before selecting any exact binding.
fn check_request(owner:&scoped_profile::OpenedOwner,harness:&str,source:&str)->Result<(),&'static str>{
    if !supports_semantic(harness) || owner.owner.kind!=harness || !super::super::indexing::enabled(harness) || !valid_id(source) {
        return Err("RAG scope denied");
    }
    Ok(())
}

fn read_owner_store(owner:&scoped_profile::OpenedOwner)->Result<crate::store::Writer,&'static str>{
    owner.authority.read_snapshot().map_err(|_|"scope_unavailable")
}

fn check_resolved_binding(resolved:Option<&SessionAddress>,address:&SessionAddress)->Result<(),&'static str>{
    if resolved!=Some(address) { return Err("RAG source identity mismatch"); }
    Ok(())
}

fn verify_binding(store:&impl SessionRegistry,session:&SessionRef,address:&SessionAddress)->Result<(),&'static str>{
    let resolved=store.resolve(session).map_err(|_|"scope_unavailable")?;
    check_resolved_binding(resolved.as_ref(),address)
}

fn exact_registered_candidate<'a>(
    db: &'a Connection, store: &impl SessionRegistry, principal: &str,
    instance: &InstanceRef, generation: &str, harness: &str, source: &str, denied: &[PathBuf],
) -> Result<(SessionRef, SessionAddress, BoundedWorkspace<'a>), &'static str> {
    use super::metadata_paging::exact::exact_candidate;
    let session = exact_candidate(db, principal, instance, generation, source)?
        .ok_or("RAG scope denied")?;
    let proofs = registration::ListingProofs::load(db, principal, instance, generation, harness)
        .map_err(|_| "scope_unavailable")?;
    if !proofs.member(&session).map_err(|_| "scope_unavailable")? {
        return Err("RAG scope denied");
    }
    let workspace = bounded_workspace(db, &session, denied)?.ok_or("RAG scope denied")?;
    let address = SessionAddress {
        instance: instance.clone(),
        native_session_id: source.to_owned(),
    };
    verify_binding(store, &session, &address)?;
    Ok((session, address, workspace))
}

struct CurrentRevision {
    key:String,
    revision:String,
    #[allow(dead_code)] // currently consumed only by the isolated exact test path
    partial:bool,
    project:PathBuf,
}

#[cfg(test)]
fn current_revision(db:&Connection,session:&SessionRef,address:&SessionAddress)->Result<CurrentRevision,&'static str>{
    current_revision_with_workspace(db,session,address,BoundedWorkspace::Deferred)
}

fn current_revision_with_workspace(db:&Connection,session:&SessionRef,address:&SessionAddress,workspace:BoundedWorkspace<'_>)->Result<CurrentRevision,&'static str>{
    corpus::schema_ready(db)?;
    let key=canonical_session_ref(address).map_err(|_|"scope_unavailable")?;
    let (revision,partial)=corpus::revision(db,&key)?.ok_or(corpus::NO_TEXT)?;
    let project=workspace.project(db,session)?;
    Ok(CurrentRevision{key,revision,partial,project})
}

// The prepared-witness variant is test-only. Both paths use a fresh protected store.
enum ResolverStrategy<'a> {
    Current { denied:&'a [PathBuf] },
    #[cfg(test)]
    Exact {
        denied:&'a [PathBuf],
        expected:&'a super::SemanticOwner<'a>,
        pending:&'a super::metadata_paging::exact::PendingRegistrationCandidate,
    },
}

impl ResolverStrategy<'_> {
    fn denied(&self)->&[PathBuf] {
        match self {
            Self::Current{denied}=>denied,
            #[cfg(test)]
            Self::Exact{denied,..}=>denied,
        }
    }
}

#[cfg(test)]
fn read_selected<T>(db:&Connection,session_ref:SessionRef,address:SessionAddress,expected_project:Option<&Path>,
    with:impl FnOnce(&Connection,&str)->Result<T,&'static str>)->Result<(SessionRef,SessionAddress,CurrentRevision,T),&'static str>{
    read_selected_with_workspace(db,session_ref,address,expected_project,BoundedWorkspace::Deferred,with)
}

fn read_selected_with_workspace<T>(db:&Connection,session_ref:SessionRef,address:SessionAddress,expected_project:Option<&Path>,
    workspace:BoundedWorkspace<'_>,with:impl FnOnce(&Connection,&str)->Result<T,&'static str>)->Result<(SessionRef,SessionAddress,CurrentRevision,T),&'static str>{
    let current=current_revision_with_workspace(db,&session_ref,&address,workspace)?;
    if expected_project.is_some_and(|project| project!=current.project.as_path()) {
        return Err("RAG scope changed");
    }
    let value=with(db,&current.key)?;
    Ok((session_ref,address,current,value))
}

/// One exact current registration, its word index revision and whatever
/// `with` reads, all from the same read transaction.
pub(super) fn resolve_with<T>(path:&Path,harness:&str,source:&str,denied:&[PathBuf],
    with:impl FnOnce(&Connection,&str)->Result<T,&'static str>)->Result<(Record,String,String,T),&'static str>{
    resolve_strategy(path,harness,source,ResolverStrategy::Current{denied},with)
}

fn resolve_strategy<T>(path:&Path,harness:&str,source:&str,strategy:ResolverStrategy<'_>,
    with:impl FnOnce(&Connection,&str)->Result<T,&'static str>)->Result<(Record,String,String,T),&'static str>{
    let owner=opened(path,strategy.denied())?;
    check_request(&owner,harness,source)?;
    #[cfg(test)]
    if let ResolverStrategy::Exact{expected,pending,..}=&strategy {
        let address=&pending.registration().address;
        if expected.profile!=Some(path) || expected.harness!=harness || address.native_session_id!=source {
            return Err("RAG scope denied");
        }
        opened_matches(&owner,expected,address)?;
    }
    let instance=instance(&owner);
    let store=read_owner_store(&owner)?;
    let db=store.connection();
    let (session_ref,address,current,value)=match strategy {
        ResolverStrategy::Current{denied}=>{
            // Select the discovered key, not another bounded enumeration.
            db.execute_batch("BEGIN").map_err(|_|"scope_unavailable")?;
            let (session_ref,address,workspace)=exact_registered_candidate(db,&store,&owner.owner.principal,&instance,&owner.generation,harness,source,denied)?;
            read_selected_with_workspace(db,session_ref,address,None,workspace,with)?
        }
        #[cfg(test)]
        ResolverStrategy::Exact{denied,pending,..}=>{
            use super::metadata_paging::{MetadataPager,exact::CandidatePreparation};
            // Borrow this same fresh Writer snapshot, not an external
            // metadata store. The callback remains inside its transaction.
            let tx=db.unchecked_transaction().map_err(|_|"scope_unavailable")?;
            let pager=MetadataPager::new(&tx,&owner.owner.principal,&instance,&owner.generation,harness,denied)?;
            let fresh=match pager.prepare_candidate(source) {
                CandidatePreparation::PendingFreshResolution(candidate)=>candidate,
                CandidatePreparation::Denied=>return Err("RAG scope denied"),
                CandidatePreparation::Unavailable(reason)=>return Err(reason),
            };
            if &fresh!=pending { return Err("RAG scope changed"); }
            let metadata=fresh.registration();
            verify_binding(&store,&metadata.session,&metadata.address)?;
            read_selected(&tx,metadata.session.clone(),metadata.address.clone(),Some(metadata.project.as_path()),with)?
        }
    };
    let CurrentRevision{revision,project,..}=current;
    drop(store);
    Ok((Record{harness:harness.into(),source:source.into(),project,owner_profile:path.to_path_buf(),
        principal:owner.owner.principal,address,session_ref},owner.generation,revision,value))
}

// Isolated test entry point only; no new permit or record assembly path.
#[cfg(test)]
fn resolve_exact_for_test<'a,T>(expected:&'a super::SemanticOwner<'a>,
    pending:&'a super::metadata_paging::exact::PendingRegistrationCandidate,denied:&'a [PathBuf],
    with:impl FnOnce(&Connection,&str)->Result<T,&'static str>)->Result<(Record,String,String,T),&'static str>{
    let path=expected.profile.ok_or("RAG current project unavailable")?;
    resolve_strategy(path,expected.harness,&pending.registration().address.native_session_id,
        ResolverStrategy::Exact{denied,expected,pending},with)
}


// Isolated exact-key alternative exercises shared validation, never production.
#[cfg(test)]
#[path = "fresh_metadata.rs"]
mod fresh_metadata;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_limit_is_reported_even_when_membership_filters_every_candidate() {
        let db=Connection::open_in_memory().unwrap();
        // Candidate metadata only. Empty intents means no member proof; never
        // open a profile or read any native or word-index transcript.
        db.execute_batch("CREATE TABLE session_bindings(session_ref TEXT,native_session_id TEXT,node_ref TEXT,instance_id TEXT);
            CREATE TABLE lineage(session_ref TEXT,creator_ref TEXT);
            CREATE TABLE humanstop_sessions(session_ref TEXT,authority_generation TEXT);
            CREATE TABLE intents(request_key TEXT,native_receipt TEXT,payload_hash TEXT,principal TEXT,target TEXT,state TEXT);
            INSERT INTO session_bindings VALUES('a','na','node','instance'),('b','nb','node','instance'),('c','nc','node','instance');
            INSERT INTO lineage VALUES('a','owner'),('b','owner'),('c','owner');
            INSERT INTO humanstop_sessions VALUES('a','g'),('b','g'),('c','g');").unwrap();
        let instance=InstanceRef{node:NodeRef("node".into()),instance_id:"instance".into()};
        let (candidates,truncated)=registered_candidates(&db,"owner",&instance,"g",2).unwrap();
        assert_eq!(candidates.len(),2);
        assert!(truncated);
        for (limit,expected) in [(2,true),(3,false)] {
            let (visible, truncated) = registered_visible(&db, "owner", &instance, "g", "codex", limit).unwrap();
            assert!(visible.is_empty());
            assert_eq!(truncated, expected);
        }
    }
}
