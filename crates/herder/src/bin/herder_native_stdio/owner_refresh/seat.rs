//! What a running owner remembers about its runner, for the refresh planner.
use super::plan::Runner;
use crate::adapters::ahap::AhapClient;
use std::sync::Arc;

/// The refresh facts of one owner. Owners built without an AHAP runner keep the default.
#[derive(Clone, Default)]
pub struct SeatInfo {
    /// Fingerprint of the profile the owner was built from (None when it was not read from a file).
    pub fingerprint: Option<String>,
    /// The AHAP client behind the owner, when it has one.
    pub ahap: Option<Arc<AhapClient>>,
    /// The runner holds a writer lease.
    pub leased: bool,
    /// The profile names an AHAP runner, even when the owner came up without one (down at start).
    pub ahap_runner: bool,
}

impl SeatInfo {
    /// Pure: the kind of runner, from the facts above.
    pub fn runner(&self) -> Runner {
        match (&self.ahap, self.leased, self.ahap_runner) {
            (Some(_), true, _) => Runner::Leased,
            (Some(_), false, _) | (None, _, true) => Runner::Swappable,
            (None, _, false) => Runner::None,
        }
    }
}
