use super::*;
use serde_json::json;

const NEW: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn run(id: u64, sha: &str, event: &str, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "head_sha": sha, "event": event, "status": status, "conclusion": conclusion})
}

#[test]
fn the_newest_green_run_is_taken_and_never_a_pull_request() {
    let runs = json!({"workflow_runs": [
        run(5, "e", "pull_request", "completed", json!("success")),
        run(4, "d", "push", "in_progress", Value::Null),
        run(3, NEW, "push", "completed", json!("success")),
        run(2, "b", "push", "completed", json!("success")),
    ]});
    assert_eq!(green_build(&runs, None), Ok(Build { run: 3, sha: NEW.into() }));
    assert_eq!(green_build(&runs, Some("b")).unwrap().run, 2);
    assert!(green_build(&runs, Some("d")).unwrap_err().contains("in_progress"));
    assert!(green_build(&runs, Some("e")).unwrap_err().contains("no run"));
    assert!(green_build(&json!({}), None).is_err());
}

#[test]
fn a_manual_run_on_main_that_skipped_everything_is_no_build() {
    let skipped = run(9, "c", "workflow_dispatch", "completed", json!("skipped"));
    let alone = json!({"workflow_runs": [skipped]});
    let hint = green_build(&alone, Some("c")).unwrap_err();
    assert!(hint.contains("no run") && hint.contains("build-c"), "{hint}");
    let beside = json!({"workflow_runs": [skipped, run(8, "c", "push", "in_progress", Value::Null)]});
    assert!(green_build(&beside, Some("c")).unwrap_err().contains("run 8 of c is in_progress"));
}

#[test]
fn a_second_green_run_of_the_same_commit_outweighs_a_red_one() {
    let runs = json!({"workflow_runs": [
        run(2, NEW, "workflow_dispatch", "completed", json!("failure")),
        run(1, NEW, "push", "completed", json!("success")),
    ]});
    assert_eq!(green_build(&runs, Some(NEW)).unwrap().run, 1);
}

#[test]
fn an_artifact_needs_its_digest_and_must_still_exist() {
    let list = json!({"artifacts": [
        {"id": 7, "name": "web-static", "digest": "sha256:ab", "expired": false},
        {"id": 8, "name": "release-binaries", "digest": "sha256:cd", "expired": true},
        {"id": 9, "name": "bare", "expired": false}]});
    assert_eq!(artifact(&list, UI), Ok(Artifact { id: 7, sha256: "ab".into() }));
    assert!(artifact(&list, BINARIES).unwrap_err().contains("expired"));
    assert!(artifact(&list, "bare").is_err());
    assert!(artifact(&list, "other").is_err());
}

const DROPIN: &str = "[Service]\nExecStartPre=\nExecStart=\nExecStart=/usr/bin/env HERDER_PROCESS_CONFIG=/r/process-config.json /r/herder-http --listen 127.0.0.1:18787 --trusted-owner-profile /a.json --trusted-owner-profile /b.json --owner-profile-list /o.json --web-root /w --public-origin https://h\n";

#[test]
fn the_running_start_is_read_from_the_drop_in() {
    let l = launch(DROPIN).unwrap();
    assert_eq!((l.port.as_str(), l.web_root.as_str(), l.public_origin.as_str()), ("18787", "/w", "https://h"));
    assert_eq!(l.process_config, "/r/process-config.json");
    assert_eq!(l.profiles, ["/a.json", "/b.json"]);
    assert_eq!((l.owner_list.as_deref(), l.auth_config), (Some("/o.json"), None));
}

#[test]
fn a_start_the_rollout_cannot_repeat_is_refused() {
    assert!(launch("[Service]\n").is_err());
    assert!(launch(&DROPIN.replace("--web-root /w", "--new-flag x --web-root /w")).unwrap_err().contains("--new-flag"));
    assert!(launch(&DROPIN.replace("--web-root /w ", "")).unwrap_err().contains("web root"));
    assert!(launch(&DROPIN.replace("HERDER_PROCESS_CONFIG=/r/process-config.json ", "")).is_err());
}

