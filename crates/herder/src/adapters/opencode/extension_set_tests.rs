use super::{native_skill_switch::plan_skill_switches, *};
use serde_json::json;

const HOME: &str = "/home/u";
const PROJECT: &str = "/home/u/work/proj";

fn at<'a>(directory: &'a str, home: Option<&'a str>) -> Place<'a> {
    Place { directory, home }
}

fn change(value: Value) -> ExtensionChange {
    serde_json::from_value(value).unwrap()
}

fn row(kind: &str, name: &str, scope: &str, status: &str) -> Extension {
    serde_json::from_value(json!({"kind":kind,"name":name,"scope":scope,"status":status,
        "source":"/s","error":(status == "failed").then_some("why")}))
    .unwrap()
}

fn document(path: &str, names: &[&str]) -> Value {
    let servers: serde_json::Map<String, Value> =
        names.iter().map(|name| ((*name).to_owned(), json!({"type":"remote","url":"https://h"}))).collect();
    json!({"type":"document","path":path,"info":{"mcp":{"servers":servers}}})
}

#[test]
fn a_server_is_looked_up_only_in_files_of_its_scope() {
    let config = json!([
        document("/home/u/.config/opencode/opencode.json", &["a", "b"]),
        document("/home/u/work/proj/opencode.json", &["a"]),
        document("/home/u/work/proj/.opencode/opencode.jsonc", &["a"]),
        {"type":"directory","path":"/home/u/.config/opencode"},
    ]);
    let place = at(PROJECT, Some(HOME));
    for (name, scope, want) in [
        ("a", ExtensionScope::Global, vec!["/home/u/.config/opencode/opencode.json"]),
        (
            "a",
            ExtensionScope::Project,
            vec!["/home/u/work/proj/opencode.json", "/home/u/work/proj/.opencode/opencode.jsonc"],
        ),
        ("b", ExtensionScope::Project, vec![]),
        ("c", ExtensionScope::Global, vec![]),
    ] {
        assert_eq!(declaring(&config, &place, name, scope), want, "{name} {scope:?}");
    }
}

#[test]
fn every_scope_has_its_own_folder_and_files() {
    use ExtensionScope::*;
    let place = at(PROJECT, Some(HOME));
    assert_eq!(scope_folder(&place, Project).as_deref(), Some(PROJECT));
    assert_eq!(scope_folder(&place, Global).as_deref(), Some("/home/u/.config/opencode"));
    assert_eq!(scope_folder(&at(PROJECT, None), Global), None);
    assert_eq!(config_files("/p")[0], PathBuf::from("/p/opencode.json"));
    assert_eq!(config_files("/p")[3], PathBuf::from("/p/.opencode/opencode.jsonc"));
    assert_eq!(skill_file("/p", Project, "n"), PathBuf::from("/p/.opencode/skills/n/SKILL.md"));
    assert_eq!(skill_file("/g", Global, "n"), PathBuf::from("/g/skills/n/SKILL.md"));
    for (path, want) in [
        ("/p/.agents/skills/n/SKILL.md", true),
        ("/p/.claude/skills/n/SKILL.md", true),
        ("/p/.opencode/skills/n/SKILL.md", false),
    ] {
        assert_eq!(shared(path), want);
    }
}

#[test]
fn refusals_have_stable_codes() {
    assert_eq!(refusal(EditError::Unreadable), "config_unreadable");
    assert_eq!(refusal(EditError::NameTaken), "name_taken");
    assert_eq!(refusal(EditError::NotFound), "not_found_in_scope");
    assert_eq!(unwritable(io::ErrorKind::ResourceBusy.into()), "config_changed_meanwhile");
    assert_eq!(unwritable(io::ErrorKind::PermissionDenied.into()), "files_not_writable");
}

#[test]
fn the_outcome_is_what_opencode_shows_in_the_same_scope() {
    use ExtensionOutcome::*;
    for (action, status, want) in [
        ("add", Some("connected"), Some(Working)),
        ("enable", Some("needs_auth"), Some(NeedsLogin)),
        ("add", Some("failed"), Some(NotConnected)),
        ("add", Some("pending"), None),
        ("enable", Some("disabled"), None),
        ("add", None, None),
        ("disable", Some("disabled"), Some(Disabled)),
        ("disable", Some("connected"), None),
        ("remove", Some("connected"), None),
        ("remove", None, Some(Removed)),
    ] {
        let change = change(json!({"change":action,"kind":"mcp","name":"m","project":PROJECT}));
        // The same name attached globally says nothing about the project.
        let mut rows = vec![row("mcp", "m", "global", "connected"), row("skill", "m", "project", "loaded")];
        rows.extend(status.map(|status| row("mcp", "m", "project", status)));
        assert_eq!(verdict(&change, &rows), want, "{action} {status:?}");
    }
}

