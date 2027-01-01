use super::*;

#[test]
fn one_letter_per_refused_place_to_the_coordinator() {
    let refusal = |instance: Option<&str>, topic: Option<&str>, item: Option<&str>| Refused {
        instance: instance.map(str::to_owned), model: "p/flash".into(), topic: topic.map(str::to_owned),
        item: item.map(str::to_owned), since_ms: 7, rate: false,
    };
    // A local place is kept without its instance; the settings name it when one place has the model.
    let usual = models();
    let empty: WorkerModels = serde_json::from_value(json!({"places": {}})).unwrap();
    let named: WorkerModels = serde_json::from_value(json!({"places": {"Flash": {"instance": "oc", "model": "p/flash"}}})).unwrap();
    let twice: WorkerModels = serde_json::from_value(json!({"places": {"Flash": {"instance": "oc", "model": "p/flash"}, "Other": {"instance": "far", "model": "p/flash"}}})).unwrap();
    for (given, set, wanted) in [
        (refusal(Some("oc"), Some("t"), Some("a")), &usual, Some(("t", "oc/p/flash: sign-in refused (first at the item a).", "sign-in-refused-oc/p/flash-7"))),
        (refusal(Some("oc"), Some("t"), None), &usual, Some(("t", "oc/p/flash: sign-in refused.", "sign-in-refused-oc/p/flash-7"))),
        (refusal(None, Some("t"), Some("a")), &named, Some(("t", "oc/p/flash: sign-in refused (first at the item a).", "sign-in-refused-p/flash-7"))),
        (refusal(None, Some("t"), Some("a")), &empty, Some(("t", "p/flash: sign-in refused (first at the item a).", "sign-in-refused-p/flash-7"))),
        (refusal(None, Some("t"), Some("a")), &twice, Some(("t", "p/flash: sign-in refused (first at the item a).", "sign-in-refused-p/flash-7"))),
        (refusal(None, None, Some("a")), &named, None),
        (Refused { rate: true, ..refusal(Some("oc"), Some("t"), Some("a")) }, &usual, None),
    ] {
        let letter = refusal_letter(&given, set);
        assert_eq!(letter.as_ref().map(|l| l.topic.as_str()), wanted.map(|w| w.0));
        if let (Some(letter), Some((_, start, nonce))) = (letter, wanted) {
            assert!(letter.text.starts_with(start), "{}", letter.text);
            assert!(letter.text.contains("Renew the sign-in of") && letter.text.contains("or back to the list"), "{}", letter.text);
            assert_eq!((letter.me.as_str(), letter.to, letter.nonce.as_str()), (REFUSALS, vec!["coordinator".to_owned()], nonce));
        }
    }
}