#[test]
fn owners_move_by_the_bytes_of_their_program() {
    let previous = sums("11  runner\n22 *zcode\n");
    assert_eq!(from_release("/any/where/runner", "11", &previous).as_deref(), Some("runner"));
    assert_eq!(from_release("/r/runner", "99", &previous), None, "a program of its own");
    assert_eq!(from_release("/usr/bin/node", "33", &previous), None);
    assert_eq!(from_release("/any/renamed", "22", &previous).as_deref(), Some("zcode"), "a copy under another name");
    let twins = sums("11 a\n11 b\n");
    assert_eq!(from_release("/r/b", "11", &twins).as_deref(), Some("b"), "its own name comes first");
}

#[test]
fn a_moved_profile_changes_only_the_program_and_is_named_by_its_bytes() {
    let old = json!({"owner": {"instance": "chat-1", "executable": "/old/runner", "cwd": "/w"}, "version": 1});
    let (name, bytes) = moved_profile(&old, "/new/runner").unwrap();
    assert_eq!(name, format!("profile-chat-1-{}.json", hex(&bytes)));
    let mut expected = old.clone();
    expected["owner"]["executable"] = json!("/new/runner");
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    assert!(moved_profile(&json!({"owner": {}}), "/x").is_err());
}

#[test]
fn a_program_others_can_replace_is_named() {
    let at = |path: &str, uid, mode| Access { path: path.into(), uid, mode };
    assert!(untrusted(&[at("/a/b", 1000, 0o700), at("/a", 0, 0o755)], 1000).is_empty());
    let bad = untrusted(&[at("/a/b", 1000, 0o775), at("/a", 33, 0o755)], 1000);
    assert_eq!(bad, ["/a/b (uid 1000, mode 775)", "/a (uid 33, mode 755)"]);
}

#[test]
fn the_new_start_keeps_the_settings_and_names_each_changed_profile() {
    let l = launch(DROPIN).unwrap();
    let selected = ["/a.json".to_owned(), "/b2.json".to_owned()];
    let r = Release { sha: NEW, previous: "b", unit: "h.service", catalog: "/c", launch: &l, selected: &selected, dropped: &[] };
    let line = rollout_args(&r).join(" ");
    assert!(line.contains("--port 18787 --public-origin https://h --web-root /w"));
    assert!(line.ends_with("--swap-owner-profile /b.json=/b2.json --trusted-owner-profile /a.json --trusted-owner-profile /b2.json"));
    let line = build_args(&r, "/bin", "/in.json").join(" ");
    assert!(line.contains("--rust-binary /bin/herder-http --process-worker /bin/herder_process_worker --process-config /in.json"));
}

#[test]
fn a_named_owner_leaves_the_start_and_the_script_is_told() {
    let owners = [("/a.json", "chat"), ("/b.json", "trial")];
    let asked = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let mut l = launch(DROPIN).unwrap();
    assert_eq!(drop_owners(&l.profiles, &owners.map(|(_, n)| Some(n.to_owned())), &asked(&["trial"])).unwrap(),
        (vec!["/a.json".to_owned()], vec!["/b.json".to_owned()]));
    for wrong in [asked(&["absent"]), asked(&["chat", "trial"])] {
        assert!(drop_owners(&l.profiles, &owners.map(|(_, n)| Some(n.to_owned())), &wrong).is_err(), "{wrong:?}");
    }
    let dropped = vec![l.profiles.pop().unwrap()];
    let selected = l.profiles.clone();
    let r = Release { sha: NEW, previous: "b", unit: "h.service", catalog: "/c", launch: &l, selected: &selected, dropped: &dropped };
    assert!(rollout_args(&r).join(" ").ends_with("--drop-owner-profile /b.json --trusted-owner-profile /a.json"));
    assert!(!build_args(&r, "/bin", "/in.json").join(" ").contains("/b.json"));
}

