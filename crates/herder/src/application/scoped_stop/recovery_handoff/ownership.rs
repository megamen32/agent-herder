use super::*;

impl LegacyRecoveryHandoff {
    pub(in crate::application::scoped_stop) fn cohort(&self) -> Option<&BTreeSet<String>> {
        self.native_sessions.as_ref()
    }

    pub(in crate::application::scoped_stop) fn scans_workspaces(&self) -> bool {
        !self.workspaces.is_empty()
    }

    pub(in crate::application::scoped_stop) fn valid(&self) -> bool {
        (match &self.native_sessions {
            None => self.instance_wide || self.scans_workspaces(),
            Some(ids) => {
                !self.instance_wide
                    && (1..=128).contains(&ids.len())
                    && ids.iter().all(|id| valid_native_id(id))
            }
        }) && !(self.instance_wide && self.scans_workspaces())
            && [
                &self.activation_file,
                &self.human_stops,
                &self.human_requests,
                &self.choices,
                &self.unfinished_sessions,
            ]
            .into_iter()
            .all(|path| path.is_absolute())
    }

    pub(in crate::application::scoped_stop) fn owns_id(&self, native_id: &str) -> bool {
        valid_native_id(native_id)
            && (self.instance_wide
                || self
                    .native_sessions
                    .as_ref()
                    .is_some_and(|ids| ids.contains(native_id)))
    }

    /// Exact transfers retain their original contract. For a dynamic transfer,
    /// the native channel must match and legacy must have released its attempt.
    pub(in crate::application::scoped_stop) fn owns(
        &self,
        harness: &str,
        id: &str,
        observe: impl FnOnce() -> Option<WorkspaceChannel>,
    ) -> io::Result<bool> {
        if self.owns_id(id) {
            return Ok(true);
        }
        if !crate::adapters::ahap_dispatch::manifest::caps(harness).scan_workspaces
            || !self.scans_workspaces()
            || !valid_native_id(id)
        {
            return Ok(false);
        }
        let matches = observe()
            .filter(WorkspaceChannel::valid)
            .map(|c| self.workspaces.contains(&c));
        if matches == Some(false) {
            return Ok(false);
        }
        let previous: Sessions<LegacyAttempt> = private_json(&self.unfinished_sessions)?;
        require_v1(previous.version)?;
        if previous
            .sessions
            .iter()
            .any(|r| r.harness == harness && r.session_id == id && r.retains_workspace_session())
        {
            return Ok(false);
        }
        matches.ok_or_else(|| io::Error::other("native recovery workspace unavailable"))
    }

    pub(in crate::application::scoped_stop) fn bind_workspace_probe(
        &self,
        probe: Arc<dyn RecoveryWorkspaceProbe>,
    ) {
        if self.scans_workspaces() {
            self.workspace_probe.get_or_init(|| probe);
        }
    }

    pub(in crate::application::scoped_stop) fn native_channel(
        &self,
        harness: &str,
        target: &SessionAddress,
    ) -> Option<WorkspaceChannel> {
        let probe = self.workspace_probe.get()?;
        if probe.instance() != &target.instance || probe.harness() != harness {
            return None;
        }
        probe.read_workspace(target).ok()
    }

    pub(in crate::application::scoped_stop) fn owns_native(
        &self,
        harness: &str,
        target: &SessionAddress,
    ) -> io::Result<bool> {
        self.owns(harness, &target.native_session_id, || {
            self.native_channel(harness, target)
        })
    }

    pub(in crate::application::scoped_stop) fn owns_ancestor(
        &self,
        harness: &str,
        target: &SessionAddress,
        cwd: &str,
    ) -> bool {
        self.owns(harness, &target.native_session_id, || {
            self.native_channel(harness, target)
                .filter(|c| c.cwd == cwd)
        })
        .unwrap_or(false)
    }

    pub(in crate::application::scoped_stop) fn owns_boundary(
        &self,
        harness: &str,
        id: &str,
        cwd: &str,
        provider: &str,
    ) -> bool {
        self.owns(harness, id, || {
            Some(WorkspaceChannel {
                cwd: cwd.into(),
                provider: provider.into(),
            })
        })
        .unwrap_or(false)
    }

    pub(in crate::application::scoped_stop) fn released(&self) -> bool {
        private_json::<bool>(&self.activation_file).unwrap_or(false)
    }

    pub(in crate::application::scoped_stop) fn held(&self, harness: &str, native_id: &str) -> bool {
        // Failure to read any registry means we cannot take over a legacy session.
        !self.released() || self.read_held(harness, native_id).unwrap_or(true)
    }

    pub(in crate::application::scoped_stop) fn legacy_stop_reason(
        &self,
        harness: &str,
        native_id: &str,
    ) -> io::Result<Option<&'static str>> {
        legacy_stop_reason(harness, native_id, &self.human_stops, StopCheck::Recovery)
    }

    pub(in crate::application::scoped_stop) fn read_held(
        &self,
        harness: &str,
        native_id: &str,
    ) -> io::Result<bool> {
        if human_held(
            harness,
            native_id,
            &self.human_stops,
            &self.human_requests,
            &self.choices,
            StopCheck::Recovery,
        )? {
            return Ok(true);
        }
        let previous: Sessions<LegacyAttempt> = private_json(&self.unfinished_sessions)?;
        require_v1(previous.version)?;
        let dynamic = self.scans_workspaces() && !self.owns_id(native_id);
        Ok(previous.sessions.iter().any(|r| {
            r.harness == harness
                && r.session_id == native_id
                && if dynamic {
                    r.retains_workspace_session()
                } else {
                    r.in_flight()
                }
        }))
    }
}
