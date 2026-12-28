use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard, TryLockError},
    time::{Duration, Instant},
};

use crate::domain::{
    adapter::NativeReceipt,
    address::InstanceRef,
};

use crate::adapters::codex::connection::{CodexConnection, CodexInstance};

pub(super) const LOOKUP_PAGE_LIMIT: u32 = 200;
pub(super) const LOOKUP_MAX_PAGES: usize = 128;
pub(super) const LOOKUP_RETRY_LIMIT: usize = 20;
pub(super) const LOOKUP_RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestReceiptLookup {
    Found(NativeReceipt),
    /// No matching `clientId` was visible. This is not evidence that no submit occurred.
    NotFound,
    /// More than one native turn used this correlation value; no turn is guessed.
    Ambiguous,
}

/// Result of one exact native Codex turn interrupt attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterruptOutcome {
    /// Codex acknowledged the interrupt, or an uncertain attempt was confirmed
    /// as interrupted by a subsequent read-only lookup of the same turn.
    Interrupted,
    /// The exact turn was not active before any interrupt request was sent.
    DefinitelyNotSent { reason: String },
    /// The interrupt may have been applied, but exact-turn readback did not
    /// prove that it completed. Never retry this operation automatically.
    OutcomeUnknown { reason: String },
}

pub(super) struct ControlState {
    pub(super) connection: CodexConnection,
    /// Only threads created by this control object may receive an ordinary turn/start.
    /// This is a local scope check, not a native concurrency fence.
    pub(super) owned_threads: HashSet<String>,
    pub(super) initial_settings: HashMap<String, crate::domain::turn_settings::TurnSettings>,
    pub(super) recovery_subscriptions: HashSet<String>,
}

/// A single native Codex app-server connection bound to one configured instance.
pub struct CodexControl {
    pub(super) instance: InstanceRef,
    pub(super) process: CodexInstance,
    pub(super) timeout: Duration,
    pub(super) state: Mutex<ControlState>,
}

pub(super) fn lock_reason<T>(error: TryLockError<T>) -> &'static str {
    match error {
        TryLockError::WouldBlock => "Codex control connection is busy; retry after 1 second",
        TryLockError::Poisoned(_) => "Codex control connection failed: state lock poisoned by a worker panic",
    }
}

impl CodexControl {
    /// The one connection of this control, waiting for another call to finish.
    /// Many sessions share it, so a send that meets a read is ordinary, and a
    /// refusal at that moment costs a retry a minute later. `None` when it
    /// stays taken for the whole request allowance, or is poisoned.
    pub(in crate::adapters::codex) fn next_turn(&self) -> Option<MutexGuard<'_, ControlState>> {
        let started = Instant::now();
        loop {
            match self.state.try_lock() {
                Ok(state) => return Some(state),
                Err(TryLockError::Poisoned(_)) => return None,
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(crate::application::lock_blip::pause(started.elapsed(), self.timeout)?);
                }
            }
        }
    }
}
