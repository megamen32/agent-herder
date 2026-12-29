//! Canonical word-search candidates and exact current registration proof.
use super::{Record,IndexSource,DiscoveredSource,REGISTRY_LIMIT,supports_native,excluded,paths,valid_id,discovered,rollout_witness,sqlite_witness};
use crate::{
    adapters::profiles::profile,
    application::{scoped_stop::registration,target::SessionRegistry},
    domain::address::{InstanceRef,NodeRef,SessionAddress,SessionRef},
    local_owner::scoped_profile,
};
use rusqlite::{Connection,OpenFlags,params};
use std::{collections::{BTreeMap,BTreeSet},fs::File,path::{Path,PathBuf}};

/// Shared with the lexical corpus: exact same newest candidate bound, before
/// the existing membership proof and request-specific filters.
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

/// These three native harnesses do not support explicit-owner enrollment.
/// The lexical ListingProofs member verdict is therefore their exact grant
/// predicate, including contradictory/hidden/enrolled registrations.
pub fn registered_visible(db:&Connection,principal:&str,instance:&InstanceRef,generation:&str,harness:&str,limit:usize)
    ->Result<(Vec<(SessionRef,SessionAddress)>,bool),&'static str>
{
    if !supports_native(harness) || profile(harness).enroll { return Err("RAG scope denied"); }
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
/// member. An undeclared workspace does not prevent native metadata lookup.
pub(super) fn workspace_allowed(db:&Connection,session:&SessionRef,denied:&[PathBuf])->Result<bool,&'static str>{
    if denied.is_empty() { return Ok(true); }
    let state=registration::read_workspace(db,session).map_err(|_|"scope_unavailable")?;
    Ok(state.workspace.as_ref().is_none_or(|workspace| {
        registration::canonical_nested_workspace_path(&workspace.path).is_some_and(|path| {
            let path=Path::new(&path);
            !excluded(denied,path,path)
        })
    }))
}

fn opened(path:&Path,denied:&[PathBuf])->Result<scoped_profile::OpenedOwner,&'static str>{
    if excluded(denied,path,path) { return Err("RAG scope denied"); }
    let _profile=paths::private_file(path)?;
    scoped_profile::open_read_owner(path).map_err(|_|"RAG owner authority unavailable")
}
fn instance(owner:&scoped_profile::OpenedOwner)->InstanceRef {
    InstanceRef{node:NodeRef(owner.owner.node.clone()),instance_id:owner.owner.instance.clone()}
}

pub(super) fn sources(path:&Path,denied:&[PathBuf])->Result<Vec<IndexSource>,&'static str>{
    let owner=opened(path,denied)?;
    let harness=&owner.owner.kind;
    if !supports_native(harness) || !super::super::indexing::enabled(harness) { return Ok(Vec::new()); }
    let store=owner.authority.list_read().map_err(|_|"scope_unavailable")?;
    let db=store.connection();
    let (visible,_)=registered_visible(db,&owner.owner.principal,&instance(&owner),&owner.generation,harness,REGISTRY_LIMIT)?;
    let mut result=Vec::new();
    for (session,address) in visible {
        if workspace_allowed(db,&session,denied)? {
            result.push(IndexSource{harness:harness.clone(),source:address.native_session_id});
        }
    }
    Ok(result)
}

