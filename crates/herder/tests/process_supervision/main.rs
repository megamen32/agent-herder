#![cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../support/fixture_root.rs"]
mod fixture_root;
use herder::process::UnlaunchedCancellation;
use herder::process::{
    AttachRequest, CompletionReason, ExecutionSnapshot, ExecutionState, ExecutionStore,
    ProcessObservation, StartRequest, WorkerBackend, capture_process, execution_ref_for,
    observe_process, unix_millis,
};
#[cfg(target_os = "linux")]
use herder::process::{ExecutionObservation, ExecutionRequest};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

mod attach_recovery;
mod fixture;
mod platform;
mod scoped;
mod unlaunched;

use fixture::*;
