use super::*;
use crate::local_owner::owner_refresh::{plan::Seat, seat::SeatInfo};
use serde_json::{Value, json};

fn owner(extra: Value) -> OwnerProfile {
    let mut value = json!({"principal":"p","node":"n","instance":"i","executable":"/r/runner","code_home":"/h","cwd":"/h"});
    value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    serde_json::from_value(value).unwrap()
}

/// The seat of a healthy owner that herder serves itself, without an AHAP client.
fn native_seat(owner: &OwnerProfile) -> Seat {
    let info = SeatInfo { ahap_runner: runs_ahap(owner), ..SeatInfo::default() };
    Seat {
        instance: owner.instance.clone(),
        principal: owner.principal.clone(),
        fingerprint: Some("f".into()),
        launch: None,
        available: true,
        runner: info.runner(),
        reason: None,
    }
}

fn wanted(owner: &OwnerProfile) -> Wanted {
    Wanted {
        instance: owner.instance.clone(),
        principal: owner.principal.clone(),
        fingerprint: "f".into(),
        launch: launch_of(owner),
        needs_claim: true,
    }
}

#[test]
fn an_owner_served_inside_herder_is_kept_even_when_its_profile_still_names_a_script() {
    let codex_env = json!({"AHAP_CODEX_BIN":"/c","CODEX_HOME":"/h","AHAP_CODEX_CWD":"/h"});
    let cases = [
        // server-100, 25.12: codex-local was shown as failed, "owner has no AHAP runner".
        ("codex with an old script", json!({"kind":"codex","ahap_script":"/old/adapter.js","ahap_env":codex_env})),
        ("codex", json!({"kind":"codex","ahap_env":codex_env})),
        ("opencode over http", json!({"kind":"opencode","ahap_base_url":"http://127.0.0.1:1"})),
    ];
    for (name, extra) in cases {
        let owner = owner(extra);
        assert_eq!(plan::plan(&[native_seat(&owner)], &[wanted(&owner)]), vec![("i".to_owned(), Action::Keep)], "{name}");
        assert!(!runs_ahap(&owner), "{name}");
    }
}

/// The production claim adds recovery rights to the profile in memory only (herder-http
/// production.rs). A rebuild from the file would lose them, so such an owner waits for a restart.
#[test]
fn a_native_owner_that_failed_at_start_is_not_rebuilt_from_its_file() {
    let owner = owner(json!({"kind":"codex","ahap_script":"/old/adapter.js",
        "ahap_env":{"AHAP_CODEX_BIN":"/c","CODEX_HOME":"/h","AHAP_CODEX_CWD":"/h"}}));
    let down = Seat { available: false, reason: Some("no socket".into()), ..native_seat(&owner) };
    let rows = plan::plan(&[down], &[wanted(&owner)]);
    assert_eq!(rows, vec![("i".to_owned(), Action::Keep)]);
    assert_eq!(
        settle::row_state(&rows[0].1, false, Some("no socket"), None),
        (State::Failed, Some("no socket".to_owned()))
    );
}

#[test]
fn down_native_claim_seat_reports_restart_hint_without_changing_action_or_reason() {
    let owner = owner(json!({"kind":"codex","ahap_script":"/old/adapter.js",
        "ahap_env":{"AHAP_CODEX_BIN":"/c","CODEX_HOME":"/h","AHAP_CODEX_CWD":"/h"}}));
    let native = native_seat(&owner);
    let down = Seat { available: false, reason: Some("no socket".into()), ..native.clone() };
    let claim = wanted(&owner);
    let memory = Memory {
        failures: Default::default(), outcomes: Default::default(), busy: Default::default(),
        shown: Default::default(), last_document: None,
    };
    for (seat, want, expected_action, expected_state, restart_required) in [
        (down.clone(), claim.clone(), Action::Keep, "failed", true),
        (native, claim.clone(), Action::Keep, "current", false),
        (down.clone(), Wanted { needs_claim: false, ..claim.clone() }, Action::Keep, "failed", false),
        (Seat { runner: plan::Runner::Swappable, ..down }, claim, Action::Reconnect, "updating", false),
    ] {
        let actions = plan::plan(std::slice::from_ref(&seat), std::slice::from_ref(&want));
        assert_eq!(actions, vec![("i".into(), expected_action)]);
        let entries = vec![("i".into(), want, std::path::PathBuf::from("/fixture.json"))];
        let table = status_table(&actions, &[seat], &entries, &memory, 7, &Default::default());
        let document = status::document(&table.rows, &[]);
        let row = &document["instances"][0];
        assert_eq!(row["state"], expected_state);
        if restart_required {
            assert_eq!(row["reason"], "no socket; restart required to retry native startup");
        } else if expected_state == "failed" {
            assert_eq!(row["reason"], "no socket");
        } else {
            assert!(row.get("reason").is_none());
        }
    }
}

#[test]
fn only_an_active_retry_for_the_same_profile_suppresses_restart() {
    let profile = owner(json!({"kind":"opencode","ahap_base_url":"http://127.0.0.1:1"}));
    let down = Seat { available:false, reason:Some("offline".into()), ..native_seat(&profile) };
    let memory = Memory { failures:Default::default(), outcomes:Default::default(), busy:Default::default(), shown:Default::default(), last_document:None };
    for (active, desired, reason) in [
        (Some("f"), "f", "offline"),
        (None, "f", "offline; restart required to retry native startup"),
        (Some("other"), "f", "offline; restart required to retry native startup"),
        (Some("f"), "changed", "profile settings changed"),
    ] {
        let want = Wanted { fingerprint:desired.into(), ..wanted(&profile) };
        let seats = std::slice::from_ref(&down);
        let actions = plan::plan(seats, std::slice::from_ref(&want));
        let retries = active.into_iter().map(|f| ("i".into(), f.into())).collect();
        let table = status_table(&actions, seats, &[("i".into(), want, Default::default())], &memory, 7, &retries);
        assert_eq!(table.shown["i"].1.as_deref(), Some(reason));
    }
}

#[test]
fn runner_profiles_still_name_a_runner() {
    for extra in [
        json!({"kind":"chatgpt"}),
        json!({"kind":"claude"}),
        json!({"kind":"zcode"}),
        json!({"kind":"opencode","ahap_script":"/s.py","ahap_base_url":"http://127.0.0.1:1"}),
        json!({"kind":"codex","ahap_script":"/s.py"}),
    ] {
        let owner = owner(extra.clone());
        assert!(runs_ahap(&owner), "{extra}");
        assert!(launch_of(&owner).is_some(), "{extra}");
    }
}
