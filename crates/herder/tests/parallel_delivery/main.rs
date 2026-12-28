#![allow(dead_code)]
#![cfg(target_os = "linux")]
//! Parallel delivery behaviour of the scoped authority and the MCP deliver
//! application: ten concurrent sessions, one hung adapter, idempotent request
//! keys, durable receipts and honest diagnostics.
#[path = "../support/fixture_root.rs"]
mod fixture_root;
use herder::{
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, ScopeGenerationIssuer, ScopedAuthority,
            mcp_deliver::ScopedDeliverApplication,
        },
        target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
        target_gate::acquire_pinned,
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SessionActivity, SessionSnapshot, SubmitError,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef, NodeRef,
            SessionAddress, SessionRef, Support,
        },
    },
    mcp::{catalog, transport::ApplicationPort},
    store::Writer,
};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

const INSTANCE: &str = "isolated";
const PRINCIPAL: &str = "alice";

mod bench;
mod doubles;
mod fixture;
mod gates;
mod parallel;
mod receipts;
mod recovery;

use doubles::*;
use fixture::*;