/// One current bounded registration snapshot per owner. Only changed sources
/// will later acquire a new full SourcePermit; these observations grant no
/// content or effect authority. Preserve the exact candidate order and reject
/// contradictory or duplicate native identities as resolve() does.
pub(super) fn discovered_sources(path:&Path,denied:&[PathBuf])->Result<Vec<DiscoveredSource>,&'static str>{
    let owner=opened(path,denied)?;
    let harness=&owner.owner.kind;
    if !supports_native(harness) || !super::super::indexing::enabled(harness) { return Ok(Vec::new()); }
    let store=owner.authority.read_snapshot().map_err(|_|"scope_unavailable")?;
    let db=store.connection();
    db.execute_batch("BEGIN").map_err(|_|"scope_unavailable")?;
    let (visible,_)=registered_visible(db,&owner.owner.principal,&instance(&owner),&owner.generation,harness,REGISTRY_LIMIT)?;
    let mut seen=BTreeSet::new();
    let mut rejected=BTreeSet::new();
    let mut selected=Vec::new();
    let caps=profile(harness);
    for (session,address) in visible {
        let native=&address.native_session_id;
        if !valid_id(native) || (caps.rollout && Path::new(native).is_absolute()) || !workspace_allowed(db,&session,denied)? {continue;}
        if !seen.insert(native.clone()) || store.resolve(&session).map_err(|_|"scope_unavailable")?.as_ref()!=Some(&address) {
            rejected.insert(native.clone());continue;
        }
        selected.push((session,address));
    }
    selected.retain(|(_,address)|!rejected.contains(&address.native_session_id));
    drop(store);
    let record=|session_ref:SessionRef,address:SessionAddress,file:PathBuf,project:PathBuf|Record{
        harness:harness.clone(),source:address.native_session_id.clone(),project,owner_profile:path.into(),
        principal:owner.owner.principal.clone(),address,session_ref,file,
    };
    let mut result=Vec::new();
    if caps.rollout {
        for (session,address) in selected {
            let Ok((file,project,pin))=source_metadata(&owner,&address,denied) else {continue;};
            let record=record(session,address,file,project);
            let Ok(stamp)=paths::stamp(&pin) else {continue;};
            let Ok(fingerprint)=rollout_witness(&record,&owner.generation,stamp) else {continue;};
            result.push(discovered(record,&owner.generation,Some(fingerprint))?);
        }
    }else if let Some((_,relative))=caps.sqlite {
        if selected.is_empty() {return Ok(result);}
        let home=&owner.owner.code_home;
        if excluded(denied,home,home) {return Err("RAG scope denied");}
        paths::canonical_dir(home)?;
        let file=home.join(relative);
        if excluded(denied,&file,&file) {return Err("RAG scope denied");}
        let pin=paths::open_source(&file)?;
        let native=sqlite_connection(&file)?;
        let allowed=selected.iter().map(|(_,address)|address.native_session_id.clone()).collect();
        // Deliberately scan only session metadata once per authorized DB, not
        // message/part/content or other session columns. Unselected row data
        // is never decoded into a discovery record.
        let mut metadata=sqlite_metadata_rows(&native,&allowed,None)?;
        paths::verify_source(&file,&pin)?;
        for (session,address) in selected {
            let Some(Some((directory,revision)))=metadata.remove(&address.native_session_id) else {continue;};
            let project=PathBuf::from(directory);
            if excluded(denied,&file,&project) || paths::canonical_dir(&project).is_err() {continue;}
            let record=record(session,address,file.clone(),project);
            let fingerprint=sqlite_witness(&record,&owner.generation,&pin,revision)?;
            result.push(discovered(record,&owner.generation,fingerprint)?);
        }
    }
    Ok(result)
}

fn sqlite_connection(file:&Path)->Result<Connection,&'static str>{
    Connection::open_with_flags(file,OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(|_|"RAG source metadata unavailable")
}

type SqliteMetadata=BTreeMap<String,Option<(String,Option<i64>)>>;
/// The fallback projection supports old schemas without time_updated. NULL,
/// noninteger or unusable revisions are returned as None for daily handling.
/// Exact lookup is reserved for an actual fresh source permit; discovery uses
/// one query for all authorized native IDs in the pinned SQLite database.
pub(super) fn sqlite_metadata_rows(db:&Connection,allowed:&BTreeSet<String>,exact:Option<&str>)->Result<SqliteMetadata,&'static str>{
    let suffix=if exact.is_some(){" WHERE id=?1"}else{""};
    let revision=format!("SELECT id,time_updated,directory FROM session{suffix}");
    let legacy=format!("SELECT id,NULL,directory FROM session{suffix}");
    let mut stmt=db.prepare(&revision).or_else(|_|db.prepare(&legacy)).map_err(|_|"RAG source metadata unavailable")?;
    let mut rows=match exact {Some(id)=>stmt.query([id]),None=>stmt.query([])}.map_err(|_|"RAG source metadata unavailable")?;
    let mut result=BTreeMap::new();
    while let Some(row)=rows.next().map_err(|_|"RAG source metadata unavailable")? {
        let id:String=row.get(0).map_err(|_|"RAG source identity mismatch")?;
        if !allowed.contains(&id) {continue;}
        let directory:String=row.get(2).map_err(|_|"RAG source identity mismatch")?;
        let timestamp=match row.get_ref(1).map_err(|_|"RAG source metadata unavailable")? {
            rusqlite::types::ValueRef::Integer(value) if value>0 && chrono::DateTime::from_timestamp_millis(value).is_some()=>Some(value),
            _=>None,
        };
        if result.insert(id.clone(),Some((directory,timestamp))).is_some(){result.insert(id,None);}
    }
    Ok(result)
}

pub(super) fn sqlite_revision(record:&Record,pin:&File)->Result<Option<i64>,&'static str>{
    let native=&record.address.native_session_id;
    paths::verify_source(&record.file,pin)?;
    let db=sqlite_connection(&record.file)?;
    let allowed=BTreeSet::from([native.clone()]);
    let mut rows=sqlite_metadata_rows(&db,&allowed,Some(native))?;
    paths::verify_source(&record.file,pin)?;
    let Some(Some((directory,revision)))=rows.remove(native) else {return Err("RAG source identity mismatch");};
    if Path::new(&directory)!=record.project {return Err("RAG source identity mismatch");}
    Ok(revision)
}

