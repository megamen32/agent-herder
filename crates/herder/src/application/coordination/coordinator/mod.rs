//! Advisory coordination state (coordinator tables). Split into submodules.

mod digest;
mod git;
mod store;
mod types;
#[cfg(test)]
mod tests;

#[cfg(unix)]
pub use git::project_integration;
pub use types::{Citation, Source};
