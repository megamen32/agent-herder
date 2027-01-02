use super::*;

#[test]
fn confirmation_tracks_one_use_including_an_undated_grant() {
    let id = "test";
    let settings = Settings::default();
    let reset = Reset {
        id: "card".into(),
        left: 2,
        window: "weekly".into(),
        expires_at_ms: None,
        claim: Value::Null,
    };
    let mut journal = Journal::default();
    let account = Account {
        resets: vec![reset],
        read_at_ms: 10,
        ..Account::default()
    };
    journal.accounts.insert(id.into(), account.clone());
    let card = view(
        &journal,
        id,
        &account,
        &settings,
        10,
        true,
        &json!([{"window":"weekly","reset_at":200}]),
    );
    assert_eq!(card["grants"][0]["left"], 2);
    assert_eq!(card["grants"][0]["renewals"], json!([200]));
    assert!(card["grants"][0]["spendAt"].is_null());
    let request = Confirmation {
        account: id.into(),
        token: card["grants"][0]["token"].as_str().unwrap().into(),
    };
    let unit = select(&journal, &request, &settings, 10).unwrap();
    let next = reconcile::start(&mut journal, &unit, 11);
    assert_eq!(next, plan::request_id(&unit.key, 0));
    assert!(matches!(
        select(&journal, &request, &settings, 12),
        Err(Problem::Changed)
    ));
    reconcile::finish(&mut journal, id, &unit, Outcome::Done);
    assert_eq!(available(&journal, id, &settings, 12).len(), 1);
    assert!(
        view(&journal, id, &account, &settings, 12, false, &Value::Null)["grants"][0]["token"]
            .is_null()
    );
}
