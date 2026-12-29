//! Generic client of existing TypeScript AHAP adapters (historical OpenCode name).
//! This module owns no ledger; the scoped authority persists intents/receipts.
#[path = "zcode/recovery.rs"]
mod admission_readback;
mod browser_interrupt; mod model_switch;
pub(crate) mod chatgpt_callback;
use crate::{
    adapters::{
        ahap::{AhapClient, AhapError},
        browser::RecoveryInput,
    },
    application::target::RegistryUnavailable,
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SendPayload, SessionActivity, SessionSnapshot, SubmitError,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef,
            SessionAddress, Support,
        },
        recovery::{
            RecoveryBoundary, RecoveryControl, RecoveryCredential, RecoveryPermit, RecoveryRoute,
            SameRouteRetry,
        },
    },
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::application::scoped_stop::{
    BoundedFreshRootCreate, BoundedNativeHandoff, GateError,
    session_recovery::{RecoveryListing, RecoveryPage},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, path::PathBuf, sync::Arc};

mod attachment_decision;
use attachment_decision::{attachment_capability_reason, handoff_request_refusal};

#[derive(Clone)]
pub struct AhapOpenCode {
    client: Arc<AhapClient>,
    instance: InstanceRef,
    cwd: PathBuf,
    name: String,
    policy: AhapPortPolicy,
    automatic_delivery: bool,
}

/// Trusted per-instance configuration for the shared AHAP port.
#[derive(Clone, Debug)]
pub struct AhapPortPolicy {
    pub harness: String,
    pub initial_delivery_mode: SendMode,
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
impl crate::application::scoped_stop::registration::BoundedSessionProbe for AhapOpenCode {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn harness(&self) -> &str {
        &self.policy.harness
    }
    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        // read_snapshot verifies both id and harness through the configured,
        // account-pinned AHAP transport. No create or send is performed.
        self.read_snapshot(&SessionAddress {
            instance: self.instance.clone(),
            native_session_id: native_session_id.to_owned(),
        })
        .map_err(|_| ())
    }
}

/// For a harness whose listing names every session of the connected accounts.
#[cfg(any(target_os = "linux", target_os = "macos"))]
impl crate::application::scoped_stop::registration::discovery::NativeActiveInventory for AhapOpenCode {
    fn active_ids(&self) -> Result<std::collections::BTreeSet<String>, ReadError> {
        let rows = self.list_sessions(json!({"inventory": true}))?;
        let rows = rows.as_array().ok_or_else(|| ReadError("AHAP listing incomplete".into()))?;
        Ok(rows.iter().filter_map(|row| row["id"].as_str().map(str::to_owned)).collect())
    }
}

mod continuation;
mod handoff;
mod native_reads;
mod receipts;
mod recovery_control;
mod session_reader;
use continuation::*;
pub(crate) use native_reads::is_opencode_synthetic_input;
use native_reads::*;
use receipts::*;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_more;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod queued_unknown_test;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod canonical_wait_turn_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "../../../../tests/ahap_v1_reuse.rs"]
mod ahap_v1_reuse;


// Only the scoped owner application uses these typed private methods. The
// underlying client rechecks its verified native-runner launch.
#[cfg(unix)]
impl AhapOpenCode {
    pub fn owned_claude_questions(&self,principal:&crate::auth::identity::VerifiedPrincipal)->Result<Value,AhapError>{
        self.client.owned_claude_questions(principal,&self.instance)
    }
    pub fn owned_claude_question_answer(&self,principal:&crate::auth::identity::VerifiedPrincipal,address:&crate::domain::address::SessionAddress,
        id:&str,answers:std::collections::BTreeMap<String,Vec<String>>)->Result<bool,AhapError>{
        if self.instance!=address.instance{return Err(AhapError::Unsupported);}
        self.client.owned_claude_question_answer(principal,address,id,answers)
    }
}
