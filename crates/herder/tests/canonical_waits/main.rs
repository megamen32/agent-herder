#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, ScopeGenerationIssuer, ScopedAuthority,
            automation_driver::{self, AutomationOwner, AutomationTick},
            create_prompt::FreshSessionGrantPolicy,
            mcp_deliver::ScopedDeliverApplication,
            task_reconcile::ScopedReceiptReconciler,
            wait_automation::{
                DependencyRegistry, DependencySource, NativeTurn, NativeTurnReader,
                NativeTurnStatus, WaitAutomationApplication,
            },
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
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    future::Future,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod doubles;
mod enroll_store;
mod fixture;
mod handoff;
mod owner;
mod recovery;
mod stall_watchdog;
mod waits;

use doubles::*;
use fixture::*;
use owner::*;

mod bindings;
mod timers;
