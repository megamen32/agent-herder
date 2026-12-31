use super::*;
use crate::domain::extension_change::McpServer;

fn codex() -> FileHarness {
    FileHarness::codex("/h/.codex".into(), "/h".into())
}

fn change(action: ExtensionAction, kind: ExtensionKind, project: Option<&str>) -> ExtensionChange {
    ExtensionChange {
        change: action,
        kind,
        name: "echo".into(),
        project: project.map(str::to_owned),
        server: None,
        content: None,
        force: false,
    }
}

const SKILL: &str = "---\nname: echo\ndescription: Says it back\n---\nbody\n";

#[test]
fn each_harness_and_scope_has_its_own_files() {
    let zcode = FileHarness::zcode("/h".into());
    assert_eq!(config_path(&codex(), None), Path::new("/h/.codex/config.toml"));
    assert_eq!(config_path(&codex(), Some("/p")), Path::new("/p/.codex/config.toml"));
    assert_eq!(config_path(&zcode, None), Path::new("/h/.zcode/cli/config.json"));
    assert_eq!(config_path(&zcode, Some("/p")), Path::new("/p/.zcode/config.json"));
    assert_eq!(skill_roots(&codex(), None), [PathBuf::from("/h/.codex/skills"), PathBuf::from("/h/.agents/skills")]);
    assert_eq!(skill_roots(&codex(), Some("/p")), [PathBuf::from("/p/.agents/skills")]);
    assert_eq!(skill_roots(&zcode, Some("/p"))[0], Path::new("/p/.zcode/skills"));
}

#[test]
fn rows_show_servers_and_the_first_skill_of_a_name() {
    let seen = Seen {
        config: "/p/.codex/config.toml".into(),
        text: Some(
            "[mcp_servers.echo]\ncommand = \"/bin/echo-mcp\"\nargs = [\"--token\", \"t\"]\nenabled = false\n".into(),
        ),
        skills: vec![
            ("/p/.agents/skills/echo/SKILL.md".into(), SKILL.into()),
            ("/p/.codex/skills/echo/SKILL.md".into(), "shadowed".into()),
        ],
    };
    let all = rows(Harness::Codex, ExtensionScope::Project, &seen, &ExtensionKind::ALL).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!((all[0].status.as_str(), all[0].target.as_deref()), ("disabled", Some("echo-mcp")));
    assert_eq!(all[1].description.as_deref(), Some("Says it back"));
    assert_eq!(all[1].source.as_deref(), Some("/p/.agents/skills/echo/SKILL.md"));
    assert!(!format!("{all:?}").contains("--token"));
    let only = rows(Harness::Codex, ExtensionScope::Project, &seen, &[ExtensionKind::Skill]).unwrap();
    assert_eq!(only.len(), 1);
    let broken = Seen { text: Some("x = [".into()), ..seen };
    assert_eq!(rows(Harness::Codex, ExtensionScope::Global, &broken, &[ExtensionKind::Mcp]), Err("config_unreadable"));
}

#[test]
fn a_server_change_becomes_one_rewrite_of_the_scope_config() {
    let mut add = change(ExtensionAction::Add, ExtensionKind::Mcp, Some("/p"));
    add.server = Some(McpServer { command: vec!["/bin/echo-mcp".into()], ..McpServer::default() });
    let path = Path::new("/p/.codex/config.toml");
    let Step::Write { next, previous, .. } = server_step(Harness::Codex, path, None, &add).unwrap() else { panic!() };
    assert_eq!((next.as_str(), previous), ("[mcp_servers.echo]\ncommand = \"/bin/echo-mcp\"\n", None));
    assert_eq!(server_step(Harness::Codex, path, Some(next.as_str()), &add).unwrap(), Step::Nothing);
    let off = change(ExtensionAction::Disable, ExtensionKind::Mcp, Some("/p"));
    assert_eq!(server_step(Harness::Codex, path, None, &off), Err("not_found_in_scope"));
    let remove = change(ExtensionAction::Remove, ExtensionKind::Mcp, Some("/p"));
    assert_eq!(server_step(Harness::Zcode, path, None, &remove).unwrap(), Step::Nothing);
    let Step::Write { next, .. } = server_step(Harness::Zcode, path, None, &add).unwrap() else { panic!() };
    assert!(next.contains(r#""command": "/bin/echo-mcp""#), "{next}");
    add.server.as_mut().unwrap().environment.insert("TOKEN".into(), "{env:OTHER}".into());
    assert_eq!(server_step(Harness::Codex, path, None, &add), Err("codex_env_reference_must_keep_its_name"));
}

#[test]
fn skills_go_into_the_first_folder_and_shared_ones_stay_unless_forced() {
    let roots = skill_roots(&codex(), None);
    let mut add = change(ExtensionAction::Add, ExtensionKind::Skill, None);
    add.content = Some(SKILL.into());
    let Step::Write { path, .. } = skill_step(&roots, None, &add).unwrap() else { panic!() };
    assert_eq!(path, Path::new("/h/.codex/skills/echo/SKILL.md"));
    let own = Path::new("/h/.codex/skills/echo/SKILL.md");
    assert_eq!(skill_step(&roots, Some((own, SKILL)), &add).unwrap(), Step::Nothing);
    assert_eq!(skill_step(&roots, Some((own, "old")), &add), Err("name_taken"));
    let mut remove = change(ExtensionAction::Remove, ExtensionKind::Skill, None);
    assert_eq!(skill_step(&roots, Some((own, SKILL)), &remove).unwrap(), Step::PutAway("/h/.codex/skills/echo".into()));
    let shared = Path::new("/h/.agents/skills/echo/SKILL.md");
    assert_eq!(skill_step(&roots, Some((shared, SKILL)), &remove), Err("shared_with_other_harnesses"));
    remove.force = true;
    assert!(matches!(skill_step(&roots, Some((shared, SKILL)), &remove), Ok(Step::PutAway(_))));
    assert_eq!(skill_step(&roots, None, &remove).unwrap(), Step::Nothing);
}

#[test]
fn a_receipt_tells_what_the_files_say_now() {
    let row = |status: &str| Extension {
        kind: ExtensionKind::Mcp,
        name: "echo".into(),
        scope: ExtensionScope::Global,
        status: status.into(),
        error: None,
        transport: None,
        target: None,
        source: Some("/h/.codex/config.toml".into()),
        description: None,
        project: None,
    };
    let off = change(ExtensionAction::Disable, ExtensionKind::Mcp, None);
    assert_eq!(receipt(&off, true, &[row("disabled")], None).outcome, ExtensionOutcome::Disabled);
    let on = change(ExtensionAction::Enable, ExtensionKind::Mcp, None);
    let done = receipt(&on, true, &[row("configured")], None);
    assert_eq!((done.outcome, done.status.as_deref()), (ExtensionOutcome::NotConfirmed, Some("configured")));
    let gone = change(ExtensionAction::Remove, ExtensionKind::Mcp, None);
    assert_eq!(receipt(&gone, true, &[], Some("/f".into())).outcome, ExtensionOutcome::Removed);
    assert_eq!(receipt(&gone, true, &[row("configured")], None).outcome, ExtensionOutcome::NotConfirmed);
}
