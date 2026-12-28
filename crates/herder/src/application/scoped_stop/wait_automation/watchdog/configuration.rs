use super::*;

impl WaitAutomationApplication {
    pub fn with_owner_watchdog(self, control: Arc<dyn BrowserInputInterrupt>) -> Self {
        let targets = std::env::var("AGENT_HERDER_STALL_WATCHDOG").ok();
        let prefix = format!("AGENT_HERDER_{}_AUTO_CONTINUE", self.source.harness().to_ascii_uppercase());
        self.with_stall_watchdog(control, targets.as_deref()).with_auto_continue(
            std::env::var(&prefix).ok().as_deref(),
            std::env::var(format!("{prefix}_LIMIT")).ok().as_deref(),
        )
    }
    pub fn with_stall_watchdog(
        mut self,
        control: Arc<dyn BrowserInputInterrupt>,
        raw: Option<&str>,
    ) -> Self {
        // A GenUI handoff is watched even when the stall watchdog itself is off.
        if crate::adapters::ahap_dispatch::manifest::caps(self.source.harness()).gen_ui_handoff {
            self.watchdog = Some(Watchdog {
                initial_order: None,
                control: control.clone(),
                targets: Targets::Explicit(Vec::new()),
                cursors: Default::default(),
                handoff: Default::default(),
                idle_stall: Default::default(),
                idle_handoff: Default::default(),
                empty_ticks: Default::default(), gate_busy: Default::default(),
                failures: Default::default(),
                auto: Default::default(),
            });
        }
        let caps = crate::adapters::ahap_dispatch::manifest::caps(self.source.harness());
        if (caps.single_turn || caps.idle_continuation)
            && let Some(raw) = raw
        {
            if !control.watchdog_supported() {
                crate::application::log_queue::line(format!(
                    "stall watchdog disabled: transport lacks required observation or delivery support"
                ));
                return self;
            }
            let Some(targets) = parse_targets(raw) else {
                crate::application::log_queue::line(format!("Invalid AGENT_HERDER_STALL_WATCHDOG targets"));
                return self;
            };
            // Fast turns can finish between ticks. Never wake old resting inputs on startup.
            let initial_order = if crate::domain::auto_continue::tracks_boundary(caps.single_turn, caps.idle_continuation) {
                self.authority.read_snapshot().ok().and_then(|writer| writer.connection()
                    .query_row("SELECT coalesce(max(rowid),0) FROM intents", [], |r| r.get(0)).ok())
            } else { None };
            if crate::domain::auto_continue::tracks_boundary(caps.single_turn, caps.idle_continuation) && initial_order.is_none() {
                crate::application::log_queue::line(format!("stall watchdog: initial input order unavailable; watching observed turns only"));
            }
            self.watchdog = Some(Watchdog {
                initial_order,
                control,
                targets,
                cursors: Default::default(),
                handoff: Default::default(),
                idle_stall: Default::default(),
                idle_handoff: Default::default(),
                empty_ticks: Default::default(), gate_busy: Default::default(),
                failures: Default::default(),
                auto: Default::default(),
            });
        }
        self
    }
    /// Follows `with_stall_watchdog`, which owns the configuration.
    pub fn with_auto_continue(mut self, mode: Option<&str>, max: Option<&str>) -> Self {
        if let Some(watchdog) = self.watchdog.as_mut() {
            watchdog.auto = auto_continue::Config {
                mode: crate::domain::auto_continue::Mode::parse(mode),
                max: crate::domain::auto_continue::parse_max(max),
            };
        }
        self
    }
}
