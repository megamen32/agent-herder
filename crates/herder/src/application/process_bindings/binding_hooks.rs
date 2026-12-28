//! Execution hooks that bind process leases to a delegation.

use crate::{
    domain::address::Authorization,
    mcp::catalog::ProcessLeaseExit,
    ownership::claim,
    process::{CompletionReceipt, ExecutionHooks, ExecutionRecord, ExecutionStore},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self},
    io,
    path::PathBuf,
};

use super::delegation::*;
use super::lock::*;
use super::util::*;

pub struct BindingHooks {
    execution_dir: PathBuf,
    execution_ref: String,
    principal_ref: String,
    seen_delegation: bool,
}

impl BindingHooks {
    pub fn new(store: &ExecutionStore, execution_ref: &str, principal: &str) -> io::Result<Self> {
        Ok(Self {
            execution_dir: store.execution_directory(execution_ref)?,
            execution_ref: execution_ref.into(),
            principal_ref: principal.into(),
            seen_delegation: false,
        })
    }
    fn delegation(&mut self) -> io::Result<Option<Delegation>> {
        let path = self.execution_dir.join("bindings.json");
        if !path.exists() && !self.seen_delegation {
            return Ok(None);
        }
        let d: Delegation = serde_json::from_slice(&fs::read(path)?).map_err(invalid)?;
        if d.version != 1
            || d.execution_ref != self.execution_ref
            || d.principal_ref != self.principal_ref
        {
            return Err(invalid("delegation identity mismatch"));
        }
        validate_bindings(&d.bindings)?;
        self.seen_delegation = true;
        Ok(Some(d))
    }
    fn renew(&mut self) -> io::Result<()> {
        let _gate = delegation_lock(&self.execution_dir)?;
        let Some(d) = self.delegation()? else {
            return Ok(());
        };
        let now = claim::now_seconds()?;
        for b in d.bindings {
            use crate::application::process_diagnostics::{RenewalStage, record_renewal_attempt};
            if let Err(error) = claim::bind_execution(
                &d.authority,
                &b.resource_ref,
                Authorization::Authorized,
                &b.claim_id,
                &d.principal_ref,
                b.revision,
                &d.execution_ref,
            ) {
                let _ = record_renewal_attempt(
                    &self.execution_dir,
                    &d.execution_ref,
                    &d.principal_ref,
                    &b,
                    RenewalStage::BindExecution,
                    Err(&error),
                    crate::process::unix_millis().unwrap_or(now.saturating_mul(1000)),
                );
                return Err(error);
            }
            let renewed = claim::renew_owned(
                &d.authority,
                &b.resource_ref,
                Authorization::Authorized,
                &b.claim_id,
                &d.principal_ref,
                b.revision,
                format!("unix-seconds:{}", now + b.ttl_seconds),
            );
            // Recording a result never participates in lease authorization.
            // Preserve the canonical success/error even if telemetry is unwritable.
            let _ = record_renewal_attempt(
                &self.execution_dir,
                &d.execution_ref,
                &d.principal_ref,
                &b,
                RenewalStage::RenewLease,
                renewed.as_ref(),
                crate::process::unix_millis().unwrap_or(now.saturating_mul(1000)),
            );
            renewed?;
        }
        Ok(())
    }
}
impl ExecutionHooks for BindingHooks {
    fn before_spawn(&mut self, _record: &ExecutionRecord) -> io::Result<()> {
        self.renew()
    }
    fn tick(&mut self, _record: &ExecutionRecord) -> io::Result<()> {
        self.renew()
    }
    fn launch_valid_for_ms(&mut self, _record: &ExecutionRecord) -> io::Result<u64> {
        let _gate = delegation_lock(&self.execution_dir)?;
        let Some(d) = self.delegation()? else {
            return Err(denied());
        };
        let now_ms = crate::process::unix_millis()?;
        let mut remaining = crate::process::remote::MAX_PERMIT_MS;
        for b in d.bindings {
            let c = claim::read_live_by_claim_id(
                &d.authority,
                &b.resource_ref,
                Authorization::Authorized,
                &b.claim_id,
            )?
            .ok_or_else(denied)?;
            let descriptor = crate::ownership::resource::get(
                &d.authority,
                &b.resource_ref,
                Authorization::Authorized,
            )?;
            let occupancy = claim::read_execution_binding(
                &d.authority,
                &b.resource_ref,
                Authorization::Authorized,
            )?
            .ok_or_else(denied)?;
            if c.principal_ref != d.principal_ref
                || descriptor.revision != b.revision
                || occupancy.claim_id != b.claim_id
                || occupancy.execution_ref != d.execution_ref
            {
                return Err(denied());
            }
            if let Some(expiry) = c.expires_at.as_ref() {
                let expiry_ms = claim::parse_expiry_seconds(expiry)?
                    .checked_mul(1000)
                    .ok_or_else(denied)?;
                remaining = remaining.min(expiry_ms.saturating_sub(now_ms));
            }
        }
        // Reserve time for the final local write. The remote permit clock is
        // anchored at the preceding remote observation, so network delay only
        // shortens this permission. Retry never changes an issued permit.
        Ok(remaining.saturating_sub(250))
    }
    fn terminal(
        &mut self,
        record: &ExecutionRecord,
        receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        if record.execution_ref != self.execution_ref
            || record.principal_ref != self.principal_ref
            || receipt.execution_ref != record.execution_ref
            || receipt.node_ref != record.executor_node_ref()
        {
            return Err(invalid("terminal receipt identity mismatch"));
        }
        let _gate = delegation_lock(&self.execution_dir)?;
        let Some(d) = self.delegation()? else {
            return Ok(());
        };
        if !receipt.tree_complete || receipt.process_may_be_running {
            return Ok(());
        }
        let digest = Sha256::digest(serde_json::to_vec(receipt).map_err(invalid)?);
        let receipt_ref = format!(
            "{}:{}",
            d.execution_ref,
            digest
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
        );
        for b in d.bindings {
            let current = claim::read_by_claim_id(
                &d.authority,
                &b.resource_ref,
                Authorization::Authorized,
                &b.claim_id,
            )?;
            let Some(current) = current else { continue };
            if current.principal_ref != d.principal_ref {
                return Err(denied());
            }
            if let Some(binding) = claim::read_execution_binding(
                &d.authority,
                &b.resource_ref,
                Authorization::Authorized,
            )? {
                if binding.execution_ref != d.execution_ref || binding.claim_id != b.claim_id {
                    continue;
                }
                claim::clear_execution_binding(
                    &d.authority,
                    &b.resource_ref,
                    Authorization::Authorized,
                    &b.claim_id,
                    &d.principal_ref,
                    &d.execution_ref,
                    &receipt_ref,
                )?;
            }
            match b.on_exit {
                ProcessLeaseExit::Release => claim::release(
                    &d.authority,
                    &b.resource_ref,
                    Authorization::Authorized,
                    &b.claim_id,
                )?,
                ProcessLeaseExit::Handback => {
                    let now = claim::now_seconds()?;
                    let terminal_at =
                        crate::process::remote_terminal_observed_at(record, &self.execution_dir)?
                            .unwrap_or(receipt.finished_at_unix_ms);
                    let until = terminal_at / 1000 + b.handback_seconds.unwrap_or(120);
                    if until > now && claim::ensure_live_at(&current, now).is_ok() {
                        claim::renew_owned(
                            &d.authority,
                            &b.resource_ref,
                            Authorization::Authorized,
                            &b.claim_id,
                            &d.principal_ref,
                            b.revision,
                            format!("unix-seconds:{until}"),
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}
