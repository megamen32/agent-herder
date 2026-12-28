//! Owner registration through the Rust stdio launcher and isolated adapter profiles.
#![cfg(target_os = "linux")]

#[path = "../support/fixture_root.rs"]
mod fixture_root;
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

mod attachments;
mod create_deadline;
mod envelopes;
mod fixture;
mod model_create;
mod registration;
mod registration_failure;
mod repeat;
mod scripts;
mod wire;

use fixture::*;
use scripts::*;
use wire::*;
