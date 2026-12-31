use super::*;

/// Account `a` is the usual one of provider `p`, `b` the other.
fn two(topic: &str, folder: &Path, rule: Value) -> WorkerModels {
    let mut project = json!({"folder": folder.display().to_string()});
    project
        .as_object_mut()
        .unwrap()
        .extend(rule.as_object().unwrap().clone());
    serde_json::from_value(json!({"accounts":{"a":{"p":"one"},"b":{"p":"two"}},
            "accountPlaces":{"x/a":["oc/p"],"x/b":["codex"]},"projects":{topic:project}}))
    .unwrap()
}
const COMMON: &str =
    r#"{"model":"p/g","providers":{"p":{"name":"GPT","models":{"g":{"modelID":"main/g"}}}}}"#;
fn value(file: &Path) -> Value {
    parse(&fs::read_to_string(file).unwrap())
        .unwrap()
        .to_serde_value()
        .unwrap()
}

#[test]
fn disabled_accounts_skip_missing_config_and_broken_files_are_isolated() {
    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("global.jsonc");
    let mut models = WorkerModels::default();
    assert!(sync(&global, &models, &Value::Null).is_none());
    models.accounts = serde_json::from_value(json!({"a":{"p":"one"},"b":{"p":"two"}})).unwrap();
    models.account_places = [("x/a".into(), vec!["oc/p".into()])].into();
    for name in ["broken", "working"] {
        let folder = tmp.path().join(name);
        fs::create_dir_all(folder.join(".opencode")).unwrap();
        let project = models.projects.entry(name.into()).or_default();
        project.except_accounts = vec!["x/b".into()];
        project.folder = Some(folder.display().to_string());
    }
    assert!(sync(&global, &models, &Value::Null)
        .unwrap()
        .contains("общие настройки"));
    fs::write(&global, r#"{"providers":{"p":{"models":{"g":{}}}}}"#).unwrap();
    let broken = tmp.path().join("broken").join(LOCAL);
    fs::write(&broken, "{").unwrap();
    assert!(sync(&global, &models, &Value::Null)
        .unwrap()
        .contains("broken"));
    assert_eq!(fs::read_to_string(broken).unwrap(), "{");
    assert!(fs::read_to_string(tmp.path().join("working").join(LOCAL))
        .unwrap()
        .contains("disabled"));
}

#[test]
fn non_git_project_directory_can_receive_a_pin_without_git_exclude() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("plain-project");
    fs::create_dir_all(&folder).unwrap();
    let global = tmp.path().join("global.jsonc");
    fs::write(&global, COMMON).unwrap();
    let models = two("plain", &folder, json!({"exceptAccounts":["x/a"]}));

    assert!(sync(&global, &models, &Value::Null).is_none());
    assert_eq!(
        value(&folder.join(LOCAL)),
        json!({"model":"p/b/g","providers":{"p":{"models":{"g":{"disabled":true}}}}})
    );
}

#[test]
fn a_part_of_a_project_and_its_worktrees_follow_its_rule() {
    let mut models = two(
        "app",
        Path::new("/w/app"),
        json!({"exceptAccounts":["x/b"],"parts":["tools","lib"]}),
    );
    models.projects.insert("free".into(), Project::default());
    // `lib` is a project of its own and a part of `app`: both rules hold.
    models.projects.insert(
        "lib".into(),
        Project {
            folder: Some("/w/lib".into()),
            except_accounts: vec!["x/c".into()],
            ..Project::default()
        },
    );
    let folders = ["/w/app", "/w/tools", "/trees/fix", "/w/other"].map(str::to_owned);
    let paths = |folder: &str| {
        if folder == "/trees/fix" {
            vec!["/w/app".into()]
        } else {
            vec![folder.into()]
        }
    };
    let found = places(
        &models,
        &json!({"free":{"folder":"/w/free"}}),
        &folders,
        paths,
    );
    let at = |topics: &[&str], folder: &str| {
        (
            topics
                .iter()
                .map(|topic| topic.to_string())
                .collect::<Vec<_>>(),
            Some(folder.to_owned()),
        )
    };
    assert_eq!(
        found,
        [
            at(&["app"], "/w/app"),
            at(&["free"], "/w/free"),
            at(&["lib", "app"], "/w/lib"),
            at(&["app"], "/w/tools"),
            at(&["app"], "/trees/fix"),
            at(&[], "/w/other")
        ]
    );
    let config = json!({"providers":{"p":{"models":{"g":{},"b/g":{}}}}});
    assert_eq!(
        hidden(&models, &["lib".into(), "app".into()], &config),
        hidden(&models, &["app".into()], &config)
    );
}