fn source_metadata(owner:&scoped_profile::OpenedOwner,address:&SessionAddress,denied:&[PathBuf])
    ->Result<(PathBuf,PathBuf,File),&'static str>
{
    let home=if profile(&owner.owner.kind).rollout {
        owner.owner.ahap_env.get("CODEX_HOME").map(Path::new).unwrap_or(&owner.owner.code_home)
    }else{&owner.owner.code_home};
    source_metadata_at(home,&owner.owner.kind,address,denied)
}

/// The same native project evidence for indexing and semantic readback. The
/// trusted home comes only from the protected owner profile, never a vector
/// payload, guessed DB parent or ambient environment.
pub(super) fn source_metadata_at(home:&Path,harness:&str,address:&SessionAddress,denied:&[PathBuf])
    ->Result<(PathBuf,PathBuf,File),&'static str>
{
    let caps=profile(harness);
    if excluded(denied,home,home) { return Err("RAG scope denied"); }
    paths::canonical_dir(home)?;
    let native=&address.native_session_id;
    let (file,project,pin)=if caps.rollout {
        // Existing exact Codex metadata store; no rollout body is read.
        let (file,cwd)=crate::adapters::codex::inventory::exact_rollout_metadata(home,native)?;
        let project=PathBuf::from(cwd);
        if excluded(denied,&file,&project) { return Err("RAG scope denied"); }
        paths::canonical_dir(&project)?;
        let pin=paths::open_source(&file)?;
        (file,project,pin)
    }else if let Some((_,relative))=caps.sqlite {
        let file=home.join(relative);
        if excluded(denied,&file,&file) { return Err("RAG scope denied"); }
        let pin=paths::open_source(&file)?;
        let connection=sqlite_connection(&file)?;
        let cwd:String=connection.query_row("SELECT directory FROM session WHERE id=?1",[native],|r|r.get(0)).map_err(|_|"RAG source identity mismatch")?;
        paths::verify_source(&file,&pin)?;
        let project=PathBuf::from(cwd);
        if excluded(denied,&file,&project) { return Err("RAG scope denied"); }
        paths::canonical_dir(&project)?;
        (file,project,pin)
    }else{return Err("RAG source unsupported")};
    Ok((file,project,pin))
}

pub(super) fn current_project(
    expected:&super::SemanticOwner<'_>,address:&SessionAddress,denied:&[PathBuf],
)->Result<PathBuf,&'static str>{
    let path=expected.profile.ok_or("RAG current project unavailable")?;
    let owner=opened(path,denied)?;
    if owner.owner.principal!=expected.principal || owner.owner.kind!=expected.harness
        || owner.generation!=expected.generation || instance(&owner)!=address.instance
        || owner.database!=expected.db || owner.gate!=expected.gate
    {
        return Err("RAG owner authority changed");
    }
    source_metadata(&owner,address,denied).map(|(_,project,_)|project)
}

pub(super) fn resolve(path:&Path,harness:&str,source:&str,denied:&[PathBuf])->Result<(Record,String,File),&'static str>{
    let owner=opened(path,denied)?;
    // The retired manual index CLI accepted an absolute Codex rollout path.
    // Only the exact registered native ID is a source selector now.
    if !supports_native(harness) || owner.owner.kind!=harness || !super::super::indexing::enabled(harness)
        || !valid_id(source) || (profile(harness).rollout && Path::new(source).is_absolute()) {
        return Err("RAG scope denied");
    }
    let instance=instance(&owner);
    let store=owner.authority.read_snapshot().map_err(|_|"scope_unavailable")?;
    let db=store.connection();
    db.execute_batch("BEGIN").map_err(|_|"scope_unavailable")?;
    let (candidates,_)=registered_candidates(db,&owner.owner.principal,&instance,&owner.generation,REGISTRY_LIMIT).map_err(|_|"scope_unavailable")?;
    let proofs=registration::ListingProofs::load(db,&owner.owner.principal,&instance,&owner.generation,harness).map_err(|_|"scope_unavailable")?;
    let mut matched=None;
    for (session,native) in candidates {
        if native!=source { continue; }
        if !proofs.member(&session).map_err(|_|"scope_unavailable")? || !workspace_allowed(db,&session,denied)? { continue; }
        let address=SessionAddress{instance:instance.clone(),native_session_id:native};
        if store.resolve(&session).map_err(|_|"scope_unavailable")?.as_ref()!=Some(&address) {
            return Err("RAG source identity mismatch");
        }
        if matched.is_some() { return Err("RAG source identity mismatch"); }
        matched=Some((session,address));
    }
    let (session_ref,address)=matched.ok_or("RAG scope denied")?;
    drop(proofs);
    drop(store);
    let (file,project,pin)=source_metadata(&owner,&address,denied)?;
    Ok((Record{harness:harness.into(),source:source.into(),project,owner_profile:path.to_path_buf(),
        principal:owner.owner.principal,address,session_ref,file},owner.generation,pin))
}