#[test]
fn the_command_line_is_an_action_a_version_and_owners_to_drop() {
    for (line, expected) in [
        ("status", Some(("status", None, vec![]))),
        ("apply SHA", Some(("apply", Some(NEW), vec![]))),
        ("apply SHA --drop-owner x --drop-owner y", Some(("apply", Some(NEW), vec!["x", "y"]))),
        ("plan --drop-owner x", Some(("plan", None, vec!["x"]))),
        ("back --drop-owner x", None),
        ("apply --drop-owner", None),
        ("apply short", None),
        ("", None),
    ] {
        let line = line.replace("SHA", NEW);
        let words: Vec<&str> = line.split_whitespace().collect();
        let expected = expected.map(|(action, sha, drop)| Asked {
            action, sha, drop: drop.into_iter().map(str::to_owned).collect(),
        });
        assert_eq!(asked(&words), expected, "{line}");
    }
}

#[test]
fn the_last_json_line_is_the_answer() {
    assert_eq!(answer("noise\n{\"a\":1}\n{\"state\":\"planned\"}\nend")["state"], "planned");
    assert_eq!(answer("nothing"), Value::Null);
}

#[test]
fn two_owners_of_one_program_need_two_processes() {
    let two = ["/r".to_owned(), "/r".to_owned()];
    assert_eq!(not_running(&two, &["/r".to_owned()]), ["/r"]);
    assert!(not_running(&two, &two).is_empty());
}

#[test]
fn nothing_is_said_about_a_clean_rollout_and_anything_else_is_named() {
    let good = json!({"state": "completed"});
    assert!(attention(&good, &[], 0).is_empty());
    let notes = attention(&json!({"state": "rolled_back", "reason": "hang"}), &["/r".to_owned()], 2);
    assert_eq!(notes, ["the rollout ended as rolled_back: hang", "not running: /r", "2 panics in the log since the restart"]);
}

fn some_jobs(list: &[(&str, &str)]) -> Jobs {
    let list: Vec<Value> = list.iter().map(|(id, state)| json!({"id": id, "request_key": "tick:cron:1", "state": state})).collect();
    jobs(&json!({"jobs": list}))
}

#[test]
fn a_restart_waits_for_a_send_and_a_short_run_but_not_for_ever() {
    let begun = "90 chatgpt write ends method=sendMessage\n100 chatgpt write begins method=sendMessage\n150 chatgpt rpc x\n";
    assert!(sending(begun, 399) && !sending(begun, 400), "an old mark is of a stopped adapter");
    assert!(!sending(&format!("{begun}160 chatgpt write ends method=sendMessage\n"), 161));
    assert!(!sending("", 5) && !sending("no time write begins x\n", 5));
    let (idle, busy) = (some_jobs(&[("a", "completed"), ("b", "waiting")]), some_jobs(&[("a", "running")]));
    assert_eq!(not_yet(false, &idle, 0), None);
    assert!(not_yet(true, &idle, 299).is_some());
    assert_eq!(not_yet(true, &idle, 300), None);
    assert_eq!(not_yet(false, &busy, 59).as_deref(), Some("still running: tick"));
    assert_eq!(not_yet(false, &busy, 60), None);
}

#[test]
fn only_runs_that_were_open_can_be_harmed() {
    let before = some_jobs(&[("a", "running"), ("b", "waiting"), ("c", "completed"), ("d", "running")]);
    let after = some_jobs(&[("a", "failed"), ("d", "interrupted")]);
    assert_eq!(harmed(&before, &after), ["run tick (a) failed since the restart", "run tick (b) is gone since the restart"]);
}

#[test]
fn the_old_version_tells_how_it_stopped() {
    let said = [
        json!({"_SYSTEMD_INVOCATION_ID": "old", "MESSAGE": "x"}),
        json!({"_SYSTEMD_INVOCATION_ID": "old", "MESSAGE": "herder-http: runners dismissed in 40 ms, still there: []"}),
        json!({"MESSAGE": "Main process exited, code=exited, status=124/n/a"}),
    ];
    let journal = said.map(|l| l.to_string()).join("\n");
    assert_eq!(log(&journal, "old").last_words.len(), 2);
}

