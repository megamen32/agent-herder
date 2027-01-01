use super::*;

fn models() -> WorkerModels {
    serde_json::from_value(json!({
        "accountPlaces": {"gpt/maha": ["astra-maha"], "gpt/pro100": ["astra-pro100"], "claude/own": ["sonnet-own"], "codex/side": ["codex-side"]},
        "places": {
            "GPT Astra": {"members": ["astra-pro100", "astra-maha"]},
            "Claude Sonnet": {"members": ["sonnet-own"]},
        },
        "projects": {
            "films": {"exceptAccounts": ["gpt/maha"], "without": ["Claude"]},
            "free": {},
            "dotless": {"without": ["Dot"]},
            "one": {"onlyAccounts": ["gpt/pro100"]},
        }
    })).unwrap()
}

fn project<'a>(models: &'a WorkerModels, name: &'a str) -> Vec<(&'a str, &'a Project)> {
    vec![(name, &models.projects[name])]
}

#[test]
fn the_account_and_model_of_the_recipient_decide() {
    let models = models();
    let films = project(&models, "films");
    let pro100 = facts(&models, "astra-pro100", None, None);
    assert_eq!((pro100.account.as_deref(), pro100.model.as_deref()), (Some("gpt/pro100"), Some("GPT Astra")));
    assert_eq!(judge(&films, &pro100), Verdict::Allowed, "the same model on an allowed account goes through");
    let maha = facts(&models, "astra-maha", None, None);
    assert_eq!(judge(&films, &maha), Verdict::Banned { project: "films".into(), model: false });
    let sonnet = facts(&models, "sonnet-own", None, None);
    assert_eq!(judge(&films, &sonnet), Verdict::Banned { project: "films".into(), model: true });
    // Ambiguous project candidates can require consent; one service's rules do not limit another.
    let both = [project(&models, "films"), project(&models, "one")].concat();
    assert_eq!(judge(&both, &maha), Verdict::Banned { project: "films".into(), model: false });
    assert_eq!(judge(&both, &sonnet), Verdict::Banned { project: "films".into(), model: true });
    assert_eq!(judge(&project(&models, "one"), &sonnet), Verdict::Allowed);
    assert_eq!(judge(&project(&models, "one"), &maha), Verdict::Banned { project: "one".into(), model: false });
}

#[test]
fn a_project_with_bans_requires_both_a_model_and_an_account_identity() {
    let models = models();
    let stranger = facts(&models, "stranger", Some("zcode:session_1"), None);
    assert_eq!(stranger, Facts { member: "stranger".into(), account: None, model: None, service: None, session: Some("zcode:session_1".into()) });
    assert_eq!(judge(&project(&models, "free"), &stranger), Verdict::Allowed);
    assert_eq!(judge(&project(&models, "dotless"), &stranger), Verdict::Unknown(vec!["account", "model"]));
    assert_eq!(judge(&project(&models, "films"), &stranger), Verdict::Unknown(vec!["account", "model"]));
    // The harness of a session names an account too.
    let side = facts(&models, "r-123", Some("codex-side:99"), None);
    assert_eq!(side.account.as_deref(), Some("codex/side"));
    assert_eq!(judge(&project(&models, "one"), &side), Verdict::Unknown(vec!["model"]));
    // A rule that names the service of a member wants its account: a service the rules name not passes.
    let mut glm = models.clone();
    glm.projects.insert("glm".into(), serde_json::from_value(json!({"folder": "/srv/glm", "exceptAccounts": ["glm/glm-pro"]})).unwrap());
    let on_glm = Facts { member: "w".into(), account: None, model: Some("glm/glm-5.4".into()), service: Some("glm".into()), session: None };
    assert_eq!(judge(&project(&glm, "glm"), &on_glm), Verdict::Unknown(vec!["account"]));
    assert_eq!(judge(&project(&glm, "films"), &on_glm), Verdict::Allowed, "the rules of films name gpt only");
}

