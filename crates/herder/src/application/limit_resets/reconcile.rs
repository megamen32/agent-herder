//! How a reading, an attempt and a vanished sign-in change the journal. Pure:
//! `tick` performs the requests and passes their answers in.
use super::{
    Failure, Outcome, Reset,
    journal::{Account, Journal, State},
    plan::{self, Unit},
    settings::Settings,
    usage::{self, Look, Usage},
};
use std::collections::HashSet;

const DAY: i64 = 24 * plan::HOUR;

/// The reset of this account that is spent now. Right after an attempt the
/// provider may still show the old usage, so a used-up limit counts again only
/// an hour later. An attempt without an answer is repeated sooner: it is the
/// same request.
pub fn due(journal: &Journal, id: &str, settings: &Settings, now: i64) -> Option<Unit> {
    let account = journal.accounts.get(id)?;
    let prefix = format!("{id}/");
    let just_spent = journal.claims.iter().any(|(key, claim)| {
        key.starts_with(&prefix) && claim.state != State::Refused && now - claim.last_at_ms < plan::HOUR
    });
    let early = settings.spends_exhausted(&account.provider);
    let manual_pause = journal.claims.iter().any(|(key, claim)| {
        key.starts_with(&prefix) && claim.manual && (now - claim.last_at_ms < plan::HOUR
            || claim.state == State::Unknown && now < claim.expires_ms)
    });
    plan::units(id, &account.resets, settings.lead_ms).into_iter().find(|unit| {
        let claim = journal.claims.get(&unit.key);
        let unanswered = claim.is_some_and(|claim| claim.state == State::Unknown);
        if manual_pause && !claim.is_some_and(|claim| claim.manual && !claim.state.settled()) {
            return false;
        }
        let wanted = early
            && (unanswered || !just_spent)
            && usage::exhausted(&unit.reset.window, unit.expires_ms, &account.look, now);
        plan::spend_now(unit, claim, wanted, now)
    })
}

/// Whether the limits of this account are looked up in this pass. A reset that
/// is spent anyway does not wait for it.
pub fn look_now(journal: &Journal, id: &str, settings: &Settings, costs_a_turn: bool, now: i64) -> bool {
    let Some(account) = journal.accounts.get(id) else { return false };
    if !settings.spends_exhausted(&account.provider) || due(journal, id, settings, now).is_some() {
        return false;
    }
    let next = plan::units(id, &account.resets, settings.lead_ms)
        .into_iter()
        .filter(|unit| unit.expires_ms > now)
        .find(|unit| !journal.claims.get(&unit.key).is_some_and(|claim| claim.state.settled()))
        .map(|unit| unit.expires_ms);
    usage::look_now(&account.look, costs_a_turn, next, now)
}

pub fn looked(journal: &mut Journal, id: &str, answer: Result<Usage, Failure>, now: i64) {
    let Some(account) = journal.accounts.get_mut(id) else { return };
    account.look = Look::after(&account.look, answer.map_err(|failure| failure.reason), now);
    if account.look.failure.is_none() {
        journal.told.remove(&format!("unmeasured:{id}"));
    }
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
    let listed: HashSet<String> = super::manual::units(id, &resets, lead_ms).into_iter().map(|unit| unit.key).collect();
    *account = Account {
        provider: std::mem::take(&mut account.provider),
        label: std::mem::take(&mut account.label),
        owner,
        read_at_ms: now,
        resets,
        look: std::mem::take(&mut account.look),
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
        account.look = Look::default();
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
    use crate::application::limit_resets::usage::Meter;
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
            let unit = due(&journal, "a", &Settings::default(), NOW).unwrap();
            start(&mut journal, &unit, NOW);
            finish(&mut journal, "a", &unit, Outcome::Unknown("no_answer".into()));
            assert!(due(&journal, "a", &Settings::default(), NOW).is_none(), "not again in the same pass");
            read(&mut journal, "a", 0, now);
            assert_eq!(journal.claims["a/r#1"].state, expected);
        }
    }

    /// Two uses of one grant and a used-up limit: the first is spent at once,
    /// the second waits although the provider still shows the old usage.
    #[test]
    fn a_used_up_limit_spends_one_reset_not_all() {
        let settings = Settings { when_exhausted: vec!["zai".into()], ..Settings::default() };
        let mut journal = Journal::default();
        let early = END - 72 * plan::HOUR;
        let full = || Ok(Usage { weekly: Some(Meter { used: 100., resets_at_ms: Some(END) }), session: None });
        read(&mut journal, "a", 2, early);
        assert!(due(&journal, "a", &settings, early).is_none());
        assert!(look_now(&journal, "a", &settings, false, early));
        looked(&mut journal, "a", full(), early);
        let unit = due(&journal, "a", &settings, early).unwrap();
        assert_eq!(unit.key, "a/r#2");
        assert!(due(&journal, "a", &Settings::default(), early).is_none());
        start(&mut journal, &unit, early);
        finish(&mut journal, "a", &unit, Outcome::Done);
        read(&mut journal, "a", 1, early + 5 * plan::MINUTE);
        looked(&mut journal, "a", full(), early + 5 * plan::MINUTE);
        assert!(due(&journal, "a", &settings, early + 5 * plan::MINUTE).is_none());
        let later = early + 2 * plan::HOUR;
        looked(&mut journal, "a", full(), later);
        assert_eq!(due(&journal, "a", &settings, later).unwrap().key, "a/r#1");
    }

    #[test]
    fn a_lost_early_attempt_is_repeated_without_the_hour_of_waiting() {
        let settings = Settings { when_exhausted: vec!["zai".into()], ..Settings::default() };
        let mut journal = Journal::default();
        let early = END - 72 * plan::HOUR;
        let full = || Ok(Usage { weekly: Some(Meter { used: 100., resets_at_ms: Some(END) }), session: None });
        read(&mut journal, "a", 2, early);
        looked(&mut journal, "a", full(), early);
        let unit = due(&journal, "a", &settings, early).unwrap();
        start(&mut journal, &unit, early);
        finish(&mut journal, "a", &unit, Outcome::Unknown("no_answer".into()));
        let next = early + 5 * plan::MINUTE;
        looked(&mut journal, "a", full(), next);
        assert_eq!(due(&journal, "a", &settings, next).unwrap().key, unit.key, "the same one, not the second");
    }

    /// The provider stopped answering before the first reset expired, so the
    /// journal still lists it next to one that is alive.
    #[test]
    fn an_expired_reset_does_not_stop_the_looks_for_the_next_one() {
        let settings = Settings { when_exhausted: vec!["zai".into()], ..Settings::default() };
        let mut journal = Journal::default();
        read(&mut journal, "a", 1, NOW);
        let resets = &mut journal.accounts.get_mut("a").unwrap().resets;
        resets.push(Reset { id: "later".into(), expires_at_ms: Some(END + 9 * DAY), ..resets[0].clone() });
        assert!(look_now(&journal, "a", &settings, false, END + plan::MINUTE));
        assert!(!look_now(&journal, "a", &settings, false, END + 9 * DAY));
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
