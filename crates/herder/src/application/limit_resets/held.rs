//! What a held reset means for the limit bars: the next one herder spends
//! ends the period of the window it refills before the provider's date; one it
//! will not spend leaves that date and is said aloud. Pure: the journal, the
//! settings and `now` are arguments; `read` is the only effect.
use super::{
    journal::{Account, Journal},
    plan::{self, Unit},
    settings::Settings,
};
use crate::{adapters::quota_providers::model_plan, application::coordination::limit_board};
use serde_json::{Value, json};

/// Why a held reset stays unspent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unspent {
    Off,
    SignIn,
}

impl Unspent {
    pub fn code(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SignIn => "sign_in",
        }
    }
}

/// Edge: read the host settings and distinguish an unavailable journal from an empty one.
pub fn read() -> (Option<Journal>, Settings) {
    let settings = super::settings::load();
    let journal = super::journal::path()
        .ok_or_else(|| std::io::Error::other("journal path is unknown"))
        .and_then(|path| super::journal::load(&path));
    let journal = match journal {
        Ok(journal) => Some(journal),
        Err(error) => {
            crate::qlog!("held resets: keeping existing limit annotations; cannot read journal: {error}");
            None
        }
    };
    (journal, settings)
}

/// Whether a reset refills a window of this kind. `full`: any window.
fn refills(reset: &str, kind: &str) -> bool {
    match reset {
        "full" => true,
        "weekly" | "model" => kind == "weekly",
        "session" => kind == "session",
        _ => false,
    }
}

/// A sign-in that is gone lets nothing be spent; other failures may pass.
fn sign_in_gone(account: &Account) -> bool {
    account.failure.as_deref().is_some_and(|why| matches!(why, "login_missing" | "login_expired" | "login_required" | "auth"))
}

/// The reset of account `id` that herder spends next among those refilling a
/// window of `kind`: the unit, and why it is not spent (`None`: it will be).
/// None: no such reset is held any more.
pub fn next(journal: &Journal, id: &str, settings: &Settings, kind: &str, now: i64) -> Option<(Unit, Option<Unspent>)> {
    let account = journal.accounts.get(id)?;
    let unit = plan::units(id, &account.resets, settings.lead_ms)
        .into_iter()
        .filter(|unit| unit.expires_ms > now && refills(&unit.reset.window, kind))
        .find(|unit| !journal.claims.get(&unit.key).is_some_and(|claim| claim.state.settled()))?;
    let unspent =
        if !settings.enabled { Some(Unspent::Off) } else if sign_in_gone(account) { Some(Unspent::SignIn) } else { None };
    Some((unit, unspent))
}

/// The same account under another prefix: `zai-<hash>` and `key-<hash>`.
fn same_key(a: &str, b: &str) -> bool {
    match (a.split_once('-'), b.split_once('-')) {
        (Some((_, a)), Some((_, b))) => !a.is_empty() && a == b,
        _ => false,
    }
}

fn measured(row: &Value) -> bool {
    row["windows"].as_array().is_some_and(|w| !w.is_empty())
}

/// A button requires a matching identity, not merely two lists of the same size.
pub(crate) fn exact<'a>(journal: &'a Journal, provider: &str, row: &Value) -> Option<(&'a str, &'a Account)> {
    let backend = row["backend_id"].as_str().unwrap_or(provider);
    let linked = row["reset_identity"].as_str();
    let mut matching = journal.accounts.iter().filter(|(id, account)| {
        model_plan(&format!("{}/x", account.provider)) == provider
            && (linked == Some(id.as_str()) || backend == id.as_str() || same_key(id, backend))
    });
    let (id, account) = matching.next()?;
    matching.next().is_none().then_some((id.as_str(), account))
}

