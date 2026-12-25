//! How a reading, an attempt and a vanished sign-in change the journal. Pure:
//! `tick` performs the requests and passes their answers in.
use super::{
    Failure, Outcome, Reset,
    journal::{Account, Journal},
    plan::{self, Unit},
};
use std::collections::HashSet;

const DAY: i64 = 24 * plan::HOUR;

/// The reset of this account that is spent now.
pub fn due(journal: &Journal, id: &str, lead_ms: i64, now: i64) -> Option<Unit> {
    plan::units(id, &journal.accounts.get(id)?.resets, lead_ms)
        .into_iter()
        .find(|unit| plan::spend_now(unit, journal.claims.get(&unit.key), now))
}

/// Records what a reading told. `known_as` is the provider and the label.
pub fn learn(
    journal: &mut Journal,
    id: &str,
    known_as: (&str, &str),
    answer: Result<(Vec<Reset>, Option<String>), Failure>,
    lead_ms: i64,
    now: i64,
) {
    let account = journal.accounts.entry(id.to_owned()).or_default();
    account.provider = known_as.0.into();
    account.label = known_as.1.into();
    let (resets, owner) = match answer {
        Ok(read) => read,
        Err(failure) => return failed(account, &failure, now),
    };
    let listed: HashSet<String> = plan::units(id, &resets, lead_ms).into_iter().map(|unit| unit.key).collect();
    *account = Account {
        provider: std::mem::take(&mut account.provider),
        label: std::mem::take(&mut account.label),
        owner,
        read_at_ms: now,
        resets,
        ..Account::default()
    };
    // The next failure is news again.
    let unread = format!("unread:{id}:");
    journal.told.retain(|key, _| !key.starts_with(&unread));
    let prefix = format!("{id}/");
    for (key, claim) in journal.claims.iter_mut().filter(|(key, _)| key.starts_with(&prefix)) {
        plan::settle_missing(claim, listed.contains(key), now);
    }
}

fn failed(account: &mut Account, failure: &Failure, now: i64) {
    account.retry_at_ms = plan::retry_at(failure, account.failures, now);
    account.failures += 1;
    account.failing_since_ms.get_or_insert(now);
    account.failure = Some(failure.reason.clone());
}

/// Two keys of one account hold the same resets: the later one is dropped.
pub fn first_of_owner(journal: &mut Journal, id: &str, owners: &mut HashSet<String>) -> bool {
    let owner = journal.accounts.get(id).and_then(|account| account.owner.clone());
    let first = owner.is_none_or(|owner| owners.insert(owner));
    if !first {
        journal.accounts.remove(id);
    }
    first
}

/// Notes the attempt and returns the id of its request.
pub fn start(journal: &mut Journal, unit: &Unit, now: i64) -> String {
    let claim = plan::started(journal.claims.get(&unit.key), unit.expires_ms, now);
    let request = plan::request_id(&unit.key, claim.refusals);
    journal.claims.insert(unit.key.clone(), claim);
    request
}

/// Notes the answer; the next pass reads what is left.
pub fn finish(journal: &mut Journal, id: &str, unit: &Unit, outcome: Outcome) {
    if let Some(claim) = journal.claims.get_mut(&unit.key) {
        *claim = plan::answered(std::mem::take(claim), outcome);
    }
    if let Some(account) = journal.accounts.get_mut(id) {
        account.read_at_ms = 0;
    }
}

/// An account whose sign-in vanished stays while it holds a reset that can
/// still burn, so that the owner hears of it. Old records go.
pub fn forget(journal: &mut Journal, known: &HashSet<&str>, now: i64) {
    journal.accounts.retain(|id, account| {
        if known.contains(id.as_str()) {
            return true;
        }
        failed(account, &Failure::new("login_missing"), now);
        account.resets.iter().any(|reset| reset.expires_at_ms.is_some_and(|at| at > now - DAY))
    });
    journal.claims.retain(|_, claim| now - claim.last_at_ms < 120 * DAY);
    journal.told.retain(|_, at| now - *at < 120 * DAY);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::limit_resets::journal::State;
    use serde_json::Value;

    const END: i64 = 1_798_387_199_000;
    const NOW: i64 = END - plan::HOUR / 2;

    fn read(journal: &mut Journal, id: &str, left: u32, now: i64) {
        let reset = Reset { id: "r".into(), window: "full".into(), left, expires_at_ms: Some(END), claim: Value::Null };
        let resets = if left > 0 { vec![reset] } else { vec![] };
        learn(journal, id, ("zai", "Z.AI"), Ok((resets, Some("customer".into()))), plan::HOUR, now);
    }

    #[test]
    fn a_lost_answer_is_settled_by_a_reading_before_the_expiry_only() {
        for (now, expected) in [(NOW + 1, State::Done), (END, State::Unknown)] {
            let mut journal = Journal::default();
            read(&mut journal, "a", 1, NOW);
            let unit = due(&journal, "a", plan::HOUR, NOW).unwrap();
            start(&mut journal, &unit, NOW);
            finish(&mut journal, "a", &unit, Outcome::Unknown("no_answer".into()));
            assert!(due(&journal, "a", plan::HOUR, NOW).is_none(), "not again in the same pass");
            read(&mut journal, "a", 0, now);
            assert_eq!(journal.claims["a/r#1"].state, expected);
        }
    }

    #[test]
    fn a_failed_reading_keeps_the_resets_and_a_good_one_clears_the_failure() {
        let mut journal = Journal::default();
        read(&mut journal, "a", 1, NOW);
        journal.told.insert("unread:a:auth".into(), NOW);
        learn(&mut journal, "a", ("zai", "Z.AI"), Err(Failure::new("auth")), plan::HOUR, NOW);
        assert_eq!((journal.accounts["a"].resets.len(), journal.accounts["a"].failures), (1, 1));
        assert_eq!(journal.told.len(), 1);
        read(&mut journal, "a", 1, NOW);
        assert_eq!(journal.accounts["a"].failure, None);
        assert!(journal.told.is_empty());
    }

    #[test]
    fn a_second_key_of_one_account_is_dropped() {
        let (mut journal, mut owners) = (Journal::default(), HashSet::new());
        read(&mut journal, "a", 1, NOW);
        read(&mut journal, "b", 1, NOW);
        assert!(first_of_owner(&mut journal, "a", &mut owners));
        assert!(!first_of_owner(&mut journal, "b", &mut owners));
        assert_eq!(journal.accounts.keys().collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn a_vanished_sign_in_is_kept_while_its_reset_can_burn() {
        let mut journal = Journal::default();
        read(&mut journal, "holds", 1, NOW);
        read(&mut journal, "empty", 0, NOW);
        forget(&mut journal, &HashSet::new(), NOW);
        assert_eq!(journal.accounts.len(), 1);
        assert_eq!(journal.accounts["holds"].failure.as_deref(), Some("login_missing"));
        forget(&mut journal, &HashSet::new(), END + DAY);
        assert!(journal.accounts.is_empty());
    }
}
