use super::*;

#[tokio::test]
async fn desired_changes_during_discovery_cancel_publication() {
    let admission = tokio::sync::Mutex::new(());
    for same_seat in [true, false] {
        for replacement in [Some("changed"), None, Some("claimed")] {
            let desired = RwLock::new(Some(HashMap::from([("i".into(), "claimed".into())])));
            assert!(wanted(
                desired.read().unwrap().as_ref(),
                "i",
                Some("claimed")
            ));
            // Simulate the watcher completing a reload while discovery is in flight.
            let discover = async {
                assert!(admission.try_lock().is_ok());
                *desired.try_write().unwrap() = Some(
                    replacement
                        .into_iter()
                        .map(|f| ("i".into(), f.into()))
                        .collect(),
                );
                Ok(())
            };
            let mut effects = vec![];
            let result = discover_and_publish(
                discover,
                &admission,
                &desired,
                "i",
                Some("claimed"),
                || same_seat,
                || {
                    assert!(desired.try_write().is_err());
                    assert!(admission.try_lock().is_err());
                    effects.extend(["roster", "tick", "journal"]);
                    Ok(())
                },
            )
            .await;
            let admitted = same_seat && replacement == Some("claimed");
            assert_eq!(result.unwrap().is_some(), admitted);
            assert_eq!(effects.is_empty(), !admitted);
        }
    }
}

#[test]
fn only_matching_claims_can_be_retried_or_bound() {
    for (desired, exact, available, journal, expected) in [
        (true, true, false, true, Some(Startup::Retry)),
        (true, true, true, true, Some(Startup::Bind)),
        (false, true, false, true, None),
        (false, true, true, true, None),
        (true, false, false, true, None),
        (true, false, true, true, None),
        (true, true, false, false, None),
        (true, true, true, false, None),
    ] {
        assert_eq!(startup_action(desired, exact, available, journal), expected);
    }
    assert!(!wanted(Some(&HashMap::new()), "i", None));
    assert!(wanted(None, "i", Some("claimed")));
}
