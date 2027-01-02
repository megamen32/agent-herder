use super::*;

const FIXTURES: &str = include_str!("fixtures.json");

#[test]
fn adapter_identifies_events_and_keeps_context_on_a_replaced_result() {
    let fixtures: Value = serde_json::from_str(FIXTURES).unwrap();
    for (name, profile) in [("codex", Profile::Codex), ("claude", Profile::Claude)] {
        let cases = fixtures[name].as_array().unwrap();
        assert_eq!(cases.len(), EVENTS.len());
        for (input, event) in cases.iter().zip(EVENTS) {
            assert_eq!(input["hook_event_name"], *event);
            assert_eq!(hook_profiles::detect(input, false, false), profile);
            let mut input = input.clone();
            let mut joined = Joined::default();
            let first = json!({"hookSpecificOutput":{
                "hookEventName":event,"additionalContext":"one"
            }});
            let mut second = json!({"hookSpecificOutput":{
                "hookEventName":event,"additionalContext":"two"
            }});
            if *event == "PostToolUse" {
                second["hookSpecificOutput"]["updatedToolOutput"] = json!("redacted");
            }
            joined.apply(&mut input, "One", first);
            joined.apply(&mut input, "Two", second);
            let answer = wire(joined, profile, event);
            if matches!(*event, "Stop" | "SubagentStop" | "SessionEnd") {
                assert_eq!(answer, json!({"systemMessage":"one\n\ntwo"}));
            } else {
                assert_eq!(answer["hookSpecificOutput"]["hookEventName"], *event);
                assert_eq!(
                    answer["hookSpecificOutput"]["additionalContext"],
                    "one\n\ntwo"
                );
            }
            if *event == "PostToolUse" {
                assert_eq!(input["tool_response"], "redacted");
                if profile == Profile::Codex {
                    assert_eq!(answer["decision"], "block");
                    assert!(answer["reason"].as_str().unwrap().starts_with("redacted"));
                } else {
                    assert_eq!(
                        answer["hookSpecificOutput"]["updatedToolOutput"],
                        "redacted"
                    );
                }
            }
        }
    }
}

#[test]
fn account_refusal_names_the_part_and_blocks_an_unknown_place() {
    let models = serde_json::from_value(json!({
        "accountPlaces":{"gpt/test":["work"]},
        "projects":{"restricted":{"onlyAccounts":["gpt/other"]}}
    }))
    .unwrap();
    let paths = [PathBuf::from("/home/test/restricted")];
    let mut input = json!({});
    let mut joined = Joined::default();
    let title = &plan::builtins()
        .into_iter()
        .find(|p| p.id == "account-rule")
        .unwrap()
        .title;
    joined.apply(&mut input, title, account_answer(&models, &paths, "work"));
    let answer = wire(joined, Profile::Codex, "UserPromptSubmit");
    assert_eq!(answer["decision"], "block");
    assert!(
        answer["reason"]
            .as_str()
            .unwrap()
            .starts_with("Правило аккаунта: Проект «restricted»")
    );
    for place in ["unknown", ""] {
        let answer = account_answer(&models, &paths, place);
        assert_eq!(answer["decision"], "block");
        assert!(answer["reason"].as_str().unwrap().contains("Не удалось определить аккаунт"));
    }
    assert_eq!(account_answer(&models, &[PathBuf::from("/home/test/free")], "unknown"), json!({}));
}

#[test]
fn transition_uses_legacy_loop_until_its_exact_old_entry_is_gone() {
    let part = plan::builtins()
        .into_iter()
        .find(|p| p.id == "loop-guard")
        .unwrap();
    let home = Path::new("/test");
    let config = home.join(".codex");
    let old = json!({"hooks":{"PostToolUse":[{"hooks":[{"type":"command",
        "command":"python3 /test/opensource/traz/traz/loop_guard.py"}]}]}});
    assert!(legacy_active(
        &part,
        "PostToolUse",
        "Bash",
        &[old],
        home,
        &config
    ));
    assert!(!legacy_active(
        &part,
        "PostToolUse",
        "Bash",
        &[],
        home,
        &config
    ));
}

#[test]
fn legacy_graphify_only_suppresses_calls_its_matcher_covers() {
    let home = Path::new("/test");
    let config = home.join(".codex");
    let mut part = plan::builtins().remove(0);
    part.id = "graphify".into();
    part.command = vec!["/test/.local/bin/graphify".into(), "hook-check".into()];
    let old = [
        json!({"hooks":{"PreToolUse":[{"matcher":"Read|Glob","hooks":[{
            "type":"command","command":"/test/.local/bin/graphify hook-check"
        }]}]}}),
    ];
    assert!(legacy_active(
        &part,
        "PreToolUse",
        "Read",
        &old,
        home,
        &config
    ));
    assert!(!legacy_active(
        &part,
        "PreToolUse",
        "Bash",
        &old,
        home,
        &config
    ));
    assert!(!legacy_active(
        &part,
        "PostToolUse",
        "Read",
        &old,
        home,
        &config
    ));
}

