use super::*;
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
fn a_change_touches_exactly_the_files_it_needs() {
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| root.path().join(name).to_string_lossy().into_owned();
    let (home, project) = (path("home"), path("proj"));
    let files = Files::new(&home);
    let place = at(&project, Some(&home));
    let server = json!({"url":"https://h"});
    let step = |change_name: &str, config: &Value, force: bool| {
        let mut value = json!({"change":change_name,"kind":"mcp","name":"m","project":project,"force":force});
        if change_name == "add" {
            value["server"] = server.clone();
        }
        change_server(&change(value), config, &place, &files)
    };
    // Nothing there yet: the project's main config is created.
    let created = step("add", &json!([]), false).unwrap();
    assert_eq!((created.len(), &created[0].0, &created[0].1), (1, &PathBuf::from(path("proj/opencode.json")), &None));
    assert_eq!(step("enable", &json!([]), false), Err("not_found_in_scope"));
    assert_eq!(step("remove", &json!([]), false), Ok(vec![]));

    let (low, high) = (path("proj/opencode.json"), path("proj/.opencode/opencode.jsonc"));
    for file in [&low, &high] {
        files.write(&PathBuf::from(file), None, r#"{"mcp":{"servers":{"m":{"type":"local","command":["x"]}}}}"#).unwrap();
    }
    let both = json!([document(&low, &["m"]), document(&high, &["m"])]);
    let touched = |rewrites: Vec<Rewrite>| rewrites.into_iter().map(|row| row.0).collect::<Vec<_>>();
    assert_eq!(touched(step("disable", &both, false).unwrap()), [PathBuf::from(&high)]);
    assert_eq!(touched(step("remove", &both, false).unwrap()), [PathBuf::from(&low), PathBuf::from(&high)]);
    assert_eq!(step("add", &both, false), Err("name_taken"));
    assert_eq!(touched(step("add", &both, true).unwrap()), [PathBuf::from(&high)]);

    let text = |body: &str| format!("---\nname: m\ndescription: d\n---\n{body}");
    let skill = |action: &str, content: Option<String>, force: bool, source: Option<&str>| {
        let mut value = json!({"change":action,"kind":"skill","name":"m","project":project,"force":force});
        if let Some(content) = content {
            value["content"] = json!(content);
        }
        let mut found = row("skill", "m", "project", "loaded");
        found.source = source.map(str::to_owned);
        let rows = source.map(|_| vec![found]).unwrap_or_default();
        change_skill(&change(value), &place, &rows, &files)
    };
    let own = path("proj/.opencode/skills/m/SKILL.md");
    assert_eq!(skill("add", Some(text("1")), false, None), Ok(Some(own.clone())));
    assert_eq!(skill("add", Some(text("1")), false, Some(&own)), Ok(None));
    assert_eq!(skill("add", Some(text("2")), false, Some(&own)), Err("name_taken"));
    assert_eq!(skill("add", Some(text("2")), true, Some(&own)), Ok(Some(own.clone())));
    let common = path("proj/.agents/skills/m/SKILL.md");
    assert_eq!(skill("remove", None, false, Some(&common)), Err("shared_with_other_harnesses"));
    assert_eq!(skill("remove", None, false, Some("/x/loose.md")), Err("skill_folder_not_recognized"));
    assert_eq!(skill("remove", None, false, Some(&own)), Ok(Some(own.clone())));
    assert_eq!(files.read(&PathBuf::from(&own)).unwrap(), None);
    assert_eq!(skill("remove", None, false, None), Ok(None));
    assert_eq!(skill("enable", None, false, Some(&own)), Err("action_unsupported"));
}
