use super::*;
use crate::adapters::ahap_dispatch::{Action, Phase};

fn snapshot() -> Value {
    json!({"thread":{"id":"a","cwd":"/root","updatedAt":1700000000,"status":"idle","modelProvider":"saved"},
        "approvalPolicy":"on-request","sandbox":{"type":"workspaceWrite","networkAccess":false},
        "serviceTier":"default","model":"m","activePermissionProfile":null})
}

#[test]
fn sandbox_and_settings_must_match() {
    let mut o = json!({"name":"test","cwd":"/root","model":"m","serviceTier":"normal"});
    let mut s = snapshot();
    assert_eq!(
        start(&o).unwrap(),
        json!({"cwd":"/root","model":"m","serviceTier":"default"})
    );
    assert_eq!(settings(&s).unwrap()["sandbox"]["networkAccess"], false);
    assert_eq!(
        created(&s, &o, "h").unwrap()["meta"]["effectiveSettings"]["serviceTier"],
        "normal"
    );
    for (key, val) in [
        ("model", "other"),
        ("serviceTier", "fast"),
        ("cwd", "/outside"),
        ("reasoningEffort", "high"),
    ] {
        let mut wrong = o.clone();
        wrong[key] = json!(val);
        assert!(created(&s, &wrong, "h").is_err());
    }
    o["fullAccess"] = json!(true);
    assert_eq!(start(&o).unwrap()["sandbox"], "danger-full-access");
    assert!(created(&s, &o, "h").is_err());
    s["approvalPolicy"] = json!("never");
    s["sandbox"] = json!({"type":"dangerFullAccess"});
    assert!(created(&s, &o, "h").is_ok());
    o["fullAccess"] = json!(false);
    assert!(created(&s, &o, "h").is_err());
    o["fullAccess"] = json!(true);
    s["activePermissionProfile"] = json!({"id":"project"});
    assert!(created(&s, &o, "h").is_err());
    s.as_object_mut().unwrap().remove("activePermissionProfile");
    assert_eq!(mode(&s), None);
    for key in [
        "permissionMode",
        "permissions",
        "runtimeWorkspaceRoots",
        "thinkingBudget",
        "effort",
    ] {
        let mut unsafe_options = o.clone();
        unsafe_options[key] = json!("override");
        assert!(start(&unsafe_options).is_err());
    }
}

#[test]
fn pending_approvals_and_busy_threads_block_writes() {
    let mut owner = Owner::default();
    observe(
        &mut owner,
        vec![json!({"id":9,"method":"item/permissions/requestApproval","params":{"threadId":"a"}})],
    );
    assert_eq!(owner.pending["a"][0]["canRespond"], false);
    observe(
        &mut owner,
        vec![json!({"method":"serverRequest/resolved","params":{"threadId":"a","requestId":9}})],
    );
    assert!(owner.pending["a"].is_empty());
    for status in [
        json!("active"),
        json!("unknown"),
        json!({"type":"idle","activeFlags":["waitingOnApproval"]}),
        json!({"type":"idle","activeFlags":["waitingOnUserInput"]}),
    ] {
        assert!(!safe(&json!({"status":status}), true));
    }
    assert!(!safe(&json!({"status":"idle","canAcceptDirectInput":false}), false));
    assert!(safe(&json!({"status":"notLoaded"}), true));
    assert!(update(&json!({"mode":"allowAll"}), "a").is_err());
    assert!(update(&json!({"mode":"default","allowedTools":"*"}), "a").is_err());
}

fn play(owner: &mut Owner, method: &str, params: Value, script: Vec<(&str, Value)>) -> Reply {
    let profile = Profile::new("codex", METHODS).unwrap();
    let request = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let Action::Invoke(call) = profile
        .dispatch(Phase::Ready, request.to_string().as_bytes())
        .1
        .unwrap()
    else {
        panic!()
    };
    let mut steps = script.into_iter();
    let mut send = |name: &str, args: Value| {
        let (expected, value) = steps.next().expect("unexpected RPC or retry");
        assert_eq!(name, expected);
        if name == "thread/resume" {
            assert_eq!(
                args,
                json!({"threadId":"a","excludeTurns":true,"modelProvider":"saved"})
            );
        }
        if name == "thread/settings/update" {
            assert_eq!(
                args,
                json!({"threadId":"a","approvalPolicy":"never","sandboxPolicy":{"type":"dangerFullAccess"}})
            );
        }
        ((!value.is_null()).then_some(value).ok_or(BAD), vec![])
    };
    let result = execute(Edge { owner, send: &mut send }, "host", &call, "2026-01-01T00:00:00Z");
    assert!(steps.next().is_none());
    call.finish(result)
}

