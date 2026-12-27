use herder::{
    adapters::external_registry::Backend,
    application::adapter_lease::{Phase, Store},
};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    process::Command,
};

// The first reader stops inside initialize, after the production claim. Only
// that request can be rejected; every subsequent app-server starts ready.
const FAKE: &str = r#"#!/usr/bin/python3 -I
import json, os, socket, sys
assert sys.argv[1] == 'app-server'
home = os.environ['CODEX_HOME']
assert home == os.getcwd() == os.environ['HOME']
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    reply = {'id': request['id']}
    if request['method'] == 'initialize':
        if not os.path.exists('ready'):
            with socket.socket(socket.AF_UNIX) as gate:
                gate.connect('initialize.sock')
                if gate.recv(1) == b'0':
                    reply['error'] = {'code': -32000, 'message': 'fixture cold start'}
                    print(json.dumps(reply), flush=True)
                    continue
        reply['result'] = {'codexHome': home}
    else:
        reply['result'] = {'data': [], 'nextCursor': None}
    print(json.dumps(reply), flush=True)
"#;

#[tokio::test]
async fn codex_ready_binds_but_rejected_initialize_stops_the_claim() {
    for cold in [false, true] {
        tokio::time::timeout(Duration::from_secs(40), exercise(cold))
            .await
            .unwrap_or_else(|_| panic!("Codex startup timed out (cold={cold})"));
    }
}

async fn exercise(cold: bool) {
    let root = super::authority();
    let home = root.path().canonicalize().unwrap();
    let gate = UnixListener::bind(home.join("initialize.sock")).unwrap();
    let fake = home.join("codex");
    fs::write(&fake, FAKE).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let state = home.join("autopilot");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        state.join("unfinished-sessions.json"),
        r#"{"version":1,"sessions":[]}"#,
    )
    .unwrap();
    let profile = home.join("owner.json");
    let config = json!({
        "database": home.join("state.db"), "gate": home.join("gate"), "generation":"generation",
        "owner": {"kind":"codex", "principal":"test-owner", "node":"http-node", "instance":"native",
            "code_home":home, "cwd":home, "executable":fake, "ahap_script":fake,
            "ahap_env":{"AHAP_CODEX_BIN":fake, "CODEX_HOME":home, "AHAP_CODEX_CWD":home}}
    })
    .to_string();
    fs::write(&profile, &config).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    let store = Store::new(&state, "http-node", "native").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder-http"))
        .kill_on_drop(true)
        .env_clear()
        .current_dir(&home)
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .env("AGENT_HERDER_PRODUCTION_OWNER", "rust")
        .env("AGENT_HERDER_AUTOPILOT_STATE_DIR", &state)
        .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
        .arg(&profile)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut first = None;
    let mut rejected = false;
    let mut unavailable = false;
    let addr = loop {
        tokio::select! {
            accepted = gate.accept(), if first.is_none() => {
                let (mut stream, _) = accepted.unwrap();
                let start = store.load().unwrap();
                assert_eq!(start.phase, Phase::Starting);
                assert_eq!(start.owner, Backend::Rust);
                assert_eq!(start.generation, 1);
                assert!(start.pending.is_none());
                first = Some(start);
                fs::write(home.join("ready"), []).unwrap();
                stream.write_all(if cold { b"0" } else { b"1" }).await.unwrap();
            }
            line = lines.next_line() => {
                let Some(line) = line.unwrap() else {
                    // Characterize the hosted failure until native startup gains retry.
                    assert!(cold && rejected && unavailable);
                    assert!(!child.wait().await.unwrap().success());
                    let start = first.expect("native initialize was bypassed");
                    let stopped = store.load().unwrap();
                    assert_eq!(stopped.phase, Phase::Stopped);
                    assert_eq!(stopped.owner, start.owner);
                    assert_eq!(stopped.generation, start.generation);
                    assert!(stopped.pending.is_none());
                    assert_eq!(fs::read_to_string(profile).unwrap(), config);
                    return;
                };
                eprintln!("cold={cold}: {line}");
                rejected |= line.contains("owner adapter startup unavailable")
                    && line.contains("fixture cold start");
                unavailable |= rejected && line.contains("production adapter unavailable or mismatched");
                if let Some(addr) = line.strip_prefix("herder-http: listening on ") {
                    assert!(!cold, "native startup changed; assert recovery on the original claim");
                    break addr.trim().to_owned();
                }
            }
        }
    };
    let start = first.expect("native initialize was bypassed");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    loop {
        let report: Value = client
            .get(format!("http://{addr}/api/preflight"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let adapters = &report["production"]["adapters"];
        if adapters == &json!([]) {
            continue;
        }
        assert_eq!(report["inventory_complete"], true, "{report}");
        assert_eq!(report["instances"], json!([["http-node", "native"]]));
        assert_eq!(
            adapters,
            &json!([{"node":"http-node", "instance":"native", "harness":"codex",
            "owner":"rust", "generation":start.generation}])
        );
        break;
    }
    let active = store.load().unwrap();
    assert_eq!(active.phase, Phase::PanelActive);
    assert_eq!(active.owner, start.owner);
    assert_eq!(active.generation, start.generation);
    assert!(active.pending.is_none());
    assert_eq!(fs::read_to_string(profile).unwrap(), config);
    assert!(child.try_wait().unwrap().is_none());
    child.kill().await.unwrap();
}
