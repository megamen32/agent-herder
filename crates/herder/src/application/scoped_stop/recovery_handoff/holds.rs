use super::*;

pub(in crate::application::scoped_stop) fn notice_attempt_held(
    path: &Path,
    harness: &str,
    native_id: &str,
) -> bool {
    match private_json::<Sessions<AutopilotSession>>(path) {
        Ok(state) => {
            state.version != 1
                || state.sessions.iter().any(|r| {
                    r.harness == harness
                        && r.session_id == native_id
                        && r.notice_attempt.is_some()
                        && !r.enabled
                })
        }
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct AutopilotSession {
    pub(in crate::application::scoped_stop) harness: String,
    pub(in crate::application::scoped_stop) session_id: String,
    pub(in crate::application::scoped_stop) notice_attempt: Option<serde_json::Value>,
    pub(in crate::application::scoped_stop) enabled: bool,
}

#[derive(Clone, Copy)]
pub(in crate::application::scoped_stop) enum StopCheck {
    Recovery,
    Autopilot,
}

pub(in crate::application::scoped_stop) fn legacy_stop_reason(
    harness: &str,
    native_id: &str,
    human_stops: &Path,
    check: StopCheck,
) -> io::Result<Option<&'static str>> {
    let holds: Sessions<Hold> = private_json(human_stops)?;
    require_v1(holds.version)?;
    let mut reason = None;
    for hold in holds
        .sessions
        .iter()
        .filter(|hold| hold.harness == harness && hold.id == native_id && hold.active)
    {
        match hold.reason(check) {
            Some("human_stop_active") => return Ok(Some("human_stop_active")),
            Some(other) => reason = Some(other),
            None => {}
        }
    }
    Ok(reason)
}

pub(in crate::application::scoped_stop) fn human_held(
    harness: &str,
    native_id: &str,
    human_stops: &Path,
    human_requests: &Path,
    choice_path: &Path,
    check: StopCheck,
) -> io::Result<bool> {
    if legacy_stop_reason(harness, native_id, human_stops, check)?.is_some() {
        return Ok(true);
    }
    let requests: Requests<HumanRequest> = private_json(human_requests)?;
    require_v1(requests.version)?;
    for request in requests.requests {
        let target = request.target;
        if target.session_id == native_id
            && target
                .agent
                .or(target.harness)
                .as_deref()
                .unwrap_or(crate::adapters::ahap_dispatch::manifest::DEFAULT)
                == harness
            && (matches!(request.status.as_str(), "pending" | "resuming")
                || request.status == "resume_failed"
                    && (request.receipt.as_deref() != Some("agent-resume:native-unavailable")
                        || request.resume_retryable == Some(false)))
        {
            return Ok(true);
        }
    }
    let choices: Requests<Choice> = private_json(choice_path)?;
    require_v1(choices.version)?;
    Ok(choices.requests.iter().any(|r| {
        r.session_id == native_id
            && r.harness
                .as_deref()
                .unwrap_or(crate::adapters::ahap_dispatch::manifest::DEFAULT)
                == harness
            && matches!(
                r.status.as_str(),
                "pending" | "claimed" | "dispatching" | "expired-needs-human" | "delivery_unknown"
            )
    }))
}

pub(in crate::application::scoped_stop) fn read_automation_holds(
    harness: &str,
    native_id: &str,
    human_stops: &Path,
    human_requests: &Path,
    choices: &Path,
    unfinished_sessions: &Path,
) -> io::Result<bool> {
    if human_held(
        harness,
        native_id,
        human_stops,
        human_requests,
        choices,
        StopCheck::Autopilot,
    )? {
        return Ok(true);
    }
    let previous: Sessions<LegacyAttempt> = private_json(unfinished_sessions)?;
    require_v1(previous.version)?;
    Ok(previous.sessions.iter().any(|r| {
        r.harness == harness && r.session_id == native_id && r.retains_workspace_session()
    }))
}

pub(in crate::application::scoped_stop) fn require_v1(version: u8) -> io::Result<()> {
    if version == 1 {
        Ok(())
    } else {
        Err(io::Error::other("unsupported legacy recovery state"))
    }
}

#[derive(Deserialize)]
pub(in crate::application::scoped_stop) struct Sessions<T> {
    pub(in crate::application::scoped_stop) version: u8,
    pub(in crate::application::scoped_stop) sessions: Vec<T>,
}

#[derive(Deserialize)]
pub(in crate::application::scoped_stop) struct Requests<T> {
    pub(in crate::application::scoped_stop) version: u8,
    pub(in crate::application::scoped_stop) requests: Vec<T>,
}

#[derive(Deserialize)]
pub(in crate::application::scoped_stop) struct Hold {
    pub(in crate::application::scoped_stop) harness: String,
    pub(in crate::application::scoped_stop) id: String,
    pub(in crate::application::scoped_stop) active: bool,
    #[serde(default)]
    pub(in crate::application::scoped_stop) stop: Value,
    #[serde(default, rename = "ignoredStopIds")]
    pub(in crate::application::scoped_stop) ignored_stop_ids: Vec<String>,
    #[serde(default, rename = "releasedOwnerStopIds")]
    pub(in crate::application::scoped_stop) released_owner_stop_ids: Vec<String>,
}

impl Hold {
    pub(in crate::application::scoped_stop) fn reason(
        &self,
        check: StopCheck,
    ) -> Option<&'static str> {
        let id = self.stop["id"].as_str().unwrap_or("");
        let scope_stop = format!("owner-scope-stop:{}:{}", self.harness, self.id);
        let explicit = |id: &str| {
            id.strip_prefix("explicit-stop:")
                .is_some_and(|suffix| !suffix.is_empty())
        };
        if (self.stop["reason"] == "explicit-stop" && explicit(id)) || id == scope_stop {
            return Some("human_stop_active");
        }
        match check {
            StopCheck::Autopilot => Some("legacy_stop_provenance_unknown"),
            StopCheck::Recovery => {
                // Earlier compatibility writers could replace an active human
                // command with a transport observation. Preserve that command
                // until the writer records its release by the owner.
                let unreleased = self.ignored_stop_ids.iter().any(|old| {
                    (explicit(old) || old == &scope_stop)
                        && !self.released_owner_stop_ids.contains(old)
                });
                unreleased.then_some("human_stop_active")
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct HumanRequest {
    pub(in crate::application::scoped_stop) target: HumanTarget,
    pub(in crate::application::scoped_stop) status: String,
    pub(in crate::application::scoped_stop) receipt: Option<String>,
    pub(in crate::application::scoped_stop) resume_retryable: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct HumanTarget {
    pub(in crate::application::scoped_stop) agent: Option<String>,
    pub(in crate::application::scoped_stop) harness: Option<String>,
    pub(in crate::application::scoped_stop) session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct Choice {
    pub(in crate::application::scoped_stop) harness: Option<String>,
    pub(in crate::application::scoped_stop) session_id: String,
    pub(in crate::application::scoped_stop) status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct LegacyAttempt {
    pub(in crate::application::scoped_stop) harness: String,
    pub(in crate::application::scoped_stop) session_id: String,
    pub(in crate::application::scoped_stop) state: Option<String>,
    #[serde(default)]
    pub(in crate::application::scoped_stop) delivery_pending: bool,
    pub(in crate::application::scoped_stop) admission_phase: Option<String>,
    pub(in crate::application::scoped_stop) recovery_blocked_reason: Option<String>,
    #[serde(default)]
    pub(in crate::application::scoped_stop) non_retryable_admission: bool,
    pub(in crate::application::scoped_stop) quota_recovery: Option<LegacyQuotaAttempt>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::application::scoped_stop) struct LegacyQuotaAttempt {
    pub(in crate::application::scoped_stop) state: String,
    pub(in crate::application::scoped_stop) reason_code: Option<String>,
}

impl LegacyAttempt {
    pub(in crate::application::scoped_stop) fn retains_workspace_session(&self) -> bool {
        self.quota_recovery.is_some() || self.in_flight()
    }

    pub(in crate::application::scoped_stop) fn in_flight(&self) -> bool {
        self.delivery_pending
            || self.state.as_deref() == Some("recovering")
            || self.admission_phase.as_deref() == Some("accepted_pending")
            || self.recovery_blocked_reason.is_some()
            || self.non_retryable_admission
            || self.quota_recovery.as_ref().is_some_and(|q| {
                q.state == "dispatching" || q.reason_code.as_deref() == Some("delivery_unknown")
            })
    }
}
