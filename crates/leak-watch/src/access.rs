//! When to tell the owner that the check itself does not work.

use std::time::Duration;

/// A short outage of GitHub or the network is not worth a message: missed pushes are checked afterwards.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// When the rounds began to fail.
    failing: Option<Duration>,
    told: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tell {
    Lost,
    Back,
}

/// A round fails if GitHub refused any account's list, given as (account, reason).
pub fn outcome(refused: &[(String, String)]) -> Result<(), String> {
    if refused.is_empty() {
        return Ok(());
    }
    let why: Vec<_> = refused.iter().map(|(account, why)| format!("{account}: {}", why.trim())).collect();
    Err(format!("GitHub не дал список репозиториев, они не проверены. {}", why.join("; ")))
}

impl Access {
    /// What follows from one more round, and what to say. Keep the old value if the message was not delivered.
    pub fn after(self, ok: bool, now: Duration) -> (Access, Option<Tell>) {
        if ok {
            return (Access::default(), self.told.then_some(Tell::Back));
        }
        let since = self.failing.unwrap_or(now);
        let lost = !self.told && now.saturating_sub(since) >= PATIENCE;
        (Access { failing: Some(since), told: self.told || lost }, lost.then_some(Tell::Lost))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_round_fails_if_any_account_was_refused_and_names_each() {
        let refused = |names: &[&str]| names.iter().map(|n| (n.to_string(), "401\n".to_string())).collect::<Vec<_>>();
        assert_eq!(outcome(&[]), Ok(()));
        assert!(outcome(&refused(&["one"])).unwrap_err().ends_with(". one: 401"));
        assert!(outcome(&refused(&["one", "two"])).unwrap_err().ends_with(". one: 401; two: 401"));
    }

    #[test]
    fn tells_once_after_a_while_and_once_when_it_is_back() {
        let mut access = Access::default();
        let mut said = Vec::new();
        for (minute, ok) in [(0, true), (1, false), (5, true), (6, false), (20, false), (21, false), (50, false), (51, true), (52, true)] {
            let (next, tell) = access.after(ok, Duration::from_secs(minute * 60));
            access = next;
            said.extend(tell.map(|t| (minute, t)));
        }
        assert_eq!(said, [(21, Tell::Lost), (51, Tell::Back)]);
    }

    #[test]
    fn an_undelivered_message_is_said_again() {
        let (failing, _) = Access::default().after(false, Duration::ZERO);
        let late = Duration::from_secs(3600);
        assert_eq!(failing.after(false, late).1, Some(Tell::Lost));
        assert_eq!(failing.after(false, late * 2).1, Some(Tell::Lost));
    }
}