/// Notes on the windows of the plan readings what a held reset changes:
/// `spend_at` (unix seconds) when herder spends one before the window refills
/// by itself, `spend_why` while one is held that will not be spent; notes
/// that no longer hold are removed. Without a readable journal, keep existing
/// notes. A journal account is found by its id, by its key under another prefix,
/// or as the one account holding a reset beside the one account that was read.
pub fn attach(plans: &mut Value, journal: Option<&Journal>, settings: &Settings, now: i64) {
    let Some(journal) = journal else { return };
    for plan in plans.as_array_mut().into_iter().flatten() {
        let Some(provider) = plan["provider"].as_str().map(str::to_owned) else { continue };
        let accounts: Vec<&str> = journal
            .accounts
            .iter()
            .filter(|(_, account)| model_plan(&format!("{}/x", account.provider)) == provider)
            .map(|(id, _)| id.as_str())
            .collect();
        let holding: Vec<&str> = accounts.iter().copied().filter(|id| !journal.accounts[*id].resets.is_empty()).collect();
        // `read`: how many of the rows were measured. The one account that was
        // read, when it is the only one, holds the resets of the one that holds any.
        let note = |row: &mut Value, read: usize| {
            let known = exact(journal, &provider, row).map(|(id, _)| id)
                .or_else(|| (read == 1 && measured(row) && holding.len() == 1).then(|| holding[0]));
            // What an earlier look noted may no longer hold.
            for w in row["windows"].as_array_mut().into_iter().flatten() {
                if let Some(object) = w.as_object_mut() {
                    object.remove("spend_at");
                    object.remove("spend_why");
                }
            }
            let Some(known) = known else { return };
            for w in row["windows"].as_array_mut().into_iter().flatten() {
                let Some(kind) = limit_board::kind(w) else { continue };
                let Some((unit, unspent)) = next(journal, known, settings, &kind, now * 1000) else { continue };
                // A spend after the window refilled by itself changes nothing here.
                if w["reset_at"].as_i64().is_some_and(|reset| unit.due_ms >= reset * 1000) {
                    continue;
                }
                let (field, value) = match unspent {
                    Some(why) => ("spend_why", json!(why.code())),
                    None => ("spend_at", json!(unit.due_ms / 1000)),
                };
                if let Some(object) = w.as_object_mut() {
                    object.insert(field.into(), value);
                }
            }
        };
        let own = measured(plan);
        let rows = plan["accounts"].as_array_mut().filter(|rows| !rows.is_empty() && (!own || rows.iter().any(measured)));
        let Some(rows) = rows else {
            note(plan, 1);
            continue;
        };
        let read = rows.iter().filter(|row| measured(row)).count();
        for row in rows {
            note(row, read);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adapters::limit_resets::minimax,
        application::{
            account_names::Names,
            coordination::limit_board,
            limit_resets::{Failure, Reset, journal::Claim, journal::State, reconcile},
        },
    };
    use std::collections::BTreeMap;

    /// MiniMax on 30.12.2026: the cards as MiniMax answered at 13:36:32Z, and
    /// the weekly window as read before and after the owner pressed the first
    /// card by hand at 18:59:40Z (then 2 % used, the week ends 06.01 18:59:40Z).
    const CARDS: &str = r#"{"cards":[{"card_id":"3245383","expire_time":1798677387577,"source_type":2,"out_biz_no":"b1"},
        {"card_id":"3281294","expire_time":1799198222118,"source_type":2,"out_biz_no":"b2"}],"total":2,"base_resp":{"status_code":0}}"#;
    const SECOND: &str = r#"{"cards":[{"card_id":"3281294","expire_time":1799198222118,"source_type":2,"out_biz_no":"b2"}],"total":1,"base_resp":{"status_code":0}}"#;
    const READ_AT: i64 = 1_798_637_792_000;
    const WEEK_BEFORE: i64 = 1_799_134_345;
    const WEEK_AFTER: i64 = 1_799_261_980;
    /// An hour before each card burns.
    const FIRST_SPEND: i64 = 1_798_673_787;
    const SECOND_SPEND: i64 = 1_799_194_622;

    fn settings(enabled: bool) -> Settings {
        Settings { enabled, ..Settings::default() }
    }

    fn journal(body: &str, read_at: i64, settings: &Settings) -> Journal {
        let mut journal = Journal::default();
        let answer = minimax::parse(&serde_json::from_str(body).unwrap()).map(|reading| (reading.resets, reading.owner));
        reconcile::learn(&mut journal, "minimax", ("minimax", "MiniMax"), answer, settings.lead_ms, read_at);
        journal
    }

    fn plans(used: i64, reset_at: i64) -> Value {
        json!([{"provider":"minimax","accounts":[{"backend_id":"key-3e07b32fd5bac807",
            "windows":[{"window":"weekly","used_percent":used,"reset_at":reset_at}]}]}])
    }

    /// The week bar of MiniMax as the page «Лимиты» shows it.
    fn week(plans: &Value, journal: &Journal, settings: &Settings, now: i64) -> Value {
        let mut plans = plans.clone();
        attach(&mut plans, Some(journal), settings, now);
        limit_board::board(&plans, &Value::Null, &BTreeMap::new(), &[], &Names::default(), now)["subscriptions"][0]["windows"][0]
            .clone()
    }

    #[test]
    fn the_mark_reaches_the_end_when_the_held_reset_is_spent() {
        let on = settings(true);
        let before = plans(100, WEEK_BEFORE);
        let cards = journal(CARDS, READ_AT, &on);
        // The first card burns at 31.12 00:36:27Z, so herder spends it an hour before.
        let bar = week(&before, &cards, &on, FIRST_SPEND);
        assert_eq!(bar["passedPercent"], 100.);
        assert_eq!(bar["caption"], "Сейчас: 1 дн 16 ч из 1 дн 16 ч · сброс 31 декабря, сгорает");
        assert_eq!(bar["endAt"], FIRST_SPEND);
        // A reset pressed by hand starts the week anew; the second card cuts that one too.
        let cards = journal(SECOND, 1_798_659_605_000, &on);
        let after = week(&plans(2, WEEK_AFTER), &cards, &on, WEEK_AFTER - 7 * 86400 + 800);
        assert_eq!(after["passedPercent"], 0.1);
        assert_eq!(after["caption"], "Сейчас: 13 мин из 6 дн 5 ч · сброс 6 января, сгорает");
        assert_eq!(week(&plans(2, WEEK_AFTER), &cards, &on, SECOND_SPEND)["passedPercent"], 100.);
    }

    #[test]
    fn without_a_reset_the_week_runs_to_the_providers_date() {
        let on = settings(true);
        let before = plans(100, WEEK_BEFORE);
        // 31.12 02:36:27Z: the first card burned two hours ago, the second one outlives the week.
        let later = FIRST_SPEND + 2 * 3600;
        for journal in [Journal::default(), journal(CARDS, READ_AT, &on)] {
            let bar = week(&before, &journal, &on, later);
            assert_eq!(bar["passedPercent"], 25.);
            assert_eq!(bar["caption"], "Сейчас: 2-й день из 7");
            assert_eq!((bar["endAt"].clone(), bar["note"].clone()), (json!(WEEK_BEFORE), Value::Null));
        }
        let own = week(&before, &Journal::default(), &on, WEEK_BEFORE - 60);
        assert_eq!(own["passedPercent"], 100.);
    }

    #[test]
    fn only_a_reset_herder_will_spend_moves_the_mark() {
        let on = settings(true);
        let before = plans(100, WEEK_BEFORE);
        // Off: the card burns and the page says so.
        let off = week(&before, &journal(CARDS, READ_AT, &on), &settings(false), FIRST_SPEND);
        assert_eq!((off["passedPercent"].clone(), off["note"].clone()), (json!(23.8), json!("Сброс сгорит: автосброс лимитов выключен")));
        // A sign-in that is gone spends nothing.
        let mut gone = journal(CARDS, READ_AT, &on);
        reconcile::learn(&mut gone, "minimax", ("minimax", "MiniMax"), Err(Failure::new("login_expired")), on.lead_ms, READ_AT + 1);
        let lost = week(&before, &gone, &on, FIRST_SPEND);
        assert_eq!((lost["passedPercent"].clone(), lost["note"].clone()), (json!(23.8), json!("Сброс сгорит: вход в аккаунт не работает")));
        assert!(week(&before, &Journal::default(), &on, FIRST_SPEND)["note"].is_null());
    }

    #[test]
    fn held_resets_cut_the_time_in_turn() {
        let on = settings(true);
        let mut cards = journal(CARDS, READ_AT, &on);
        let (unit, unspent) = next(&cards, "minimax", &on, "weekly", READ_AT).unwrap();
        assert_eq!((unit.key.as_str(), unit.due_ms / 1000, unspent), ("minimax/3245383#1", FIRST_SPEND, None));
        // Spent: the next one is the second card.
        cards.claims.insert(unit.key, Claim { state: State::Done, ..Claim::default() });
        let (unit, _) = next(&cards, "minimax", &on, "weekly", READ_AT).unwrap();
        assert_eq!((unit.key.as_str(), unit.due_ms / 1000), ("minimax/3281294#1", SECOND_SPEND));
        // A week that refills after the spend carries it; a window refilling by itself before is left alone.
        let mut both = plans(100, WEEK_AFTER);
        both[0]["accounts"][0]["windows"].as_array_mut().unwrap().push(json!({"window":"interval","used_percent":2,"reset_at":READ_AT / 1000 + 3600}));
        attach(&mut both, Some(&cards), &on, READ_AT / 1000);
        let windows = &both[0]["accounts"][0]["windows"];
        assert_eq!((windows[0]["spend_at"].clone(), windows[1]["spend_at"].is_null()), (json!(SECOND_SPEND), true));
    }

    #[test]
    fn an_unavailable_journal_leaves_held_reset_annotations_untouched() {
        let mut plans = plans(100, WEEK_BEFORE);
        let windows = plans[0]["accounts"][0]["windows"].as_array_mut().unwrap();
        windows[0]["spend_at"] = json!(FIRST_SPEND);
        windows.push(json!({"window": "session", "reset_at": WEEK_BEFORE, "spend_why": "off"}));
        let before = plans.clone();

        attach(&mut plans, None, &settings(true), READ_AT / 1000);

        assert_eq!(plans, before);
    }

    #[test]
    fn notes_that_no_longer_hold_are_removed() {
        let mut plans = plans(100, WEEK_BEFORE);
        let window = &mut plans[0]["accounts"][0]["windows"][0];
        window["spend_at"] = json!(FIRST_SPEND);
        window["spend_why"] = json!("off");
        // A successfully read, empty journal leaves the provider's date alone.
        attach(&mut plans, Some(&Journal::default()), &settings(true), READ_AT / 1000);
        let window = &plans[0]["accounts"][0]["windows"][0];
        assert!(window["spend_at"].is_null() && window["spend_why"].is_null(), "{window}");
    }

    #[test]
    fn an_account_is_found_by_its_key_under_another_prefix() {
        let on = settings(true);
        let mut cards = Journal::default();
        let reset = Reset { id: "WEEK-16".into(), window: "weekly".into(), left: 1, expires_at_ms: Some(FIRST_SPEND * 1000 + 3_600_000), claim: Value::Null };
        reconcile::learn(&mut cards, "zai-283000b108bafeeb", ("zai", "Z.AI"), Ok((vec![reset], None)), on.lead_ms, READ_AT);
        let mut plans = json!([{"provider":"glm","accounts":[
            {"backend_id":"key-283000b108bafeeb","windows":[{"window":"CREDIT_LIMIT","limit_window_seconds":604800,"used_percent":51,"reset_at":WEEK_BEFORE}]},
            {"backend_id":"key-cfc59ed253d2542c","windows":[{"window":"CREDIT_LIMIT","limit_window_seconds":604800,"used_percent":16,"reset_at":WEEK_BEFORE}]}]}]);
        attach(&mut plans, Some(&cards), &on, READ_AT / 1000);
        assert_eq!(plans[0]["accounts"][0]["windows"][0]["spend_at"], FIRST_SPEND);
        assert!(plans[0]["accounts"][1]["windows"][0]["spend_at"].is_null());
    }
}