#[test]
fn a_panic_belongs_to_the_version_that_wrote_it() {
    let line = |run: &str, message: Value| json!({"_SYSTEMD_INVOCATION_ID": run, "MESSAGE": message}).to_string();
    let coloured: Vec<u8> = b"\x1b[31mthread 'x' panicked at b.rs".to_vec();
    let journal = [line("old", json!("thread 'x' panicked at a.rs\nnote")), line("new", json!(coloured)), "torn {".to_owned()].join("\n");
    assert_eq!(log(&journal, "old"), Log { last_words: vec!["thread 'x' panicked at a.rs".to_owned()], panics: 1 });
    assert_eq!(log(&journal, "").panics, 2, "without a name for the old start none is excused");
    assert_eq!(log("", "old"), Log::default());
}

#[test]
fn an_absent_adapter_brings_the_old_version_back_and_a_failed_rollout_is_only_reported() {
    let (done, failed) = (json!({"state": "completed"}), json!({"state": "failed"}));
    let absent = ["/r".to_owned()];
    assert_eq!(next(&done, &[], true), Next::Finish);
    assert_eq!(next(&done, &absent, true), Next::Return);
    assert_eq!(next(&done, &absent, false), Next::Report, "another version was installed meanwhile");
    assert_eq!(next(&failed, &absent, true), Next::Report);
    assert_eq!(next(&Value::Null, &[], true), Next::Report);
    let moves = [("/old/a", "/new/a", "listed"), ("/old/b", "/new/b", "dropin")];
    let ran = ["/old/b".to_owned(), "/other".to_owned()];
    assert_eq!(expected(moves.into_iter(), &ran, &[]), ["/new/b"], "what did not run is not missed");
    assert_eq!(expected(moves.into_iter(), &["/old/a".to_owned(), "/old/b".to_owned()], &["listed".to_owned()]),
        ["/new/b"], "an instance in herder's list is moved later, not awaited after restart");
    assert_eq!(expected(moves.into_iter(), &["/old/a".to_owned(), "/old/b".to_owned()], &[]),
        ["/new/a", "/new/b"], "drop-in-only instances remain expected");
    let twice = [("/old/a", "/new/a", "one"), ("/old/a", "/new/a", "two")];
    assert_eq!(expected(twice.into_iter(), &["/old/a".to_owned()], &[]), ["/new/a"], "one of two ran");
    assert_eq!(expected(twice.into_iter(), &["/old/a".to_owned(), "/old/a".to_owned()], &[]).len(), 2);
}

#[test]
fn profile_instances_extracts_only_named_instances_from_list_profiles() {
    let profiles = [
        json!({"owner": {"instance": "chat"}}),
        json!({"owner": {"executable": "/runner"}}),
        json!({"owner": {"instance": "claude-web"}}),
        json!({}),
    ];
    assert_eq!(profile_instances(&profiles), ["chat", "claude-web"]);
}

#[test]
fn adapters_of_the_list_move_when_they_run_a_program_of_another_release() {
    let profile = |instance: &str, program: &str| json!({"owner": {"instance": instance, "executable": program}});
    let profiles = [
        profile("previous", "/r/old/native"),
        profile("missed-last-time", "/r/older/native"),
        profile("other-program", "/r/old/zcode"),
        profile("already-new", "/r/new/native"),
        profile("own-program", "/opt/native"),
        profile("deeper", "/r/old/sub/native"),
        json!({"owner": {"instance": "no-program"}}),
        json!({"owner": {"executable": "/r/old/native"}}),
    ];
    let moves = listed_moves(&profiles, "/r", "new");
    let expected = [("native", vec!["previous", "missed-last-time"]), ("zcode", vec!["other-program"])];
    assert_eq!(moves, expected.map(|(name, who)| (name.to_owned(), who.into_iter().map(str::to_owned).collect())).into());
}
