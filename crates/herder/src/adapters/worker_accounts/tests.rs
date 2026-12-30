use super::*;

#[test]
fn parses_git_234_worktree_porcelain_without_nul_mode() {
    let listing = concat!(
        "worktree /repo/main folder\nHEAD abc\nbranch refs/heads/main\n\n",
        "worktree /repo/detached\nHEAD def\ndetached\n\n",
        "worktree /repo/bare.git\nbare\n\n",
        "worktree /repo/prunable\nHEAD ghi\nprunable gitdir file points to non-existent location\n\n",
        "worktree \"/repo/quoted\\040folder\"\nHEAD jkl\n\n",
    );
    assert_eq!(
        parse_worktrees(listing).unwrap(),
        vec![
            PathBuf::from("/repo/main folder"),
            PathBuf::from("/repo/detached"),
            PathBuf::from("/repo/quoted folder"),
        ]
    );
}

#[test]
fn worktree_list_arguments_support_git_234() {
    assert_eq!(worktree_list_args(), ["worktree", "list", "--porcelain"]);
}
#[test]
fn disabled_accounts_skip_missing_config_and_broken_files_are_isolated() {
    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("global.jsonc");
    let mut models = WorkerModels::default();
    assert!(sync(&global, &models, &Value::Null).is_none());
    models.accounts = serde_json::from_value(json!({"a":{"p":"prefix"}})).unwrap();
    for name in ["broken", "working"] {
        let folder = tmp.path().join(name);
        fs::create_dir_all(folder.join(".opencode")).unwrap();
        let project = models.projects.entry(name.into()).or_default();
        project.account = Some("a".into());
        project.folder = Some(folder.display().to_string());
    }
    assert!(sync(&global, &models, &Value::Null)
        .unwrap()
        .contains("working"));
    fs::write(&global, r#"{"providers":{"p":{"models":{"g":{}}}}}"#).unwrap();
    let broken = tmp.path().join("broken").join(LOCAL);
    fs::write(&broken, "{").unwrap();
    assert!(sync(&global, &models, &Value::Null)
        .unwrap()
        .contains("broken"));
    assert_eq!(fs::read_to_string(broken).unwrap(), "{");
    assert!(fs::read_to_string(tmp.path().join("working").join(LOCAL))
        .unwrap()
        .contains("prefix/g"));
}

#[test]
fn non_git_project_directory_can_receive_a_pin_without_git_exclude() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("plain-project");
    fs::create_dir_all(&folder).unwrap();
    let global = tmp.path().join("global.jsonc");
    fs::write(
        &global,
        r#"{"providers":{"p":{"name":"GPT","models":{"g":{"modelID":"main/g"}}}}}"#,
    )
    .unwrap();
    let mut models = WorkerModels::default();
    models.accounts = serde_json::from_value(json!({"a":{"p":"prefix"}})).unwrap();
    let project = models.projects.entry("plain".into()).or_default();
    project.account = Some("a".into());
    project.folder = Some(folder.display().to_string());

    assert!(sync(&global, &models, &Value::Null).is_none());
    assert!(fs::read_to_string(folder.join(LOCAL))
        .unwrap()
        .contains("prefix/g"));
}

#[test]
fn projects_without_an_account_or_marker_are_skipped_before_git() {
    assert!(!needs_sync(None, false));
    assert!(needs_sync(None, true));
    assert!(needs_sync(Some(&Value::Null), false));
}