#[tokio::test]
async fn timed_out_and_disabled_parts_do_not_suppress_the_next_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut parts = settings::catalogue(serde_json::from_value(json!([
        {"id":"slow","title":"Медленно","description":"Долго ждёт.","events":["SessionStart"],
         "timeoutMs":40,"command":["/bin/sh","-c","sleep 30"]},
        {"id":"off","title":"Выключено","description":"Не вызывается.","events":["SessionStart"],
         "timeoutMs":100,"command":["/bin/sh","-c","echo invalid"]},
        {"id":"next","title":"Следующая часть","description":"Даёт краткую справку.","events":["SessionStart"],
         "timeoutMs":800,"command":["/bin/sh","-c","echo '{\"hookSpecificOutput\":{\"hookEventName\":\"SessionStart\",\"additionalContext\":\"brief\"}}'"]}
    ])).unwrap()).0;
    assert!(!settings::set(dir.path(), "unknown", false).unwrap());
    assert!(settings::set(dir.path(), "memory-brief", false).unwrap());
    settings::atomic(&dir.path().join("enabled/off"), b"false").unwrap();
    settings::configured(dir.path(), &mut parts);
    let at = Instant::now();
    let answer = route(
        json!({"hook_event_name":"SessionStart"}),
        dir.path(),
        &parts,
        Profile::Claude,
        dir.path(),
        None,
        |_, _, _| false,
    )
    .await;
    assert_eq!(answer["hookSpecificOutput"]["additionalContext"], "brief");
    assert!(at.elapsed() < Duration::from_secs(3));
    assert!(!dir.path().join("last/off").exists());
    assert!(!dir.path().join("last/memory-brief").exists());
    let last: Value =
        serde_json::from_slice(&fs::read(dir.path().join("last/slow")).unwrap()).unwrap();
    assert_eq!(last["fault"], "part timed out");
}

#[test]
fn claude_session_start_caps_joined_context_on_a_character_boundary() {
    let mut input = json!({});
    let mut joined = Joined::default();
    for (title, text) in [("Memory", "я".repeat(8000)), ("Other", "🌲".repeat(4000))] {
        joined.apply(
            &mut input,
            title,
            json!({"hookSpecificOutput":{"additionalContext":text}}),
        );
    }
    let codex = wire(
        Joined {
            output: joined.output.clone(),
            blocked: joined.blocked,
        },
        Profile::Codex,
        "SessionStart",
    );
    let claude = wire(joined, Profile::Claude, "SessionStart");
    let context = |answer: Value| {
        answer["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .encode_utf16()
            .count()
    };
    assert_eq!(context(codex), 16002);
    assert_eq!(context(claude), 9998);
}

#[tokio::test]
async fn common_pre_edit_hook_warns_about_a_committed_frozen_path() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    fs::write(repo.join("old.py"), "# CI-MARK frozen old size=S to=new.py -- retire old code\n").unwrap();
    fs::write(repo.join("legacy.py"), "# CI-MARK frozen legacy size=S to=current.py -- retire old code\n").unwrap();
    git(&["add", "."]);
    git(&["-c", "user.name=CI fixture", "-c", "user.email=ci@invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
    let parts: Vec<_> = plan::builtins().into_iter()
        .filter(|part| part.id == "ci-marks").collect();
    for (profile, tool_name, tool_input, warned) in [
        (Profile::Claude, "Edit", json!({"file_path":"old.py"}), true),
        (Profile::Codex, "apply_patch", json!({"command":"*** Begin Patch\n*** Update File: old.py\n@@\n-old\n+new\n*** Update File: legacy.py\n@@\n-old\n+current\n*** End Patch"}), true),
        (Profile::Claude, "Edit", json!({"file_path":"unmarked.py"}), false),
    ] {
        let answer = route(
            json!({"hook_event_name":"PreToolUse","tool_name":tool_name,"cwd":repo,
                "tool_input":tool_input}),
            dir.path(), &parts, profile, dir.path(), None, |_,_,_| false
        ).await;
        if warned {
            assert!(answer["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or("").contains("new.py"),
                "missing replacement for {tool_name}: {answer}");
            if tool_name == "apply_patch" {
                assert!(answer["hookSpecificOutput"]["additionalContext"].as_str().unwrap_or("").contains("current.py"),
                    "missing second replacement for {tool_name}: {answer}");
            }
        } else {
            assert_eq!(answer, json!({}));
        }
        assert!(answer["hookSpecificOutput"]["permissionDecision"].is_null());
        assert!(answer["decision"].is_null());
    }
}