#[test]
fn a_receipt_names_the_file_and_never_guesses() {
    let add = change(json!({"change":"add","kind":"mcp","name":"m"}));
    let failed = [row("mcp", "m", "global", "failed")];
    let seen = receipt(&add, true, Some(&failed), Some("/w".into()));
    assert_eq!((seen.outcome, seen.changed), (ExtensionOutcome::NotConnected, true));
    assert_eq!((seen.error.as_deref(), seen.source.as_deref()), (Some("why"), Some("/w")));
    assert_eq!(receipt(&add, false, Some(&failed), None).source.as_deref(), Some("/s"));
    // No answer from OpenCode is not a proof of removal.
    let remove = change(json!({"change":"remove","kind":"mcp","name":"m"}));
    assert_eq!(receipt(&remove, true, None, None).outcome, ExtensionOutcome::NotConfirmed);
    assert_eq!(receipt(&remove, true, Some(&[]), None).outcome, ExtensionOutcome::Removed);
}

#[test]
fn a_change_goes_into_the_file_that_decides() {
    use ExtensionAction::*;
    let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
    for (action, declaring, existing, want) in [
        (Add, vec![], vec![], Ok(vec!["/p/opencode.json"])),
        (Add, vec![], vec!["/p/opencode.jsonc"], Ok(vec!["/p/opencode.jsonc"])),
        (Add, vec!["/a", "/b"], vec!["/p/opencode.json"], Ok(vec!["/b"])),
        (Disable, vec!["/a", "/b"], vec![], Ok(vec!["/b"])),
        (Enable, vec![], vec!["/p/opencode.json"], Err("not_found_in_scope")),
        (Remove, vec!["/a", "/b"], vec![], Ok(vec!["/a", "/b"])),
        (Remove, vec![], vec!["/p/opencode.json"], Ok(vec![])),
    ] {
        let got = server_targets(action, &declaring, "/p", &paths(&existing));
        assert_eq!(got, want.map(|want| paths(&want)), "{action:?} {declaring:?}");
    }
}

#[test]
fn only_files_that_really_change_are_rewritten() {
    let with = r#"{"mcp":{"servers":{"m":{"type":"remote","url":"https://h"}}}}"#;
    let seen = |text: Option<&str>| vec![(PathBuf::from("/c"), text.map(str::to_owned))];
    for (value, text, want) in [
        (json!({"change":"add","kind":"mcp","name":"m","server":{"url":"https://h"}}), None, Ok(1)),
        (json!({"change":"add","kind":"mcp","name":"m","server":{"url":"https://h"}}), Some(with), Ok(0)),
        (json!({"change":"add","kind":"mcp","name":"m","server":{"url":"https://x"}}), Some(with), Err("name_taken")),
        (json!({"change":"add","kind":"mcp","name":"m","server":{"url":"https://x"},"force":true}), Some(with), Ok(1)),
        (json!({"change":"add","kind":"mcp","name":"m"}), Some(with), Err("server_required")),
        (json!({"change":"enable","kind":"mcp","name":"m"}), Some(with), Ok(0)),
        (json!({"change":"disable","kind":"mcp","name":"m"}), Some(with), Ok(1)),
        (json!({"change":"remove","kind":"mcp","name":"m"}), Some(with), Ok(1)),
        (json!({"change":"remove","kind":"mcp","name":"m"}), Some("{"), Err("config_unreadable")),
    ] {
        let got = server_rewrites(&change(value.clone()), seen(text));
        assert_eq!(got.as_ref().map(Vec::len).map_err(|code| *code), want, "{value}");
        if let Ok([(_, previous, _)]) = got.as_deref() {
            assert_eq!(previous.as_deref(), text);
        }
    }
}

