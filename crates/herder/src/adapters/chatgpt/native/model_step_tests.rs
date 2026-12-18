use super::*;

fn radio(text: &str, checked: bool) -> Radio {
    Radio { text: text.into(), visible: true, checked }
}

fn menu(heading: &str, checked: &str, level: Option<&str>, value: Option<u32>) -> Observation {
    Observation {
        picker: Some("Выберите усилие".into()),
        open: true,
        heading: Some(heading.into()),
        radios: ["По умолчанию", "GPT-6.3 Astra", "GPT-6.2 Sol", "GPT-6.1 Terra"]
            .into_iter()
            .map(|t| radio(t, t == checked))
            .collect(),
        level: level.map(|l| format!("{l}, 1 из 6.")),
        value: value.map(|v| v.to_string()),
    }
}

#[test]
fn labels_match_by_words_ignoring_case_and_the_gpt_prefix() {
    for (current, wanted, expected) in [
        ("6.2 Sol Instant", "6.2 Sol Instant", true),
        ("GPT-6.2 Sol\nInstant", "6.2 sol instant", true),
        ("6.3 Astra Средний", "6.3 Astra", true),
        ("6.3 Astra Средний", "6.2 Sol Instant", false),
        ("Instant", "", false),
    ] {
        assert_eq!(label_matches(current, wanted), expected, "{current} / {wanted}");
    }
}

#[test]
fn the_radio_is_the_most_specific_visible_model_and_the_rest_is_the_level() {
    let radios = menu("", "", None, None).radios;
    for (wanted, radio, level) in [
        ("6.2 Sol Instant", Some(2), Some("instant")),
        ("6.3 Astra Лёгкий", Some(1), Some("лёгкий")),
        ("6.3 Astra", Some(1), None),
        ("Instant", None, Some("instant")),
        ("7 Nova", None, Some("7 nova")),
    ] {
        let found = radio_for(&radios, wanted);
        assert_eq!(found, radio, "{wanted}");
        let text = found.map_or("", |i| radios[i].text.as_str());
        assert_eq!(effort(wanted, text).as_deref(), level, "{wanted}");
    }
    let hidden = vec![Radio { text: "GPT-6.2 Sol".into(), visible: false, checked: false }];
    assert_eq!(radio_for(&hidden, "6.2 Sol Instant"), None);
}

#[test]
fn next_steps_from_each_state() {
    use Progress::*;
    let start = Start { radio: Some(1), value: Some(2) };
    let closed = |picker: Option<&str>| Observation { picker: picker.map(str::to_owned), ..Observation::default() };
    let astra = menu("6.3 Astra\nСредний", "GPT-6.3 Astra", Some("Средний"), Some(2));
    let sol_mid = menu("6.2 Sol\nСредний", "GPT-6.2 Sol", Some("Средний"), Some(2));
    let sol_instant = menu("6.2 Sol\nInstant", "GPT-6.2 Sol", Some("Instant"), Some(0));
    let no_slider = menu("6.2 Sol", "GPT-6.2 Sol", None, None);
    let none = closed(None);
    let chosen = closed(Some("6.2 Sol Instant"));
    let other = closed(Some("Instant"));
    let astra_floor = menu("x", "GPT-6.3 Astra", Some("Instant"), Some(0));
    let want = "6.2 Sol Instant";
    let sol = || Some("instant".to_owned());
    let cases: Vec<(&str, &Observation, Progress, Step, Progress)> = vec![
        ("no picker", &none, Begin, Step::Done(Outcome::NoPicker), Begin),
        ("already chosen", &chosen, Begin, Step::Done(Outcome::Selected), Begin),
        ("open the menu", &other, Begin, Step::Open, Opened),
        ("menu did not open", &other, Opened, Step::Done(Outcome::NoPicker), Opened),
        ("heading already matches", &sol_instant, Opened, Step::Close(Outcome::Selected), Opened),
        ("pick the radio", &astra, Opened, Step::Radio(2), Picked { level: sol(), start }),
        ("radio checked: go to the floor", &sol_mid, Opened, Step::Key("ArrowLeft", 8), Climb { level: "instant".into(), start: Start { radio: Some(2), value: Some(2) }, rights: 0 }),
        ("climb", &sol_mid, Climb { level: "instant".into(), start, rights: 3 }, Step::Key("ArrowRight", 1), Climb { level: "instant".into(), start, rights: 4 }),
        ("level reached", &sol_instant, Climb { level: "instant".into(), start, rights: 0 }, Step::Close(Outcome::Selected), Climb { level: "instant".into(), start, rights: 0 }),
        ("level never found: restore the radio", &sol_mid, Climb { level: "instant".into(), start, rights: 8 }, Step::Radio(1), RestoreFloor { start }),
        ("no slider: restore", &no_slider, Picked { level: sol(), start }, Step::Radio(1), RestoreFloor { start }),
        ("restore the level from the floor", &astra, RestoreFloor { start }, Step::Key("ArrowLeft", 8), RestoreClimb { start, rights: 0 }),
        ("climb back", &astra_floor, RestoreClimb { start, rights: 0 }, Step::Key("ArrowRight", 1), RestoreClimb { start, rights: 1 }),
        ("restored", &astra, RestoreClimb { start, rights: 2 }, Step::Close(Outcome::UnknownLevel), RestoreClimb { start, rights: 2 }),
        ("unknown start level: keep it", &no_slider, RestoreFloor { start: Start { radio: Some(2), value: None } }, Step::Close(Outcome::UnknownLevel), RestoreFloor { start: Start { radio: Some(2), value: None } }),
    ];
    for (name, observed, progress, step, after) in cases {
        assert_eq!(next(want, observed, progress), (step, after), "{name}");
    }
}

#[test]
fn an_unknown_model_leaves_the_page_untouched() {
    let astra = menu("6.3 Astra\nСредний", "GPT-6.3 Astra", Some("Средний"), Some(2));
    assert_eq!(next("7 Nova Instant", &astra, Progress::Opened).0, Step::Close(Outcome::UnknownModel));
}

#[test]
fn a_level_alone_moves_only_the_slider() {
    let astra = menu("6.3 Astra\nСредний", "GPT-6.3 Astra", Some("Средний"), Some(2));
    let (step, _) = next("Instant", &astra, Progress::Opened);
    assert_eq!(step, Step::Key("ArrowLeft", 8));
}

#[test]
fn steps_become_picker_requests() {
    assert_eq!(Step::Open.request(), json!({"kind": "open"}));
    assert_eq!(Step::Radio(2).request(), json!({"kind": "radio", "index": 2}));
    assert_eq!(Step::Key("ArrowLeft", 8).request(), json!({"kind": "key", "key": "ArrowLeft", "times": 8}));
    assert_eq!(Step::Close(Outcome::Selected).request(), json!({"kind": "close"}));
}

#[test]
fn a_radio_click_that_did_not_land_is_not_reported_as_selected() {
    let astra = menu("6.3 Astra\nСредний", "GPT-6.3 Astra", Some("Средний"), Some(2));
    let picked = Progress::Picked { level: None, start: Start::default() };
    assert_eq!(next("6.2 Sol", &astra, picked).0, Step::Close(Outcome::UnknownModel));
    let climbed = Progress::Climb { level: "средний".into(), start: Start::default(), rights: 0 };
    assert_eq!(next("6.2 Sol Средний", &astra, climbed).0, Step::Close(Outcome::UnknownModel));
}
