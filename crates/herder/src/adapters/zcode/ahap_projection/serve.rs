//! AHAP stdio shell for the ZCode observer: method profile and serve loop.
//! Dispatch and native reads stay in the parent module.
use super::*;
use crate::adapters::ahap_dispatch::connection::{Delivery, Input, Observation};
use crate::adapters::ahap_dispatch::{stdio, stdio::serve_stream};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::adapters::zcode::connection::queue::delivery::Drafts;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::adapters::zcode::write_serve::{self, Writes};
use crate::adapters::zcode::{events, events_edge};
use std::sync::mpsc;

#[cfg(test)]
mod tests;

pub(super) const METHODS: &[&str] = &[
    "init",
    "listSessions",
    "getSession",
    "listActiveSessions",
    "listProjects",
    "listModels",
    "archiveSession",
    "getSessionMessages",
    "getRawTranscript",
    "getPermissionState",
    "respondPermission",
    "setPermissions",
    "subscribeEvents",
    "pollEvents",
];

/// The cold read is advertised only with its wired source; otherwise the
/// method is absent and the continuation capability reports unsupported. The
/// writer methods come with synthetic queue delivery (`queue`, `steer`).
pub(super) fn profile(cold: bool, writes: &[&'static str]) -> Profile<'static> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let (cold, writes) = {
        let _ = (cold, writes);
        (false, &[] as &[&'static str])
    };
    let mut methods = METHODS.to_vec();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    methods.retain(|method| !requires_local_writer(method));
    if cold {
        methods.push("getQueuedContinuationState");
    }
    methods.extend_from_slice(writes);
    let profile = Profile::new("zcode", &methods)
        .expect("known AHAP methods")
        .with_synthetic_queue(!writes.is_empty());
    // A writer serves `queue: false` through the sync edge and waits on quota, as the TS runner did.
    let profile = if writes.is_empty() {
        profile
    } else {
        profile.with_delivery_modes(&["queue", "sync", "steer"]).with_quota_wait()
    };
    let caps: &[&str] = if cfg!(any(target_os = "linux", target_os = "macos")) { &[
            "quickSnapshot",
            "quickDirectFirst",
            "noSessionConvert",
            "coldTransportRecovery",
            "stopFence",
            "stopCheckIdle",
            "observeHeld",
            "resumeLoaded",
            "fleetBypass",
            "semanticRecovery",
            "quotaFallback",
            "inventory",
            "nativeInventory",
            "reconcileInventory",
        ] } else {
            &["quickSnapshot", "inventory", "nativeInventory", "reconcileInventory"]
        };
    profile.with_launcher_caps(caps)
        .with_native_continuation(cold_continuation::native_continuation(cold))
}

impl Observer {
    pub fn serve(&self, lifecycle: impl Fn(&str) -> Option<(AgentStatus, i64)>) -> io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        { self.serve_with(None, lifecycle) }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        { self.serve_inner(lifecycle) }
    }

    /// One stdio loop for reads and, when `writes` is set, for the Writer methods.
    /// Writer calls go to the Writer first; every other method is an observer read.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn serve_with(
        &self,
        writes: Option<&Writes>,
        lifecycle: impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> io::Result<()> {
        self.serve_inner(writes, lifecycle)
    }

    fn serve_inner(
        &self,
        #[cfg(any(target_os = "linux", target_os = "macos"))] writes: Option<&Writes>,
        lifecycle: impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let writer_methods: &[&'static str] = if writes.is_some() {
            write_serve::METHODS
        } else {
            &[]
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let writer_methods: &[&'static str] = &[];
        let profile = profile(self.cold_queue.is_some(), writer_methods);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (tx, rx) = mpsc::channel::<Option<io::Result<Input>>>();
        pump_stdin(tx.clone());
        let inputs = std::iter::from_fn(move || rx.recv().ok().flatten());
        let mode = Delivery::from_setting(std::env::var("AHAP_EVENT_DELIVERY").ok().as_deref());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut drafts = Drafts::new();
        let mut _registrar: Option<events_edge::Registrar> = None;
        serve_stream(&profile, mode, inputs, io::stdout().lock(), |call| {
            if call.method() == "subscribeEvents" {
                let (reply, edge) = self.subscribe(call, &lifecycle, &tx);
                _registrar = Some(edge);
                return Observation::Reply(reply);
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if let Some(writer) = writes.filter(|w| w.handles(call.method())) {
                // A session that became active after subscribe gets its listener before
                // the native send, so the turn's first events are not lost.
                if let (Some(edge), Some(session)) = (&_registrar, call.params.id.as_deref())
                    && call.method() == "sendMessage"
                {
                    edge.ensure(session);
                }
                return Observation::Reply(writer.invoke(&rt, &mut drafts, call));
            }
            Observation::Reply(rt.block_on(permission_rpc::bounded(
                call.method(),
                self.invoke(call, &lifecycle),
                BAD,
            )))
        })
    }

    /// Starts the native listeners for the sessions active now, and returns the
    /// handle that registers later sessions. Fail open: an unreadable index
    /// subscribes with no listeners instead of refusing.
    fn subscribe(
        &self,
        call: &Call,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
        tx: &events_edge::Tx,
    ) -> (Reply, events_edge::Registrar) {
        let rows = self.session_rows(call, lifecycle).unwrap_or_default();
        let active: Vec<(String, AgentStatus)> = self
            .official_rows(rows)
            .into_iter()
            .map(|s| (s.id, s.status))
            .collect();
        let edge = events_edge::spawn(
            self.instance.clone(),
            self.tasks.clone(),
            self.native.clone(),
            events::listen_targets(&active),
            tx.clone(),
        );
        (Ok(Value::Null), edge)
    }
}

/// One thread reads stdin frames into the shared queue; `None` marks EOF.
fn pump_stdin(tx: events_edge::Tx) {
    std::thread::spawn(move || {
        for frame in stdio::frames(io::stdin().lock()) {
            if tx.send(Some(frame)).is_err() {
                return;
            }
        }
        let _ = tx.send(None);
    });
}