/// What the settings name not, the record of a session says: the model its harness wrote down, and
/// the account by the start of that model id among the places.
#[test]
fn the_record_of_a_session_names_the_model_and_the_account() {
    let mut models = models();
    models.account_places.get_mut("gpt/pro100").unwrap().push("noticeplace-local/opencodex".into());
    models.account_places.get_mut("gpt/maha").unwrap().push("noticeplace-local/opencodex/main".into());
    let (films, one) = (project(&models, "films"), project(&models, "one"));
    let known = |member: &str, session: Option<&str>, record: Option<&str>| facts(&models, member, session, record);
    // A chat of claude.ai runs Claude: its harness is its model, on a service of its own.
    let web = known("web", Some("claude-web:session_1"), Some("claude-web"));
    assert_eq!((web.account.as_deref(), web.model.as_deref(), web.service.as_deref()), (None, Some("claude-web"), Some("claude-web")));
    assert_eq!(judge(&films, &web), Verdict::Banned { project: "films".into(), model: true });
    assert_eq!(judge(&one, &web), Verdict::Allowed, "the rules of gpt say nothing of another service");
    // The start of a model id names the account, whatever instance it runs on; the model itself is known.
    let astra = known("w", Some("opencode:ses_1"), Some("opencodex/gpt-6.3-astra"));
    assert_eq!((astra.account.as_deref(), astra.model.as_deref(), astra.service.as_deref()), (Some("gpt/pro100"), Some("opencodex/gpt-6.3-astra"), None));
    assert_eq!(judge(&films, &astra), Verdict::Allowed);
    let main = known("w", Some("codex:t1"), Some("opencodex/main/gpt-6.3-astra"));
    assert_eq!(judge(&films, &main), Verdict::Banned { project: "films".into(), model: false });
    // Two accounts on one start of a model id: neither is known, nor is the service the rules could name.
    let both = {
        let mut both = models.clone();
        both.account_places.get_mut("gpt/pro100").unwrap().push("elsewhere/opencodex/main".into());
        facts(&both, "w", None, Some("opencodex/main/gpt-6.3-astra"))
    };
    assert_eq!((both.account.as_deref(), both.service.as_deref()), (None, None));
    assert_eq!(judge(&films, &both), Verdict::Unknown(vec!["account"]));
    // A provider the settings name nowhere is a service of its own: the rules of gpt let it through.
    let plain = known("w", Some("opencode:ses_3"), Some("zai/glm-5.4"));
    assert_eq!((plain.account.as_deref(), plain.model.as_deref(), plain.service.as_deref()), (None, Some("zai/glm-5.4"), Some("zai")));
    assert_eq!(judge(&films, &plain), Verdict::Allowed);
    // The settings come first: an account by the harness of the session, the model from the record.
    let side = known("r-123", Some("codex-side:99"), Some("gpt-6"));
    assert_eq!((side.account.as_deref(), side.model.as_deref(), side.service.as_deref()), (Some("codex/side"), Some("gpt-6"), None));
    assert_eq!(facts(&models, "astra-maha", Some("codex:t1"), Some("opencodex/gpt-6.3-astra")).model.as_deref(), Some("GPT Astra"), "the place that lists the member names its model");
    // Nothing recorded: nothing known.
    assert_eq!(judge(&films, &known("w", Some("opencode:ses_gone"), None)), Verdict::Unknown(vec!["account", "model"]));
}

#[test]
fn the_words_name_the_account_without_a_slash_and_what_is_not_known() {
    let models = models();
    let maha = facts(&models, "astra-maha", None, None);
    let banned = Verdict::Banned { project: "films".into(), model: false };
    assert_eq!(reason(&banned, &maha), "project films does not take gpt maha");
    let stranger = facts(&models, "stranger", None, None);
    assert_eq!(reason(&Verdict::Unknown(vec!["account", "model"]), &stranger), "herder does not know the account or model of stranger");
    assert_eq!(reason(&Verdict::Allowed, &stranger), "");
    assert_eq!(reason(&Verdict::UnknownSenderProject, &stranger), "herder cannot determine the sender's project");
}

