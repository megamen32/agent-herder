use super::*;
use crate::application::limit_resets::{Reset, journal::{Account, Claim}};
use serde_json::Value;

const END: i64 = 1_798_387_199_000;

fn journal(failure: Option<&str>, since: i64, claim: Option<Claim>) -> Journal {
    let reset = Reset { id: "a".into(), window: "weekly".into(), left: 1, expires_at_ms: Some(END), claim: Value::Null };
    let account = Account {
        label: "Z.AI (second)".into(),
        failure: failure.map(str::to_owned),
        failing_since_ms: failure.map(|_| since),
        resets: vec![reset],
        ..Account::default()
    };
    let mut journal = Journal::default();
    journal.accounts.insert("acc".into(), account);
    journal.claims.extend(claim.map(|claim| ("acc/a#1".to_owned(), claim)));
    journal
}

fn keys(journal: &Journal, now: i64) -> Vec<(String, bool)> {
    pending(journal, &Settings::default(), now).into_iter().map(|letter| (letter.key, letter.important)).collect()
}

#[test]
fn a_new_reset_is_announced_once_with_its_time() {
    let mut journal = journal(None, 0, None);
    let letters = pending(&journal, &Settings::default(), END - 3 * DAY);
    assert_eq!(letters.len(), 1);
    assert_eq!(
        letters[0].text,
        "Z.AI (second): есть недельный сброс, сгорает 27.12 18:59 МСК. Применю сам 27.12 17:59 МСК."
    );
    journal.told.insert(letters[0].key.clone(), 0);
    assert!(pending(&journal, &Settings::default(), END - 3 * DAY).is_empty());
}

#[test]
fn trouble_and_a_lost_reset_are_important() {
    let claim = |state| Some(Claim { state, detail: "auth".into(), ..Claim::default() });
    let near = END - HOUR / 2;
    let refused = journal(None, 0, claim(State::Refused));
    assert!(keys(&refused, near).contains(&("trouble:acc/a#1".into(), true)));
    assert_eq!(keys(&refused, END), [("missed:acc/a#1".into(), true)]);
    assert!(pending(&refused, &Settings::default(), END)[0].text.contains("применить не удалось: вход устарел"));
    assert!(pending(&journal(None, 0, claim(State::Unknown)), &Settings::default(), END)[0].text.contains("неизвестно"));
    assert_eq!(keys(&journal(None, 0, claim(State::Done)), near), [("done:acc/a#1".into(), false)]);
    assert_eq!(keys(&journal(None, 0, claim(State::Gone)), near), [("gone:acc/a#1".into(), true)]);
}

#[test]
fn an_unreadable_account_is_reported_when_it_matters() {
    let now = END - 10 * DAY;
    let has = |journal: &Journal, now, key: &str| keys(journal, now).iter().any(|(found, _)| found == key);
    assert!(!has(&journal(Some("rate_limited"), now, None), now, "unread:acc:rate_limited"));
    assert!(has(&journal(Some("rate_limited"), now - BLIND, None), now, "unread:acc:rate_limited"));
    let mut unmeasured = journal(None, 0, None);
    unmeasured.accounts.get_mut("acc").unwrap().look =
        crate::application::limit_resets::usage::Look::after(&Default::default(), Err("no_answer".into()), now);
    assert!(!has(&unmeasured, now, "unmeasured:acc"));
    assert!(has(&unmeasured, now + HOUR, "unmeasured:acc"));
    assert!(has(&journal(Some("login_required"), now, None), now, "unread:acc:login_required"));
    assert!(has(&journal(Some("rate_limited"), END - DAY, None), END - DAY, "blind:acc/a#1"));
}

/// The CLI renews a Claude access token by itself at its next start: the owner
/// has nothing to do, so nothing is sent, however long it lasts.
#[test]
fn a_sign_in_the_cli_renews_by_itself_is_never_a_letter() {
    let now = END - 10 * DAY;
    let mut renewing = journal(Some("access_renewing"), now - 3 * BLIND, None);
    renewing.accounts.get_mut("acc").unwrap().look =
        crate::application::limit_resets::usage::Look::after(&Default::default(), Err("access_renewing".into()), now - 2 * HOUR);
    for at in [now, END - DAY] {
        let sent: Vec<_> = keys(&renewing, at).into_iter().filter(|(key, _)| !key.starts_with("found:")).collect();
        assert!(sent.is_empty(), "{sent:?}");
    }
    assert!(!needs_owner("access_renewing"));
    assert!(!reason("access_renewing").contains("войти"));
}
