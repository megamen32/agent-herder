//! A trial home and a trial project: the real user's files are never touched.
use super::*;
use crate::{
    adapters::ahap_contract::ExtensionOutcome,
    domain::extension_change::{ExtensionAction, McpServer},
};

const PROJECT_CONFIG: &str = "# trial project, comments stay\nmodel = \"gpt-5\"\n";

/// The reference MCP server: it only echoes and lists test data.
fn everything() -> McpServer {
    McpServer {
        command: vec!["npx".into(), "-y".into(), "@modelcontextprotocol/server-everything".into()],
        environment: [("API_TOKEN".to_owned(), "{env:API_TOKEN}".to_owned())].into(),
        ..McpServer::default()
    }
}

fn change(action: ExtensionAction, kind: ExtensionKind, project: Option<&Path>) -> ExtensionChange {
    ExtensionChange {
        change: action,
        kind,
        name: "everything".into(),
        project: project.map(|p| p.to_string_lossy().into_owned()),
        server: (action == ExtensionAction::Add && kind == ExtensionKind::Mcp).then(everything),
        content: (action == ExtensionAction::Add && kind == ExtensionKind::Skill)
            .then(|| "---\nname: everything\ndescription: Trial skill\n---\nSay hi.\n".to_owned()),
        force: false,
    }
}

struct Trial {
    _root: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

fn trial() -> Trial {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let project = root.path().join("trial-project");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(project.join(".codex")).unwrap();
    fs::write(project.join(".codex/config.toml"), PROJECT_CONFIG).unwrap();
    Trial { _root: root, home, project }
}

/// One step: the receipt and the file after it.
fn step(
    files: &FileHarness,
    action: ExtensionAction,
    project: Option<&Path>,
    file: &Path,
) -> (ExtensionReceipt, String) {
    let receipt = apply(files, &change(action, ExtensionKind::Mcp, project)).unwrap();
    let text = fs::read_to_string(file).unwrap();
    println!("--- {action:?} -> {}\n{text}", file.display());
    (receipt, text)
}

#[test]
fn codex_project_server_add_off_on_remove() {
    let t = trial();
    let files = FileHarness::codex(t.home.join(".codex"), t.home.clone());
    let config = t.project.join(".codex/config.toml");
    let project = Some(t.project.as_path());
    println!("--- before -> {}\n{PROJECT_CONFIG}", config.display());
    let added = "# trial project, comments stay\nmodel = \"gpt-5\"\n\n[mcp_servers.everything]\ncommand = \"npx\"\nargs = [\"-y\", \"@modelcontextprotocol/server-everything\"]\nenv_vars = [\"API_TOKEN\"]\n";
    let (receipt, text) = step(&files, ExtensionAction::Add, project, &config);
    assert_eq!(text, added);
    assert!(receipt.changed && receipt.status.as_deref() == Some("configured"));
    let rows = list(&files, &[ExtensionKind::Mcp], Some(t.project.to_str().unwrap())).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].scope, rows[0].target.as_deref()), (ExtensionScope::Project, Some("npx")));

    let (receipt, text) = step(&files, ExtensionAction::Disable, project, &config);
    assert_eq!(text, format!("{added}enabled = false\n"));
    assert_eq!(receipt.outcome, ExtensionOutcome::Disabled);

    let (receipt, text) = step(&files, ExtensionAction::Enable, project, &config);
    assert_eq!(text, added);
    assert_eq!(receipt.status.as_deref(), Some("configured"));

    let (receipt, text) = step(&files, ExtensionAction::Remove, project, &config);
    assert_eq!(receipt.outcome, ExtensionOutcome::Removed);
    assert_eq!(text, PROJECT_CONFIG);
    // The user's own config was never created.
    assert!(!t.home.join(".codex/config.toml").exists());
    // Doing it again changes nothing.
    assert!(!apply(&files, &change(ExtensionAction::Remove, ExtensionKind::Mcp, project)).unwrap().changed);
}

#[test]
fn codex_user_server_and_skills_in_both_scopes() {
    let t = trial();
    let files = FileHarness::codex(t.home.join(".codex"), t.home.clone());
    let user = t.home.join(".codex/config.toml");
    let (receipt, text) = step(&files, ExtensionAction::Add, None, &user);
    assert_eq!(receipt.scope, ExtensionScope::Global);
    assert!(text.starts_with("[mcp_servers.everything]\n"), "{text}");
    assert_eq!(step(&files, ExtensionAction::Disable, None, &user).0.outcome, ExtensionOutcome::Disabled);

    for (project, folder) in
        [(None, t.home.join(".codex/skills")), (Some(t.project.as_path()), t.project.join(".agents/skills"))]
    {
        let added = apply(&files, &change(ExtensionAction::Add, ExtensionKind::Skill, project)).unwrap();
        assert!(added.changed);
        assert!(folder.join("everything/SKILL.md").is_file());
        let rows = list(&files, &[ExtensionKind::Skill], project.map(|p| p.to_str().unwrap())).unwrap();
        assert!(rows.iter().any(|row| row.name == "everything" && row.description.as_deref() == Some("Trial skill")));
        let removed = apply(&files, &change(ExtensionAction::Remove, ExtensionKind::Skill, project)).unwrap();
        assert_eq!(removed.outcome, ExtensionOutcome::Removed);
        assert!(!folder.join("everything").exists());
    }
    // A removed skill is kept among herder's backups, never deleted.
    let kept = fs::read_dir(t.home.join(".local/state/agent-herder/extension-backups")).unwrap().count();
    assert!(kept >= 2, "{kept}");
}