#[test]
fn working_in_a_project_shows_in_its_topic() {
    let joined = fold(r#"{"type":"join","from":"worker"}
"#);
    assert!(!works_in(&joined, "worker"), "a member that only joined works somewhere else");
    assert!(!works_in(&joined, ""));
    let item = |state: &str| fold(&format!(r#"{{"type":"task","id":"t1","from":"other","assignee":"worker","state":"{state}","text":"cut"}}"#));
    assert!(works_in(&item("open"), "worker"), "an open item of its own");
    assert!(!works_in(&item("done"), "worker"), "a finished item is no work in hand");
    let own = fold(r#"{"type":"goal","from":"worker","state":"active","text":"cut"}
{"type":"task","id":"t2","from":"worker","state":"open","text":"cut"}
"#);
    assert!(works_in(&own, "worker"), "its goal and the item it filed");
    let finished = fold(r#"{"type":"goal","from":"worker","state":"done","text":"cut"}
{"type":"task","id":"t3","from":"worker","state":"cancelled","text":"cut"}
"#);
    assert!(!works_in(&finished, "worker"), "a finished goal and a dropped item are no work in hand either");
    // A personal goal of its own stream is kept by its id, not under the member's name.
    let streamed = fold(r#"{"type":"personal_goal","id":"g-1","from":"worker","state":"active","text":"cut"}
"#);
    assert!(works_in(&streamed, "worker"), "a goal kept by its id is work in hand too");
}

#[test]
fn only_a_project_with_a_rule_bans_and_the_warning_names_everyone_held() {
    let models = models();
    assert_eq!((bans(&models.projects["films"]), bans(&models.projects["free"]), bans(&models.projects["dotless"])), (true, false, true));
    let held = || vec![
        (facts(&models, "astra-maha", None, None), Verdict::Banned { project: "films".into(), model: false }),
        (facts(&models, "stranger", None, None), Verdict::Unknown(vec!["account", "model"])),
    ];
    let warning = Border { held: held(), none: true, item: false, ..Border::default() }.warning();
    assert_eq!((warning["sent"].as_bool(), warning["code"].as_str(), warning["effect"].as_str()), (Some(false), Some(CODE), Some("none")), "{warning}");
    let message = warning["message"].as_str().unwrap();
    assert!(message.starts_with("owner_consent_needed: not sent to astra-maha: project films does not take gpt maha; stranger: herder does not know the account or model of stranger."), "{message}");
    assert!(message.contains("Ask the owner first") && message.contains("ownerSaid") && !message.contains("the others got it"), "{message}");
    assert_eq!(warning["refused"][1]["reason"], "herder does not know the account or model of stranger");
    assert_eq!(warning["pass"]["ownerSaid"], "<what the owner said, in quotes, after you asked them>");
    let part = Border { held: held(), none: false, item: false, ..Border::default() }.message();
    assert!(part.contains("of stranger; the others got it.") && part.contains("Ask the owner first"), "{part}");
}

/// Herder's letters about an item are written by the call itself: one held reader holds the whole change.
#[test]
fn a_held_item_changes_nothing_and_says_so() {
    let models = models();
    let held = vec![(facts(&models, "astra-maha", None, None), Verdict::Banned { project: "films".into(), model: false })];
    let warning = Border { held, none: true, item: true, ..Border::default() }.warning();
    assert_eq!((warning["sent"].as_bool(), warning["effect"].as_str()), (Some(false), Some("none")), "{warning}");
    let message = warning["message"].as_str().unwrap();
    assert!(message.starts_with("owner_consent_needed: nothing is changed, since herder would write to astra-maha: project films does not take gpt maha.") && message.contains("Ask the owner first"), "{message}");
    assert!(!message.contains("the others got it"), "{message}");
}

/// Herder's own hand-out job: herder started it where it runs, and the hand-out is herder's writing.
#[test]
fn herders_own_hand_out_jobs_are_outside_the_border() {
    let models = models();
    let hands = facts(&models, "herder-hands-job-1", None, None);
    assert_eq!(hands, Facts { member: "herder-hands-job-1".into(), account: None, model: None, service: None, session: None });
    assert_eq!(judge(&project(&models, "films"), &hands), Verdict::Allowed);
}

/// A letter that names nobody lies open to everyone else in the topic: it is judged once, as the whole topic.
#[test]
fn a_letter_to_everyone_is_named_once_as_the_whole_topic() {
    let models = models();
    let films = project(&models, "films");
    let readers = ["astra-pro100", "astra-maha", "sonnet-own", "stranger"].map(|member| facts(&models, member, None, None));
    let (everyone, verdict) = audience("films", &films, &readers).unwrap();
    assert_eq!(everyone.member, "*films");
    assert_eq!(verdict, Verdict::Everyone { members: 4, banned: 2, unknown: 1 });
    let words = reason(&verdict, &everyone);
    assert!(words.starts_with("a letter that names nobody can be read by all 4 members of films: 2 on an account or model your projects do not take, 1 of an account or model herder does not know; "), "{words}");
    // When everyone else may read it, nothing is held.
    let allowed = [facts(&models, "astra-pro100", None, None)];
    assert_eq!(audience("films", &films, &allowed), None);
}

#[test]
fn the_most_specific_workspace_wins_and_ties_are_not_broken_by_bans() {
    let mut models = models();
    models.projects.get_mut("films").unwrap().folder = Some("/srv/films".into());
    models.projects.get_mut("free").unwrap().folder = Some("/srv/films/free".into());
    for (path, expected) in [
        ("/srv/films/free/src", vec!["free"]),
        ("/elsewhere/films/src", vec!["films"]),
        ("/elsewhere/films/free/src", vec!["films", "free"]),
        ("/elsewhere/general", vec![]),
    ] {
        let names: Vec<_> = workspace_projects(&models, Path::new(path)).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, expected, "{path}");
    }
}

#[test]
fn the_call_topic_disambiguates_active_work_but_does_not_create_it() {
    let mut models = models();
    models.projects.get_mut("free").unwrap().parts = vec!["free-dev".into()];
    for (topic, work, expected) in [
        (Some("free-dev"), vec!["films", "free"], vec!["free"]),
        (Some("films"), vec!["films", "free"], vec!["films"]),
        (Some("free"), vec!["films"], vec!["films"]),
        (None, vec!["films", "free"], vec!["films", "free"]),
        (Some("free"), vec![], vec![]),
    ] {
        let work = work.into_iter().map(|name| (name, &models.projects[name])).collect();
        let names: Vec<_> = prefer_work_topic(work, topic).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, expected, "{topic:?}");
    }
}

#[test]
fn readback_audience_pins_the_approved_members_not_the_addresses() {
    let member = |name: &str| Facts {
        member: name.into(),
        account: None,
        model: None,
        service: None,
        session: None,
    };
    let directed = [
        (Some("cutter@films".into()), member("current-holder"), Verdict::Allowed),
        (Some("stranger".into()), member("stranger"), Verdict::Unknown(vec!["account"])),
    ];
    assert_eq!(approved_audience(&directed, vec![], false), ["current-holder"]);
    assert_eq!(approved_audience(&directed, vec![], true), ["current-holder", "stranger"]);
    assert_eq!(approved_audience(&[], vec!["z".into(), "a".into(), "a".into()], false), ["a", "z"]);
}
