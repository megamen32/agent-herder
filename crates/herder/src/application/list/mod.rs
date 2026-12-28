//! Pure listing of caller-supplied cached snapshots and availability observations.
use std::num::NonZeroUsize;

use crate::domain::{
    adapter::SessionSnapshot,
    address::{Availability, InstanceRef},
};


mod application;
mod inventory;
mod snapshot;
mod sources;
#[cfg(test)]
mod tests;

pub use application::*;
pub use inventory::*;
pub use snapshot::*;
pub use sources::*;