#[test]
fn a_refused_default_model_moves_to_an_account_the_project_takes() {
    for (usual, refused, expected) in [
        ("p/b/g", "x/b", json!("p/g")),
        ("p/g", "x/a", json!("p/b/g")),
        ("p/g", "x/b", json!(null)),
        ("q/g", "x/a", json!(null)),
    ] {
        let models = two("app", Path::new("/w"), json!({"exceptAccounts":[refused]}));
        let config = json!({"model":usual,"providers":{"p":{"models":{"g":{},"b/g":{}}}}});
        assert_eq!(
            hidden(&models, &["app".into()], &config).unwrap()["model"],
            expected,
            "{usual} {refused}"
        );
    }
}

#[test]
fn projects_without_an_account_or_marker_are_skipped_before_git() {
    assert!(!needs_sync(None, false));
    assert!(needs_sync(None, true));
    assert!(needs_sync(Some(&Value::Null), false));
}

#[test]
fn one_provider_names_the_account_in_every_row_and_forgets_removed_accounts() {
    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("global.jsonc");
    fs::write(&global, r#"{ // kept
"providers":{"p":{"models":{"g":{"name":"G","modelID":"main/a/g","limit":12},"plain":{},"foreign/x":{"modelID":"foreign/x"}}}}}"#).unwrap();
    let mut models = two("app", tmp.path(), json!({}));
    assert_eq!(sync(&global, &models, &Value::Null), None);
    let text = fs::read_to_string(&global).unwrap();
    assert!(text.contains("// kept"));
    let row = |name: &str, id: &str| json!({"name":name,"modelID":id});
    assert_eq!(
        value(&global)["providers"],
        json!({"p":{"models":{
            "g":{"name":"G · a","modelID":"one/a/g","limit":12},"b/g":{"name":"G · b","modelID":"two/a/g","limit":12},
            "plain":row("plain · a","one/plain"),"b/plain":row("plain · b","two/plain"),"foreign/x":{"modelID":"foreign/x"}}}})
    );
    assert_eq!(sync(&global, &models, &Value::Null), None);
    assert_eq!(
        fs::read_to_string(&global).unwrap(),
        text,
        "a second pass changes nothing"
    );
    models.accounts.remove("b");
    sync(&global, &models, &Value::Null);
    let keys: Vec<_> = value(&global)["providers"]["p"]["models"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert!(!tmp.path().join(LOCAL).exists());
}

#[test]
fn git_exclude_write_failure_is_not_reported_as_jsonc_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project");
    fs::create_dir_all(&repo).unwrap();
    assert!(Command::new("git")
        .current_dir(&repo)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let common = repo.join(".git");
    fs::remove_file(common.join("info/exclude")).unwrap();
    fs::create_dir_all(common.join("info/exclude")).unwrap();
    let global = tmp.path().join("global.jsonc");
    fs::write(&global, COMMON).unwrap();
    let models = two("project", &repo, json!({"exceptAccounts":["x/b"]}));

    let problem = sync(&global, &models, &Value::Null).unwrap();
    assert!(problem.contains("настройки OpenCode обновлены"));
    assert!(problem.contains("исключени") && problem.contains(" Git"));
    assert!(!problem.contains("формат JSONC"));
}
#[test]
fn settings_of_a_project_come_and_go_without_touching_others() {
    let tree = json!({"model":"p/b/g","providers":{"p":{"models":{"g":{"disabled":true}}}}});
    let text = r#"{ // kept
"providers":{"p":{"models":{"g":{"extra":1}}}},}"#;
    let laid = edited(text, |root| overlay(root, &tree)).unwrap();
    assert!(laid.contains("// kept"));
    assert_eq!(
        parse(&laid).unwrap().to_serde_value().unwrap()["providers"]["p"]["models"]["g"],
        json!({"extra":1,"disabled":true})
    );
    let back = edited(&laid, |root| {
        withdraw(root, &tree);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        parse(&back).unwrap().to_serde_value(),
        parse(text).unwrap().to_serde_value()
    );
    let changed = laid.replace("p/b/g", "own/model");
    assert!(edited(&changed, |root| {
        withdraw(root, &tree);
        Ok(())
    })
    .unwrap()
    .contains("own/model"));
}

#[test]
fn syncs_configured_projects_and_clears_only_owned_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let old = r#"{"theme":"own"}"#;
    for name in ["video_watching", "TelegramAuto"] {
        let file = home.join("PycharmProjects").join(name).join(LOCAL);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, old).unwrap();
    }
    let repo = home.join("PycharmProjects/TelegramAuto");
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test",
            "commit",
            "-qm",
            "initial",
            "--allow-empty",
        ],
        vec!["worktree", "add", "-q", "--detach", "../../linked"],
    ] {
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let mut models = two(
        "missing",
        &home.join("missing"),
        json!({"exceptAccounts":["x/b"]}),
    );
    for name in ["video_watching", "TelegramAuto"] {
        let project = models.projects.entry(name.to_lowercase()).or_default();
        project.folder = Some(
            home.join("PycharmProjects")
                .join(name)
                .display()
                .to_string(),
        );
        project.except_accounts = vec!["x/b".into()];
    }
    let global = home.join("opencode.jsonc");
    fs::write(&global, COMMON).unwrap();
    // What herder up to 29.12.2026 left in a worktree: a provider of the account.
    let linked = home.join("linked").join(LOCAL);
    fs::create_dir_all(linked.parent().unwrap()).unwrap();
    fs::write(
        &linked,
        r#"{"providers":{"p":{"name":"GPT · a","models":{"g":{"modelID":"one/g"}}}}}"#,
    )
    .unwrap();
    fs::write(
        linked.with_extension("jsonc.herder-pins"),
        r#"{"created":true,"pins":{"p":{"name":"GPT · a","models":{"g":{"modelID":"one/g"}}}}}"#,
    )
    .unwrap();
    assert!(sync(&global, &models, &Value::Null)
        .unwrap()
        .contains("missing"));
    assert_eq!(
        value(&linked),
        json!({"providers":{"p":{"models":{"b/g":{"disabled":true}}}}})
    );
    let file = repo.join(LOCAL);
    assert_eq!(value(&file)["theme"], "own");
    assert_eq!(
        fs::read_to_string(file.with_extension("jsonc.herder.bak")).unwrap(),
        old
    );
    models
        .projects
        .get_mut("telegramauto")
        .unwrap()
        .except_accounts = vec!["x/a".into()];
    sync(&global, &models, &Value::Null);
    assert_eq!(
        value(&linked),
        json!({"model":"p/b/g","providers":{"p":{"models":{"g":{"disabled":true}}}}})
    );
    models
        .projects
        .get_mut("telegramauto")
        .unwrap()
        .except_accounts
        .clear();
    fs::write(
        &file,
        fs::read_to_string(&file).unwrap().replace("p/b/g", "own/g"),
    )
    .unwrap();
    sync(&global, &models, &Value::Null);
    assert!(!linked.exists());
    assert_eq!(value(&file), json!({"theme":"own","model":"own/g"}));
    fs::write(&linked, "untouched").unwrap();
    sync(&global, &models, &Value::Null);
    assert_eq!(fs::read_to_string(linked).unwrap(), "untouched");
}

#[test]
fn tracked_project_config_is_reported_and_left_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project");
    let config = repo.join(LOCAL);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        r#"{"providers":{"opencodex":{"models":{"g":{"modelID":"main/g"}}}}}"#,
    )
    .unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test",
            "add",
            LOCAL,
        ],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test",
            "commit",
            "-qm",
            "tracked config",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let original = fs::read_to_string(&config).unwrap();
    let global = tmp.path().join("global.jsonc");
    fs::write(&global, COMMON).unwrap();
    let models = two("project", &repo, json!({"exceptAccounts":["x/b"]}));

    let problem = sync(&global, &models, &Value::Null).unwrap();
    assert!(problem.contains("отслеживается Git"));
    assert_eq!(fs::read_to_string(config).unwrap(), original);
}