#[cfg(unix)]
#[test]
fn exact_owner_lifecycle_and_saved_provider() {
    let mut owner = Owner::default();
    let mut s = snapshot();
    s["thread"]["name"] = json!("first");
    let id = json!({"id":"a"});
    let unchanged = vec![
        ("thread/read", s.clone()),
        ("thread/name/set", json!({})),
        ("thread/read", s.clone()),
    ];
    assert_eq!(
        play(
            &mut owner,
            "renameSession",
            json!({"id":"a","options":{"title":"new"}}),
            unchanged
        ),
        Err(unknown("a"))
    );
    let cold = vec![("thread/loaded/list", json!({"data":["other"]}))];
    assert_eq!(play(&mut owner, "getSessionSettings", id.clone(), cold), Err(REFUSED));
    let opts = json!({"options":{"name":"first","cwd":"/root"}});
    assert_eq!(
        play(
            &mut owner,
            "createSession",
            opts.clone(),
            vec![("thread/start", Value::Null)]
        ),
        Err(unknown(""))
    );
    play(
        &mut owner,
        "getSessionSettings",
        id.clone(),
        vec![
            ("thread/loaded/list", json!({"data":["a"]})),
            ("thread/read", s.clone()),
            ("thread/resume", s.clone()),
        ],
    )
    .unwrap();
    assert!(owner.modes.is_empty());
    play(
        &mut owner,
        "createSession",
        opts,
        vec![
            ("thread/start", s.clone()),
            ("thread/name/set", json!({})),
            ("thread/read", s.clone()),
        ],
    )
    .unwrap();
    let state = play(
        &mut owner,
        "getPermissionState",
        id.clone(),
        vec![("thread/read", s.clone())],
    )
    .unwrap();
    assert_eq!(state["currentMode"], "default");
    assert_eq!(state["canSetMode"], true);
    let rename = json!({"id":"a","options":{"title":" new "}});
    let mut after = s.clone();
    after["thread"]["name"] = json!("new");
    let result = play(
        &mut owner,
        "renameSession",
        rename,
        vec![
            ("thread/read", s.clone()),
            ("thread/name/set", json!({})),
            ("thread/read", after),
        ],
    )
    .unwrap();
    assert_eq!(result["previousTitle"], "first");
    play(
        &mut owner,
        "archiveSession",
        id,
        vec![("thread/read", s), ("thread/archive", json!({}))],
    )
    .unwrap();
    assert!(owner.modes.is_empty());
}

#[cfg(unix)]
#[test]
fn only_exact_effective_event_confirms_one_write() {
    let opts = json!({"id":"a","options":{"mode":"fullAuto"}});
    for (thread, sandbox) in [
        ("a", "dangerFullAccess"),
        ("other", "dangerFullAccess"),
        ("a", "workspaceWrite"),
        ("a", ""),
    ] {
        let mut owner = Owner::default();
        assert_eq!(play(&mut owner, "setPermissions", opts.clone(), vec![]), Err(REFUSED));
        owner.modes.insert("a".into(), "default");
        let event = if sandbox.is_empty() {
            Value::Null
        } else {
            json!({"method":"thread/settings/updated","params":{"threadId":thread,"threadSettings":{"activePermissionProfile":null,"approvalPolicy":"never","sandboxPolicy":{"type":sandbox}}}})
        };
        let result = play(
            &mut owner,
            "setPermissions",
            opts.clone(),
            vec![
                ("thread/loaded/list", json!({"data":["a"]})),
                ("thread/read", snapshot()),
                ("thread/settings/update", event),
            ],
        );
        if thread == "a" && sandbox == "dangerFullAccess" {
            assert_eq!(result.unwrap()["ok"], true);
            assert_eq!(owner.modes["a"], "fullAuto");
        } else {
            assert_eq!(result, Err(unknown("a")));
            assert!(owner.modes.is_empty());
        }
    }
}
