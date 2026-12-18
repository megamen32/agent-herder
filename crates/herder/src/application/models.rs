//! Model catalogs are read from one concrete configured harness instance.
//!
//! A missing provider limit stays unknown. This projection neither fills
//! defaults nor shares cache identity between profiles.

mod catalog;
mod projection;
mod quota;
mod types;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod discovery_tests;

pub use catalog::*;
pub use projection::*;
pub use quota::*;
pub use types::*;

#[path = "../adapters/opencode/models.rs"]
pub mod opencode;
#[path = "../adapters/zcode/models.rs"]
pub mod zcode;
