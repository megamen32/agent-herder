//! Replacing the runner process behind a live client without restarting herder. The decisions are
//! in replace_decide.rs; this file starts processes, checks the state out and publishes the result.
use super::{
    AhapClient, AhapError, State,
    live::Live,
    replace_decide::{
        cause_kind, compatible, eager_init, needs_retire, new_init_pending, startup_text,
    },
    shutdown::{retire, wait_until},
};
use crate::adapters::claude::owner_binding::{OWNER_BINDING_ENV, survives_swap};
use serde_json::json;
use std::{
    fmt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// Longest a new runner may take to start and answer `initialize`.
const STARTUP_BOUND: Duration = Duration::from_secs(7);
/// Grace for the old runner to exit after its stdin is closed, before its group is killed.
const RETIRE_GRACE: Duration = Duration::from_secs(10);
/// How long side reads already in flight on the old runner may finish.
const SIDE_DRAIN: Duration = Duration::from_secs(5);

/// The process that replaces the current runner: the same config with executable and args swapped.
#[derive(Clone, Debug)]
pub struct RunnerLaunch {
    pub executable: PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug)]
pub enum ReplaceError {
    /// Another swap is running, or a call did not finish within the patience.
    Busy,
    Startup(String),
    Incompatible(String),
    RolledBack(String),
    OldRunnerStuck(String),
}

impl fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => write!(f, "runner busy: another swap or a call in flight"),
            Self::Startup(text) => write!(f, "new runner did not start: {text}"),
            Self::Incompatible(text) => write!(f, "new runner is incompatible: {text}"),
            Self::RolledBack(text) => write!(f, "new runner rolled back: {text}"),
            Self::OldRunnerStuck(text) => write!(f, "old runner did not stop: {text}"),
        }
    }
}

impl std::error::Error for ReplaceError {}

/// Holds the swap flag for the whole swap; reads that overtake wait while it is set.
struct SwapFlag<'a>(&'a AtomicBool);

impl Drop for SwapFlag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl AhapClient {
    /// The executable of the runner this client currently talks to.
    pub fn runner_executable(&self) -> PathBuf {
        self.live().config.executable.clone()
    }

    /// The arguments of the runner this client currently talks to.
    pub fn runner_args(&self) -> Vec<String> {
        self.live().config.args.clone()
    }

    /// Replaces the runner process behind this client. A call in flight finishes on the old runner,
    /// the old runner is retired before the new one gets any call, and every failure before the
    /// install leaves the old runner serving.
    pub fn replace_runner(
        &self,
        launch: RunnerLaunch,
        patience: Duration,
    ) -> Result<(), ReplaceError> {
        let result = self.swap_runner(launch, patience);
        if let Err(error) = &result {
            crate::qlog!("AHAP runner swap failed: {error}");
        }
        result
    }

    fn swap_runner(&self, launch: RunnerLaunch, patience: Duration) -> Result<(), ReplaceError> {
        let _gate = self
            .replace_gate
            .try_lock()
            .map_err(|_| ReplaceError::Busy)?;
        if self.owner_managed {
            return Err(ReplaceError::Incompatible(
                "its owner holds the writer lease of the runner".into(),
            ));
        }
        let before = self.live();
        let mut config = before.config.clone();
        config.executable = launch.executable;
        config.args = launch.args;
        // Reject a change of verified owner binding before starting the candidate.
        // Its startup and advertised methods cannot decide whether it owns this instance.
        let owned = survives_swap(
            before.allow_owner_question_events, &config.env, &config.executable, &config.args,
        );
        if before.allow_owner_question_events && !owned {
            return Err(ReplaceError::Incompatible(
                "replacement must preserve the verified native owner binding".into(),
            ));
        }
        if !owned {
            config.env.retain(|(key, _)| key != OWNER_BINDING_ENV);
        }
        let startup = STARTUP_BOUND.min(config.timeout);
        // Step 1: a failure drops the new process here; the old runner is untouched. An owned runner is initialised
        // and armed for owner questions at once.
        let fresh = Self::open_inner(config, !owned, Some(startup), None, owned)
            .map_err(|e| ReplaceError::Startup(startup_text(&e)))?;
        let fresh_live = fresh.live();
        // Step 2: the values herder read once when it built its owners must still hold.
        compatible(&before.capabilities, &fresh_live.capabilities)
            .map_err(ReplaceError::Incompatible)?;
        // Step 3: wait for the call in flight on the old runner. Overtaking reads wait from here on.
        let _swap = SwapFlag(&self.swapping);
        self.swapping.store(true, Ordering::SeqCst);
        let mut lease = self
            .checkout(Instant::now() + patience)
            .map_err(|_| ReplaceError::Busy)?;
        // The live values may have moved by a restart before the checkout; read them now.
        let old = self.live();
        let s = lease.state.as_mut().expect("checked out AHAP state");
        // Step 4: side reads already on the old runner get a bounded time to finish.
        wait_until(SIDE_DRAIN, || old.side.in_flight() == 0);
        let old_init_pending = s.init_pending;
        let old_has_init = old.methods.contains("init");
        let fresh_has_init = fresh_live.methods.contains("init");
        let eager = !owned && eager_init(old_init_pending, old_has_init, fresh_has_init);
        // Step 5: the old runner is retired before the new one gets any other call.
        let mut next = take_state(fresh)?;
        if needs_retire(s.usable) {
            if let Err(why) = retire(s, RETIRE_GRACE) {
                // The next read restarts the old config; mutations stay refused until then.
                s.transport_closed = true;
                return Err(ReplaceError::OldRunnerStuck(why));
            }
        }
        // Step 6: init on the new runner, as the old one had it, or left pending.
        if eager {
            if let Err(cause) = super::rpc(
                &mut next,
                "init",
                json!({}),
                self.timeout,
                &self.harness,
            ) {
                drop(next);
                return Err(self.roll_back(s, &old, &cause));
            }
        }
        next.init_pending = !owned && new_init_pending(eager, fresh_has_init);
        // Step 7: the new state goes in place, and only then do its values become live.
        lease.state = Some(next);
        self.publish((*fresh_live).clone());
        Ok(())
    }

    /// Puts the old runner back after the new one failed `init`, lazily initialised as after
    /// `open_lazy_init`. When that restart fails too, the retired state stays and the next read
    /// restarts it.
    fn roll_back(&self, slot: &mut State, old: &Live, cause: &AhapError) -> ReplaceError {
        let kind = cause_kind(cause);
        let restored = Self::open_inner(
            old.config.clone(),
            !old.allow_owner_question_events,
            Some(STARTUP_BOUND.min(old.config.timeout)),
            None,old.allow_owner_question_events,
        )
        .ok()
        .and_then(|back| take_state(back).ok());
        match restored {
            Some(state) => {
                *slot = state;
                self.publish(Live {
                    side: slot.side.clone(),
                    listed: Default::default(),
                    ..old.clone()
                });
                ReplaceError::RolledBack(format!("init failed: {kind}; old runner restored"))
            }
            None => {
                // It was retired while idle, so nothing of its last call is uncertain.
                slot.transport_closed = true;
                slot.write_restart_safe = true;
                ReplaceError::RolledBack(format!(
                    "init failed: {kind}; old runner could not restart, the next read restarts it"
                ))
            }
        }
    }
}

/// The connection state of a client that was opened only to hand its runner over.
fn take_state(client: AhapClient) -> Result<State, ReplaceError> {
    client
        .state
        .into_inner()
        .ok()
        .flatten()
        .ok_or_else(|| ReplaceError::Startup("runner state unavailable".to_owned()))
}
