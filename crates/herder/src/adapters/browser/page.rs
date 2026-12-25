use super::extension::ExtensionLink;
use crate::adapters::cdp::{CdpConnection, CdpError, CdpTargetIdentity, CdpTargetInfo};
use crate::application::browser_chat_parent::{BrowserMcp, Lease};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const TAB_PREFIX: &str = "extension-tab-";
const BEZBROWSER_TAB_PREFIX: &str = "bezbrowser-tab-";
pub(crate) const BEZBROWSER_OWNER: &str = "herder-chatgpt";
const CHATGPT_INPUT: &str = include_str!("../chatgpt/input.js");
const CHATGPT_LITERAL: &str = include_str!("../chatgpt/literal.js");
const LEASE_TTL: Duration = Duration::from_secs(5 * 60);
const LEASE_RENEWAL_WINDOW: Duration = Duration::from_secs(60);

pub(crate) enum PageConnection {
    Direct(CdpConnection),
    Extension {
        link: ExtensionLink,
        identity: CdpTargetIdentity,
        tab: Option<u64>,
        created: bool,
    },
    Bezbrowser {
        mcp: Arc<dyn BrowserMcp + Send + Sync>,
        browser_id: String,
        session_id: String,
        tab: u64,
        lease: BezbrowserLease,
        created: bool,
        reusable: bool,
        identity: CdpTargetIdentity,
    },
}

pub(crate) struct BezbrowserLease {
    id: String,
    owner: String,
    expires_at: Instant,
    /// This connection's use of the lease (see `lease_users`).
    user: lease_users::LeaseUser,
}

impl From<CdpConnection> for PageConnection {
    fn from(connection: CdpConnection) -> Self {
        Self::Direct(connection)
    }
}

mod act;
mod claim;
mod close;
mod hold;
mod lease_users;
pub(in crate::adapters::browser) use hold::{settling, turn_protected};
#[cfg(test)]
pub(in crate::adapters::browser) use hold::{hold_for_test, release_for_test};
mod mcp; mod network;
pub(in crate::adapters::browser) use network::{named_events, ring_events};
mod read;
pub(crate) mod settled;
mod site;
mod state;
mod transport;
mod values;

pub(in crate::adapters::browser) use mcp::call_mcp;
pub(in crate::adapters::browser) use claim::{LANDING, OURS, SENDING};
use mcp::*;
pub(crate) use values::cdp_value;
use values::*;

#[cfg(test)]
mod tests {
    include!("page/tests.rs");
    include!("page/tests_lease.rs");
}
