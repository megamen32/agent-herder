//! Disposable native repair worker. Its output is file-change data, never a Git operation.
//!
//! The trusted caller supplies the input tree from a verified base and starts this worker
//! with the model endpoint inside a private, loopback-only network namespace. The normal
//! owner Codex profile and sockets are not used in this path.

#[cfg(test)]
mod tests;
mod tree;
mod types;
mod worker;

pub use tree::valid_gate;
pub use types::*;
