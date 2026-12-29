//! Standalone historical proof entry, sharing the core implementation.
//! Not loaded into the HTTP runtime until the native bootstrap is verified.
#![cfg(windows)]
#[path = "../../herder/src/windows_private_fs.rs"]
mod windows_private_fs;
