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

fn project<'a>(models: &'a WorkerModels, name: &str) -> Vec<(&'a str, &'a Project)> {
    vec![(name, &models.projects[name])]
}

#[test]
fn the_account_and_model_of_the_recipient_decide() {
    let models = models();
    let films = project(&models, "films");
    let pro100 = facts(&models, "astra-pro100", None);
    assert_eq!((pro100.account.as_deref(), pro100.model.as_deref()), (Some("gpt/pro100"), Some("GPT Astra")));
    assert_eq!(judge(&films, &pro100), Verdict::Allowed, "the same model on an allowed account goes through");
    let maha = facts(&models, "astra-maha", None);
    assert_eq!(judge(&films, &maha), Verdict::Banned { project: "films".into(), model: false });
    let sonnet = facts(&models, "sonnet-own", None);
    assert_eq!(judge(&films, &sonnet), Verdict::Banned { project: "films".into(), model: true });
    // Every project of the sender has a say; the names of one service limit only that service.
    let both = [project(&models, "films"), project(&models, "one")].concat();
    assert_eq!(judge(&both, &maha), Verdict::Banned { project: "films".into(), model: false });
    assert_eq!(judge(&both, &sonnet), Verdict::Banned { project: "films".into(), model: true });
    assert_eq!(judge(&project(&models, "one"), &sonnet), Verdict::Allowed);
    assert_eq!(judge(&project(&models, "one"), &maha), Verdict::Banned { project: "one".into(), model: false });
}

#[test]
fn only_what_a_project_bans_it_must_know() {
    let models = models();
    let stranger = facts(&models, "stranger", Some("claude-web:session_1"));
    assert_eq!(stranger, Facts { member: "stranger".into(), account: None, model: None, session: Some("claude-web:session_1".into()) });
    assert_eq!(judge(&project(&models, "free"), &stranger), Verdict::Allowed);
    assert_eq!(judge(&project(&models, "dotless"), &stranger), Verdict::Unknown(vec!["model"]));
    assert_eq!(judge(&project(&models, "films"), &stranger), Verdict::Unknown(vec!["account", "model"]));
    // The harness of a session names an account too.
    let side = facts(&models, "r-123", Some("codex-side:99"));
    assert_eq!(side.account.as_deref(), Some("codex/side"));
    assert_eq!(judge(&project(&models, "one"), &side), Verdict::Allowed);
}

#[test]
fn the_words_name_the_account_without_a_slash_and_what_is_not_known() {
    let models = models();
    let maha = facts(&models, "astra-maha", None);
    let banned = Verdict::Banned { project: "films".into(), model: false };
    assert_eq!(reason(&banned, &maha), "project films does not take gpt maha");
    let stranger = facts(&models, "stranger", None);
    assert_eq!(reason(&Verdict::Unknown(vec!["account", "model"]), &stranger), "herder does not know the account or model of stranger");
    assert_eq!(reason(&Verdict::Allowed, &stranger), "");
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
}

#[test]
fn only_a_project_with_a_rule_bans_and_the_warning_names_everyone_held() {
    let models = models();
    assert_eq!((bans(&models.projects["films"]), bans(&models.projects["free"]), bans(&models.projects["dotless"])), (true, false, true));
    let held = vec![
        (facts(&models, "astra-maha", None), Verdict::Banned { project: "films".into(), model: false }),
        (facts(&models, "stranger", None), Verdict::Unknown(vec!["account", "model"])),
    ];
    let warning = Border { held, none: true }.warning();
    assert_eq!((warning["sent"].as_bool(), warning["code"].as_str(), warning["effect"].as_str()), (Some(false), Some(CODE), Some("none")), "{warning}");
    let message = warning["message"].as_str().unwrap();
    assert!(message.starts_with("owner_consent_needed: not sent to astra-maha: project films does not take gpt maha; stranger: herder does not know the account or model of stranger."), "{message}");
    assert!(message.contains("Ask the owner first") && message.contains("ownerSaid") && !message.contains("the others got it"), "{message}");
    assert_eq!(warning["refused"][1]["reason"], "herder does not know the account or model of stranger");
    assert_eq!(warning["pass"]["ownerSaid"], "<what the owner said, in quotes, after you asked them>");
}
