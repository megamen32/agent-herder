//! Delegation records: validation and durable owner.json writes.

use crate::{
    domain::address::Authorization,
    mcp::catalog::ProcessLeaseBinding,
    ownership::{claim, manifest::StorageAuthority},
    process::ExecutionStore,
};
use serde::{Deserialize, Serialize};

use super::util::*;
use std::{
    fs::{self},
    io,
};

use super::lock::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegation {
    pub version: u8,
    pub execution_ref: String,
    pub principal_ref: String,
    pub authority: StorageAuthority,
    pub bindings: Vec<ProcessLeaseBinding>,
}

pub fn validate_bindings(bindings: &[ProcessLeaseBinding]) -> io::Result<()> {
    if bindings.len() > 64 {
        return Err(invalid("too many lease bindings"));
    }
    let mut seen = std::collections::HashSet::new();
    for b in bindings {
        if b.claim_id.is_empty()
            || b.revision == 0
            || b.ttl_seconds < 10
            || b.ttl_seconds > 86400
            || !seen.insert(&b.resource_ref.0)
            || b.handback_seconds.is_some_and(|v| v == 0 || v > 86400)
        {
            return Err(invalid("invalid or duplicate lease binding"));
        }
    }
    Ok(())
}

pub fn write_delegation(
    store: &ExecutionStore,
    execution_ref: &str,
    principal: &str,
    authority: &StorageAuthority,
    bindings: Vec<ProcessLeaseBinding>,
) -> io::Result<()> {
    validate_bindings(&bindings)?;
    let dir = store.execution_directory(execution_ref)?;
    let _gate = delegation_lock(&dir)?;
    let path = dir.join("bindings.json");
    let desired = Delegation {
        version: 1,
        execution_ref: execution_ref.into(),
        principal_ref: principal.into(),
        authority: authority.clone(),
        bindings,
    };
    if path.exists() {
        let existing: Delegation = serde_json::from_slice(&fs::read(&path)?).map_err(invalid)?;
        if existing.version != 1
            || existing.execution_ref != desired.execution_ref
            || existing.principal_ref != desired.principal_ref
            || existing.authority != desired.authority
            || !desired
                .bindings
                .iter()
                .all(|b| existing.bindings.contains(b))
        {
            return Err(invalid("binding idempotency conflict"));
        }
        return Ok(());
    }
    atomic_json(&path, &desired)
}

pub fn add_delegation(
    store: &ExecutionStore,
    execution_ref: &str,
    principal: &str,
    binding: ProcessLeaseBinding,
) -> io::Result<()> {
    validate_bindings(std::slice::from_ref(&binding))?;
    let dir = store.execution_directory(execution_ref)?;
    let _gate = delegation_lock(&dir)?;
    let snapshot = store.status(execution_ref)?;
    if snapshot.record.principal_ref != principal {
        return Err(denied());
    }
    if !snapshot.confirmed_live || snapshot.record.receipt.is_some() {
        return Err(invalid("execution is not confirmed live"));
    }
    let path = dir.join("bindings.json");
    let mut d: Delegation = serde_json::from_slice(&fs::read(&path)?).map_err(invalid)?;
    if d.execution_ref != execution_ref || d.principal_ref != principal {
        return Err(denied());
    }
    if let Some(old) = d
        .bindings
        .iter()
        .find(|b| b.resource_ref == binding.resource_ref)
    {
        return if old == &binding {
            Ok(())
        } else {
            Err(invalid("resource binding conflict"))
        };
    }
    let owner = claim::read_live_by_claim_id(
        &d.authority,
        &binding.resource_ref,
        Authorization::Authorized,
        &binding.claim_id,
    )?
    .ok_or_else(denied)?;
    let descriptor = crate::ownership::resource::get(
        &d.authority,
        &binding.resource_ref,
        Authorization::Authorized,
    )?;
    if owner.principal_ref != principal || descriptor.revision != binding.revision {
        return Err(denied());
    }
    d.bindings.push(binding.clone());
    validate_bindings(&d.bindings)?;
    // Persist the enrollment intent before occupancy. Recovery and the worker
    // complete this same intent; a partial write can never orphan a binding.
    atomic_json(&path, &d)?;
    claim::bind_execution(
        &d.authority,
        &binding.resource_ref,
        Authorization::Authorized,
        &binding.claim_id,
        principal,
        binding.revision,
        execution_ref,
    )?;
    Ok(())
}
