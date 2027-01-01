//! Trusted local launch profile for an already provisioned scoped authority.
#[path = "scoped_profile/browser_backend.rs"]
mod browser_backend;
#[path = "scoped_profile/bindings.rs"]
mod bindings;
#[path = "scoped_profile/launch.rs"]
mod launch;
#[path = "scoped_profile/launch_decide.rs"]
mod launch_decide;
use herder::protected_read;
#[path = "scoped_profile/fingerprint.rs"]
mod fingerprint;
#[path = "scoped_profile/trust.rs"]
mod trust;
#[path = "scoped_profile/types.rs"]
mod types;
#[path = "scoped_profile/workspace.rs"]
mod workspace;
#[cfg(test)]
#[path = "scoped_profile/enrollment_tests.rs"]
mod enrollment_tests;
#[path = "scoped_opened_owner.rs"]
mod opened_owner;

pub use launch::{open, open_owner};
// The owner list reads through this; the launcher test crate includes this file without it.
#[allow(unused_imports)]
pub use protected_read::read_trusted_text;
// Public paths kept for callers outside this binary; the integration test that
// includes this file does not use every re-export.
#[allow(unused_imports)]
pub use launch::{open_http_owner,open_read_owner};
pub(crate) use opened_owner::AdapterStartup;
pub use opened_owner::OpenedOwner;
#[allow(unused_imports)]
pub use types::FleetPeerProfile;
pub use types::OwnerProfile;

use herder::application::scoped_stop::ScopedAuthority;
use super::owner_enroll::profiles::{profile as adapter, Reader, THREAD_OWNER};
#[cfg(test)]
use launch::validate_existing_sessions;
#[cfg(test)]
use types::default_owner_request_limit;
#[cfg(test)]
use bindings::*;
