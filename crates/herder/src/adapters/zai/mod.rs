//! Native Z.ai operations on one scoped Chrome CDP connection.

#[cfg(test)]
mod chrome_tests;
mod native;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, time::Duration};

use crate::adapters::browser::{BrowserFile, page::PageConnection};
use crate::application::recent::{RecentMessages, SourceMessage, normalize_recent};
use crate::domain::{
    address::{InstanceRef, NodeRef, SessionAddress},
    attachment::has_browser_caption,
    transcript::{
        RawTranscriptBlock, TranscriptBlock, TranscriptBlockKind, TranscriptPage,
        TranscriptSourceRef, normalize_transcript_blocks,
    },
};

use super::cdp::{
    CdpConnection, CdpCreateError, CdpError, CdpTargetIdentity, create_page_target_with_origin_port,
};

mod normalize;
mod reader;
mod types;
#[cfg(test)]
mod tests;
pub use normalize::{normalize_batch, normalize_chat_list};
use normalize::*;
pub use types::*;

/// Z.ai adapter bound to one exact Chrome instance/context/target
/// and the expected hashed Z.ai account scope.
pub struct ZaiReader {
    cdp: PageConnection,
    account_scope: String,
    fresh_blank: bool,
}

