//! Optional native background-command cleanup, separate from a turn receipt.
use super::*;
use crate::application::reconcile::ReceiptBinding;
use serde_json::Value;

pub type BackgroundCommandStop = dyn Fn(&SessionAddress) -> BackgroundCommands + Send + Sync;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundCommands {
    NoneObserved,
    StillRunning(usize),
    Unverified,
    Unsupported,
}

impl BackgroundCommands {
    pub fn receipt(self) -> Value {
        match self {
            Self::NoneObserved => json!({
                "state":"none_running_observed",
                "limitation":"A result already being delivered may still wake the session; new background jobs are not blocked."
            }),
            Self::StillRunning(count) => json!({
                "state":"still_running","count":count,
                "warning":"Background commands are still running and may wake this session."
            }),
            Self::Unverified => json!({
                "state":"unverified",
                "warning":"Could not verify that background commands stopped; they may still wake this session."
            }),
            Self::Unsupported => json!({
                "state":"unsupported",
                "warning":"The native instance does not advertise quiet cancellation; background commands may still run."
            }),
        }
    }
}

impl<C> ScopedStopApplication<C> {
    pub(super) fn stop_background_commands(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        request_key: &str,
        expected: Option<&str>,
        control: &BackgroundCommandStop,
    ) -> Result<BackgroundCommands, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let (address, generation) =
            self.authority
                .resolve_session(identity, &self.grants, session, &self.instance)?;
        let (_gate, writer) = self.authority.lock_wait()?;
        let conn = writer.connection();
        let binding = ReceiptBinding {
            intent_id: "",
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key,
            address: &address,
        };
        if !crate::application::scoped_stop::scope_identity_valid(
            conn,
            &binding,
            &generation,
            &self.authority.generation,
        )? {
            return Err(GateError::Invalid);
        }
        let held = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='session:'||?1 AND released_at IS NULL)",
            [&session.0],
            |r| r.get::<_, bool>(0),
        ).map_err(|_| GateError::Store)?;
        let superseded = match expected {
            Some(key) => delivery_superseded_at(conn, &principal.id.0, session, key)?,
            None => false,
        };
        if !held || superseded {
            return Err(GateError::Invalid);
        }
        Ok(control(&address))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_observed_clear_jobs_have_no_warning() {
        let cases = [
            (
                BackgroundCommands::NoneObserved,
                "none_running_observed",
                false,
            ),
            (BackgroundCommands::StillRunning(2), "still_running", true),
            (BackgroundCommands::Unverified, "unverified", true),
            (BackgroundCommands::Unsupported, "unsupported", true),
        ];
        for (status, state, warning) in cases {
            let receipt = status.receipt();
            assert_eq!(receipt["state"], state);
            assert_eq!(receipt["warning"].is_string(), warning);
        }
        assert_eq!(BackgroundCommands::StillRunning(2).receipt()["count"], 2);
        assert!(BackgroundCommands::NoneObserved.receipt()["limitation"].is_string());
    }
}
