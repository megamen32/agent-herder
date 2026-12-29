//! Canonical word-search candidates and exact current registration proof.
use super::{Record,IndexSource,REGISTRY_LIMIT,supported,excluded,paths,valid_id};
use crate::{
    adapters::profiles::profile,
    application::{scoped_stop::registration,target::SessionRegistry},
    domain::address::{InstanceRef,NodeRef,SessionAddress,SessionRef},
    local_owner::scoped_profile,
};
use rusqlite::{Connection,OpenFlags,params};
use std::{fs::File,path::{Path,PathBuf}};

/// Shared with the lexical corpus: exact same newest candidate bound, before
/// the existing membership proof and request-specific filters.
pub(crate) fn registered_candidates(db:&Connection,principal:&str,instance:&InstanceRef,generation:&str,limit:usize)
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
    if !supported(harness) || profile(harness).enroll { return Err("RAG scope denied"); }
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
    if !supported(harness) || !super::super::indexing::enabled(harness) { return Ok(Vec::new()); }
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
        let connection=Connection::open_with_flags(&file,OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(|_|"RAG source metadata unavailable")?;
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
    if !supported(harness) || owner.owner.kind!=harness || !super::super::indexing::enabled(harness) || !valid_id(source) {
        return Err("RAG scope denied");
    }
    let instance=instance(&owner);
    let store=owner.authority.read_snapshot().map_err(|_|"scope_unavailable")?;
    let db=store.connection();
    db.execute_batch("BEGIN").map_err(|_|"scope_unavailable")?;
    let (candidates,_)=registered_candidates(db,&owner.owner.principal,&instance,&owner.generation,REGISTRY_LIMIT).map_err(|_|"scope_unavailable")?;
    let proofs=registration::ListingProofs::load(db,&owner.owner.principal,&instance,&owner.generation,harness).map_err(|_|"scope_unavailable")?;
    // Native ID is the canonical selector. For the old Codex CLI, a rollout
    // path is only a comparison against metadata of proved visible IDs.
    let old_rollout=profile(harness).rollout && Path::new(source).is_absolute();
    let mut matched=None;
    for (session,native) in candidates {
        if !old_rollout && native!=source { continue; }
        if !proofs.member(&session).map_err(|_|"scope_unavailable")? || !workspace_allowed(db,&session,denied)? { continue; }
        let address=SessionAddress{instance:instance.clone(),native_session_id:native};
        if store.resolve(&session).map_err(|_|"scope_unavailable")?.as_ref()!=Some(&address) {
            return Err("RAG source identity mismatch");
        }
        if old_rollout {
            let home=owner.owner.ahap_env.get("CODEX_HOME").map(Path::new).unwrap_or(&owner.owner.code_home);
            if excluded(denied,home,home) { return Err("RAG scope denied"); }
            paths::canonical_dir(home)?;
            let Ok((file,_))=crate::adapters::codex::inventory::exact_rollout_metadata(home,&address.native_session_id) else { continue; };
            if file!=Path::new(source) { continue; }
        }
        if matched.is_some() { return Err("RAG source identity mismatch"); }
        matched=Some((session,address));
    }
    let (session_ref,address)=matched.ok_or("RAG scope denied")?;
    drop(proofs);
    drop(store);
    let (file,project,pin)=source_metadata(&owner,&address,denied)?;
    if old_rollout && file!=Path::new(source) { return Err("RAG source identity mismatch"); }
    Ok((Record{harness:harness.into(),source:source.into(),project,owner_profile:path.to_path_buf(),
        principal:owner.owner.principal,address,session_ref,file},owner.generation,pin))
}