#[test]
fn zcode_user_and_project_servers() {
    let t = trial();
    let files = FileHarness::zcode(t.home.clone());
    let user = t.home.join(".zcode/cli/config.json");
    fs::create_dir_all(user.parent().unwrap()).unwrap();
    let before = "{\n  // trial user config\n  \"hooks\": {\"enabled\": false},\n  \"mcp\": {\"servers\": {}}\n}\n";
    fs::write(&user, before).unwrap();
    let project_file = t.project.join(".zcode/config.json");
    for (project, file) in [(None, user.clone()), (Some(t.project.as_path()), project_file)] {
        let (_, added) = step(&files, ExtensionAction::Add, project, &file);
        assert!(added.contains(r#""type": "stdio""#) && added.contains(r#""API_TOKEN": "{env:API_TOKEN}""#), "{added}");
        let (receipt, off) = step(&files, ExtensionAction::Disable, project, &file);
        assert_eq!(receipt.outcome, ExtensionOutcome::Disabled);
        assert!(!off.contains("disabled"), "ZCode drops servers with unknown keys: {off}");
        let (receipt, on) = step(&files, ExtensionAction::Enable, project, &file);
        assert_eq!(receipt.status.as_deref(), Some("configured"));
        let row = super::super::zcode_json::servers(&on).unwrap().into_iter().find(|s| s.name == "everything");
        assert!(row.unwrap().enabled, "{on}");
        let (receipt, _) = step(&files, ExtensionAction::Remove, project, &file);
        assert_eq!(receipt.outcome, ExtensionOutcome::Removed);
    }
    let after = fs::read_to_string(&user).unwrap();
    assert!(after.contains("// trial user config") && after.contains("\"hooks\": {\"enabled\": false}"), "{after}");
}

#[test]
fn refusals_change_nothing() {
    let t = trial();
    let files = FileHarness::codex(t.home.join(".codex"), t.home.clone());
    let missing = change(ExtensionAction::Disable, ExtensionKind::Mcp, Some(t.project.as_path()));
    assert_eq!(apply(&files, &missing), Err("not_found_in_scope"));
    let elsewhere = change(ExtensionAction::Add, ExtensionKind::Mcp, Some(Path::new("/nonexistent/trial")));
    assert_eq!(apply(&files, &elsewhere), Err("project_not_found"));
    let mut escape = change(ExtensionAction::Add, ExtensionKind::Skill, None);
    escape.name = "../x".into();
    assert_eq!(apply(&files, &escape), Err("invalid_name"));
    let switch = change(ExtensionAction::Disable, ExtensionKind::Skill, None);
    assert_eq!(apply(&files, &switch).unwrap().changed, true);
    assert_eq!(fs::read_to_string(t.project.join(".codex/config.toml")).unwrap(), PROJECT_CONFIG);
    fs::write(t.home.join(".codex/config.toml"), "broken = [").unwrap();
    assert_eq!(apply(&files, &change(ExtensionAction::Add, ExtensionKind::Mcp, None)), Err("config_unreadable"));
    assert_eq!(fs::read_to_string(t.home.join(".codex/config.toml")).unwrap(), "broken = [");
}

#[test]
fn codex_skill_batch_switch_lists_disabled_and_restores_skill_entries() {
    let t = trial();
    let files = FileHarness::codex(t.home.join(".codex"), t.home.clone());
    let config = t.home.join(".codex/config.toml");
    let original = "# keep\nmodel = \"gpt-5\"\n\n[[skills.config]]\nname = \"one\"\n\n[[skills.config]]\nname = \"two\"\nenabled = true\n";
    fs::write(&config, original).unwrap();
    let changes = ["one", "two"].map(|name| ExtensionChange {
        change: ExtensionAction::Disable,
        kind: ExtensionKind::Skill,
        name: name.into(),
        project: None,
        server: None,
        content: None,
        force: false,
    });
    for name in ["one", "two"] {
        let folder = t.home.join(".agents/skills").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("SKILL.md"), format!("---\nname: {name}\ndescription: Trial skill\n---\n")).unwrap();
    }
    let receipts = apply_many(&files, &changes).unwrap();
    assert!(receipts.iter().all(|receipt| receipt.changed));
    let listed = list(&files, &[ExtensionKind::Skill], None).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|row| row.status == "disabled"));
    assert!(apply_many(&files, &changes).unwrap().iter().all(|receipt| !receipt.changed));
    let enabled = changes.map(|mut change| { change.change = ExtensionAction::Enable; change });
    apply_many(&files, &enabled).unwrap();
    let current = fs::read_to_string(config).unwrap();
    assert!(current.starts_with("# keep\nmodel = \"gpt-5\""));
    let doc: toml_edit::DocumentMut = current.parse().unwrap();
    let entries = doc["skills"]["config"].as_array_of_tables().unwrap();
    assert_eq!(entries.len(), 2);
    let skill = |name| entries.iter().find(|table| table["name"].as_str() == Some(name)).unwrap();
    assert!(skill("one").get("enabled").is_none());
    assert_eq!(skill("two")["enabled"].as_bool(), Some(true));
}
