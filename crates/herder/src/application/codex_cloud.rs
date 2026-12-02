//! Codex Cloud state as observed through the official CLI.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Running,
    Completed,
    Failed,
}

impl Status {
    pub fn from_cli(stdout: &str) -> Option<Self> {
        let (label, _) = stdout
            .lines()
            .next()?
            .trim()
            .strip_prefix('[')?
            .split_once("] ")?;
        match label {
            "PENDING" | "QUEUED" => Some(Self::Pending),
            "RUNNING" | "IN_PROGRESS" => Some(Self::Running),
            "READY" | "APPLIED" | "COMPLETED" => Some(Self::Completed),
            "ERROR" | "FAILED" | "CANCELLED" => Some(Self::Failed),
            _ => None,
        }
    }

    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// Unknown observations preserve the last known state; terminal states are final.
pub fn transition(current: Status, observation: Option<Status>) -> Status {
    match (current, observation) {
        (Status::Completed | Status::Failed, _) | (Status::Running, Some(Status::Pending)) => {
            current
        }
        (_, next) => next.unwrap_or(current),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_status_and_unknown_observations() {
        assert_eq!(
            Status::from_cli("[READY] Add docs\n+1/-0 • 1 file"),
            Some(Status::Completed)
        );
        assert_eq!(Status::from_cli("[APPLIED] Done"), Some(Status::Completed));
        assert_eq!(
            Status::from_cli("[ERROR] Build failed"),
            Some(Status::Failed)
        );
        assert_eq!(Status::from_cli("[PENDING] Start"), Some(Status::Pending));
        assert_eq!(transition(Status::Running, None), Status::Running);
        assert_eq!(
            transition(Status::Running, Some(Status::Pending)),
            Status::Running
        );
        assert_eq!(
            transition(Status::Completed, Some(Status::Failed)),
            Status::Completed
        );
        assert_eq!(Status::from_cli("network timed out"), None);
    }
}
