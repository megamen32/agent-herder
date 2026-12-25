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