#[test]
fn a_skill_is_written_once_and_a_shared_one_is_not_taken_away() {
    let text = "---\nname: m\ndescription: d\n---\n";
    let step = |action: &str, force: bool, path: &str, found: bool, previous: Option<&str>| {
        let content = (action == "add").then_some(text);
        let change = change(json!({"change":action,"kind":"skill","name":"m","force":force,"content":content}));
        skill_step(&change, found, (PathBuf::from(path), previous.map(str::to_owned)))
    };
    let own = "/p/.opencode/skills/m/SKILL.md";
    let common = "/p/.agents/skills/m/SKILL.md";
    let write = |previous: Option<&str>| {
        Ok(SkillStep::Write((PathBuf::from(own), previous.map(str::to_owned), text.to_owned())))
    };
    assert_eq!(step("add", false, own, false, None), write(None));
    assert_eq!(step("add", false, own, true, Some(text)), Ok(SkillStep::Nothing));
    assert_eq!(step("add", false, own, true, Some("other")), Err("name_taken"));
    assert_eq!(step("add", true, own, true, Some("other")), write(Some("other")));
    assert_eq!(step("remove", false, own, false, None), Ok(SkillStep::Nothing));
    assert_eq!(step("remove", false, own, true, Some(text)), Ok(SkillStep::PutAway("/p/.opencode/skills/m".into())));
    assert_eq!(step("remove", false, common, true, Some(text)), Err("shared_with_other_harnesses"));
    assert_eq!(step("remove", true, common, true, Some(text)), Ok(SkillStep::PutAway("/p/.agents/skills/m".into())));
    assert_eq!(step("enable", false, own, true, Some(text)), Err("action_unsupported"));
}

#[test]
fn a_skill_lives_where_opencode_found_it() {
    let change = change(json!({"change":"remove","kind":"skill","name":"m"}));
    for (found, want) in [
        (None, Ok("/g/skills/m/SKILL.md")),
        (Some("/x/.agents/skills/m/SKILL.md"), Ok("/x/.agents/skills/m/SKILL.md")),
        (Some("/x/loose.md"), Err("skill_folder_not_recognized")),
    ] {
        assert_eq!(skill_target(&change, "/g", found), want.map(PathBuf::from));
    }
}

#[test]
fn only_an_instance_of_this_machine_is_edited() {
    for (endpoint, want) in [
        ("http://127.0.0.1:4096/", true),
        ("http://localhost:4096/", true),
        ("http://[::1]:4096/", true),
        ("http://10.0.0.5:4096/", false),
        ("https://opencode.example/", false),
    ] {
        assert_eq!(same_host(&Url::parse(endpoint).unwrap()), want, "{endpoint}");
    }
}

#[test]
fn files_follow_the_decisions() {
    let root = tempfile::tempdir().unwrap();
    let files = Files::new(root.path().to_str().unwrap());
    let (config, folder) = (root.path().join("opencode.json"), root.path().to_str().unwrap());
    let add = change(json!({"change":"add","kind":"mcp","name":"m","server":{"url":"https://h"}}));
    assert_eq!(set_server(&add, vec![config.clone()], &files), Ok(Some(config.clone())));
    assert_eq!(set_server(&add, vec![config.clone()], &files), Ok(None));
    let text = "---\nname: m\ndescription: d\n---\n";
    let skill = change(json!({"change":"add","kind":"skill","name":"m","content":text}));
    let path = set_skill(&skill, folder, None, &files).unwrap().unwrap();
    assert_eq!(files.read(&path).unwrap().as_deref(), Some(text));
    let remove = change(json!({"change":"remove","kind":"skill","name":"m"}));
    assert_eq!(set_skill(&remove, folder, path.to_str(), &files), Ok(Some(path.clone())));
    assert_eq!(files.read(&path).unwrap(), None);
}

#[test]
fn a_skill_batch_switch_restores_the_opencode_config_bytes() {
    let root = tempfile::tempdir().unwrap();
    let files = Files::new(root.path().to_str().unwrap());
    let config = root.path().join("opencode.jsonc");
    let original = "{\n  // keep\n  \"model\": \"a/b\",\n}\n";
    std::fs::write(&config, original).unwrap();
    let mut changes = ["one", "two"].map(|name| change(json!({"change":"disable","kind":"skill","name":name})));
    let before = ["one", "two"].map(|name| row("skill", name, "project", "loaded"));
    let (disabled, plan) = plan_skill_switches(original, &changes, &before);
    assert_eq!(plan, [Ok(true), Ok(true)]);
    files.write(&config, Some(original), &disabled).unwrap();
    let text = files.read(&config).unwrap().unwrap();
    assert!(["one", "two"].iter().all(|name| super::super::extension_edit::skill_denied(&text, name).unwrap()));
    assert_eq!(plan_skill_switches(&text, &changes, &before), (disabled.clone(), vec![Ok(false), Ok(false)]));
    for change in &mut changes { change.change = ExtensionAction::Enable; }
    let (restored, plan) = plan_skill_switches(&text, &changes, &before);
    assert_eq!(plan, [Ok(true), Ok(true)]);
    files.write(&config, Some(&text), &restored).unwrap();
    assert_eq!(std::fs::read_to_string(config).unwrap(), original);
}