#[test]
fn provider_pins_keep_models_from_the_default_provider() {
    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("global.jsonc");
    fs::write(
        &global,
        r#"{"providers":{"p":{"name":"GPT","models":{"g":{"modelID":"main/g"}}}}}"#,
    )
    .unwrap();
    let mut models = WorkerModels::default();
    models.accounts = serde_json::from_value(json!({"a":{"p":"prefix"}})).unwrap();
    let mut problems = Vec::new();

    let pins = providers(&global, &models, &mut problems).unwrap();

    assert!(problems.is_empty());
    assert_eq!(pins["a"]["p"]["models"]["g"]["modelID"], "prefix/g");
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
    fs::write(
        &global,
        r#"{"providers":{"p":{"name":"GPT","models":{"g":{"modelID":"main/g"}}}}}"#,
    )
    .unwrap();
    let mut models = WorkerModels::default();
    models.accounts = serde_json::from_value(json!({"a":{"p":"prefix"}})).unwrap();
    let project = models.projects.entry("project".into()).or_default();
    project.account = Some("a".into());
    project.folder = Some(repo.display().to_string());

    let problem = sync(&global, &models, &Value::Null).unwrap();
    assert!(problem.contains("настройки OpenCode обновлены"));
    assert!(problem.contains("исключени") && problem.contains(" Git"));
    assert!(!problem.contains("формат JSONC"));
}
#[test]
fn aliases_keep_model_options_and_local_comments() {
    let base = json!({"name":"GPT","settings":{"key":"private"},"models":{"short":{"modelID":"main/real","limit":12},"default":{},"foreign":{"modelID":"omniroute/x/y"},"own":{"modelID":"p4a08eb/z"},"nested":{"modelID":"main/a/b"}}});
    for prefix in ["one", "two"] {
        let pin = pinned(&base, "alias", prefix, &["main", "p4a08eb"]).unwrap();
        assert_eq!(pin["models"]["short"]["limit"], 12);
        assert!(pin["models"].get("foreign").is_none());
        assert_eq!(pin["models"]["own"]["modelID"], format!("{prefix}/z"));
        assert_eq!(pin["models"]["nested"]["modelID"], format!("{prefix}/a/b"));
        let text = override_text(
            "{ // kept\n\"providers\":{\"p\":{\"models\":{\"short\":{\"extra\":true}}}},}",
            "p",
            &pin,
        )
        .unwrap();
        assert!(text.contains("// kept") && !text.contains("private"));
        let value = parse(&text).unwrap().to_serde_value().unwrap();
        let rows = &value["providers"]["p"]["models"];
        assert_eq!(rows["short"]["extra"], true);
        assert_eq!(rows["short"]["modelID"], format!("{prefix}/real"));
        assert_eq!(rows["default"]["modelID"], format!("{prefix}/default"));
        assert!(rows.get("foreign").is_none());
        assert_eq!(rows["nested"]["modelID"], format!("{prefix}/a/b"));
        assert_eq!(override_text(&text, "p", &pin).unwrap(), text);
    }
}

#[test]
fn pin_name_drops_trailing_bracketed_account_name() {
    let base = json!({"name":"OpenCodex (Maha)","models":{"m":{}}});
    let pin = pinned(&base, "pro100", "p4a08eb", &["main", "p4a08eb"]).unwrap();
    assert_eq!(pin["name"], "OpenCodex · pro100");
}
#[test]
fn syncs_configured_projects_and_clears_only_owned_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let old = r#"{"providers":{"opencodex":{"models":{"g":{"modelID":"p4a08eb/g"}}}}}"#;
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
    let mut models = WorkerModels::default();
    models.accounts = serde_json::from_value(
        json!({"maha":{"opencodex":"main"},"pro100":{"opencodex":"p4a08eb"}}),
    )
    .unwrap();
    for name in ["missing", "video_watching", "TelegramAuto"] {
        let project = models.projects.entry(name.to_lowercase()).or_default();
        project.folder = Some(
            home.join("PycharmProjects")
                .join(name)
                .display()
                .to_string(),
        );
        project.account = Some("pro100".into());
    }
    let global = home.join("opencode.jsonc");
    fs::write(&global, old).unwrap();
    assert!(sync(&global, &models, &Value::Null)
        .unwrap()
        .contains("missing"));
    let linked = home.join("linked").join(LOCAL);
    assert!(fs::read_to_string(&linked).unwrap().contains("p4a08eb/g"));
    let config = parse(&fs::read_to_string(&global).unwrap())
        .unwrap()
        .to_serde_value()
        .unwrap();
    assert_eq!(
        config["providers"]["opencodex-herder-maha"]["models"]["g"]["modelID"],
        "main/g"
    );
    models.projects.get_mut("telegramauto").unwrap().account = Some("maha".into());
    assert!(sync(&global, &models, &Value::Null)
        .unwrap()
        .contains("missing"));
    assert!(fs::read_to_string(&linked).unwrap().contains("main/g"));
    assert_eq!(
        fs::read_to_string(repo.join(LOCAL).with_extension("jsonc.herder.bak")).unwrap(),
        old
    );
    models.projects.get_mut("telegramauto").unwrap().account = None;
    let file = repo.join(LOCAL);
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace("main/g", "custom/g"),
    )
    .unwrap();
    sync(&global, &models, &Value::Null);
    assert!(!linked.exists());
    let kept = fs::read_to_string(file).unwrap();
    assert!(kept.contains("custom/g") && !kept.contains("maha"));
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
    fs::write(
        &global,
        r#"{"providers":{"opencodex":{"name":"GPT","models":{"g":{"modelID":"main/g"}}}}}"#,
    )
    .unwrap();
    let mut models = WorkerModels::default();
    models.accounts = serde_json::from_value(json!({"pro100":{"opencodex":"p4a08eb"}})).unwrap();
    let project = models.projects.entry("project".into()).or_default();
    project.account = Some("pro100".into());
    project.folder = Some(repo.display().to_string());

    let problem = sync(&global, &models, &Value::Null).unwrap();
    assert!(problem.contains("отслеживается Git"));
    assert_eq!(fs::read_to_string(config).unwrap(), original);
}
