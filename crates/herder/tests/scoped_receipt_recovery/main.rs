#![cfg(target_os = "linux")]

use herder::{
    application::{
        reconcile::{DurableDispatch, ReceiptBinding, Reconciliation},
        scoped_stop::{BoundedNativeHandoff, ScopedAuthority},
        target_gate::acquire_pinned,
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SessionSnapshot, SubmitError,
        },
        address::{InstanceRef, NodeRef, SessionAddress, SessionRef},
    },
    store::Writer,
};
use rusqlite::{Connection, functions::FunctionFlags, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs::{self, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

mod canonical_receipts;
mod compat_keys;
mod fixture;
mod helpers;
mod native_races;
mod reader_legacy;
mod recovery;
mod workflow_recovery;

use canonical_receipts::*;
use fixture::*;
use helpers::*;
use reader_legacy::*;
