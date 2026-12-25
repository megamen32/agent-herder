//! One claude.ai runner next to another harness: its sessions are listed like
//! everyone else's, and its failure never hides the other harness.
use super::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};

const ADAPTER: &str = r#"import json,os,sys
home=os.environ['HOME'];kind=os.environ['AHAP_HARNESS'];native='session_01'+kind
for line in sys.stdin:
 r=json.loads(line);m=r['method']
 if m=='initialize':v={'harness':kind,'capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','sendMessage'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 elif m=='getSession':v={'id':native,'harness':kind,'status':'idle','cwd':home}
 elif m=='listSessions':v={'broken':True} if os.path.exists(os.path.join(home,'broken')) else [{'id':native,'harness':kind,'status':'idle','title':'from '+kind,'cwd':home}]
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#;

fn owner(kind: &str) -> Fixture {
    let f = Fixture::new();
    f.migrate_v4();
    let script = f.root.join("adapter.py");
    fs::write(&script, ADAPTER).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "kind":kind,"principal":"owner","node":"node","instance":format!("{kind}-web"),
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
        "code_home":f.root,"cwd":f.root}});
    fs::write(&f.profile, profile.to_string()).unwrap();
    f
}

/// Stands in for `claude -p --cloud <session> ...` and keeps what it was sent.
fn cloud_cli(f: &Fixture) -> PathBuf {
    let cli = f.root.join("cloud-cli");
    let sent = f.root.join("sent");
    fs::write(&cli, format!(
        "#!/bin/sh\nprintf '%s|%s\\n' \"$3\" \"$6\" >> '{}'\nprintf '{{\"ok\":true,\"session_id\":\"%s\"}}' \"$3\"\n",
        sent.display())).unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    cli
}

#[test]
fn claude_sessions_are_listed_answered_and_a_broken_runner_hides_nobody() {
    let (claude, other) = (owner("claude"), owner("chatgpt"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .env_remove("CODEX_THREAD_ID")
        .env("HERDER_CLAUDE_WEB_CLI", cloud_cli(&claude))
        // No claude.ai login here: only the runner may talk to claude.ai.
        .env("HERDER_CLAUDE_WEB_CONFIG_DIR", &claude.root)
        .arg("--trusted-owner-profile")
        .arg(&claude.profile)
        .arg("--trusted-owner-profile")
        .arg(&other.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{},
        "io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}});
    let mut call = |name: &str, args: Value| -> Value {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"_meta":meta,"name":name,"arguments":args}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_ne!(reply["result"]["isError"], true, "{name}: {reply}");
        reply["result"]["structuredContent"].clone()
    };
    let titles = |page: &Value| -> Vec<String> {
        let mut titles: Vec<_> = page["sessions"].as_array().unwrap().iter()
            .map(|row| {
                assert!(row["session_ref"].is_string(), "{row}");
                row["title"].as_str().unwrap_or_default().to_owned()
            })
            .collect();
        titles.sort();
        titles
    };
    for kind in ["claude", "chatgpt"] {
        call("session_register", json!({"instance_ref":format!("{kind}-web"),
            "native_session_id":format!("session_01{kind}"),"request_key":"register"}));
    }

    let own = call("session_list", json!({"node_ref":"node","instance_ref":"claude-web"}));
    assert_eq!(titles(&own), ["from claude"], "{own}");
    for args in [json!({}), json!({"scope":"all"})] {
        let all = call("session_list", args);
        assert_eq!(titles(&all), ["from chatgpt", "from claude"], "{all}");
    }

    // The way back: an answer reaches the claude.ai session through any fleet.
    call("deliver_message", json!({"session_ref":"claude-web:session_01claude",
        "message":"answer","mode":"start","request_key":"reply"}));
    // A cloud session queues what it gets, so the mailbox's `queue` works too.
    call("deliver_message", json!({"session_ref":"claude-web:session_01claude",
        "message":"notice","mode":"queue","request_key":"notice"}));
    let sent = fs::read_to_string(claude.root.join("sent")).unwrap();
    assert!(sent.starts_with("session_01claude|") && sent.contains("answer"), "{sent}");
    assert!(sent.contains("notice"), "{sent}");
    assert_eq!(sent.lines().filter(|l| l.starts_with("session_01claude|")).count(), 2, "{sent}");

    fs::write(claude.root.join("broken"), "").unwrap();
    let partial = call("session_list", json!({"scope":"all"}));
    assert_eq!(titles(&partial), ["from chatgpt"], "{partial}");
    assert_eq!(partial["complete"], false, "{partial}");
    let failed = partial["sources"].as_array().unwrap().iter()
        .find(|source| source["instance_ref"] == "claude-web").unwrap();
    assert_eq!(failed["error"]["code"], "invalid_source_response", "{partial}");

    drop(input);
    let _ = child.wait();
}

/// The texts are what the CLI printed on the server on 25.12.2026. claude.ai
/// took nothing, so the sender hears that at once instead of "unknown", and the
/// closed door is not knocked on again.
#[test]
fn a_message_claude_ai_refuses_is_reported_as_not_sent() {
    let claude = owner("claude");
    let cli = claude.root.join("cloud-cli");
    fs::write(&cli, format!(r#"#!/bin/sh
echo "$3" >> '{}/tried'
case "$3" in
*locked) why='elevated session requires a trusted device (HTTP 403)' ;;
*) why="cloud session $3 is archived and cannot accept new messages" ;;
esac
echo "Error: failed to send message to cloud session $3: $why" >&2
exit 1
"#, claude.root.display())).unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .env_remove("CODEX_THREAD_ID")
        .env("HERDER_CLAUDE_WEB_CLI", &cli)
        .env("HERDER_CLAUDE_WEB_CONFIG_DIR", &claude.root)
        .arg("--trusted-owner-profile")
        .arg(&claude.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{}});
    let mut tell = |session: &str| -> Value {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"_meta":meta,"name":"deliver_message","arguments":{
                "session_ref":format!("claude-web:{session}"),"message":"hello",
                "mode":"queue","request_key":"once"}}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"]["structuredContent"].clone()
    };
    for (session, code) in [
        ("session_01locked", "cloud_session_needs_trusted_device"),
        ("session_01old", "cloud_session_archived"),
    ] {
        for _ in 0..2 {
            let answer = tell(session);
            assert_eq!(answer["code"], code, "{answer}");
            assert_eq!(answer["effect"], "none", "{answer}");
            assert_eq!(answer["receipt"]["state"], "failed", "{answer}");
        }
    }
    let tried = fs::read_to_string(claude.root.join("tried")).unwrap();
    assert_eq!(tried, "session_01locked\nsession_01old\n");
    drop(input);
    let _ = child.wait();
}

/// Reports every time somebody opens the file. Each try for the gate opens it once.
#[cfg(target_os = "linux")]
fn opens_of(path: &std::path::Path) -> fs::File {
    use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    let seen = unsafe { fs::File::from_raw_fd(fd) };
    let watch = unsafe { libc::inotify_add_watch(fd, name.as_ptr(), libc::IN_OPEN) };
    assert!(watch >= 0, "{}", std::io::Error::last_os_error());
    seen
}

/// The store is shared by all operations of herder: on the server 30 messages an
/// hour were refused because another one held it at that very moment. The gate is
/// let go only after it was tried again and again, so one try can never pass.
#[cfg(target_os = "linux")]
#[test]
fn a_message_waits_for_a_store_that_is_busy_for_a_moment() {
    let claude = owner("claude");
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .env_remove("CODEX_THREAD_ID")
        .env("HERDER_CLAUDE_WEB_CLI", cloud_cli(&claude))
        .env("HERDER_CLAUDE_WEB_CONFIG_DIR", &claude.root)
        .arg("--trusted-owner-profile")
        .arg(&claude.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{}});
    let mut tell = |key: &str| -> Value {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"_meta":meta,"name":"deliver_message","arguments":{
                "session_ref":"claude-web:session_01claude","message":"hello",
                "mode":"queue","request_key":key}}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"]["structuredContent"].clone()
    };
    assert_eq!(tell("free")["outcome"], "delivered");
    let gate = fs::metadata(&claude.gate).unwrap();
    let held = acquire_pinned(&claude.gate, gate.dev(), gate.ino()).unwrap();
    let mut opens = opens_of(&claude.gate);
    let holder = std::thread::spawn(move || {
        // The kernel merges equal events that nobody has read yet, so every read
        // that returns stands for at least one more try.
        let mut events = [0; 4096];
        for _ in 0..10 {
            assert!(opens.read(&mut events).unwrap() > 0);
        }
        drop(held);
    });
    let answer = tell("busy");
    assert_eq!(answer["outcome"], "delivered", "{answer}");
    holder.join().unwrap();
    drop(input);
    let _ = child.wait();
}

/// A runner that sees a channel of a connected account and a thread in it.
const CHANNEL_ADAPTER: &str = r#"import json,os,sys
kind=os.environ['AHAP_HARNESS']
rows={'chan_01Room':{'title':'bezhands','meta':{'sessionId':'session_01Now'}},
 'session_01Thread':{'title':'thread in it','parentThreadId':'chan_01Room'},
 'cmsg_01RoomNote':{'title':'side talk','parentThreadId':'chan_01Room','meta':{'sessionId':'session_01Now'}}}
rows={i:dict(r,id=i,harness=kind,status='idle') for i,r in rows.items()}
for line in sys.stdin:
 r=json.loads(line);m=r['method']
 if m=='initialize':v={'harness':kind,'capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','sendMessage'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 elif m=='getSession':v=rows.get(r['params']['id'])
 elif m=='listSessions':v=list(rows.values())
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#;

/// Nobody registers anything by hand: what the connected accounts hold shows up
/// by itself, threads under their channel, and all of it can be written to.
#[test]
fn channels_and_their_threads_register_themselves_and_take_messages() {
    let (claude, other) = (owner("claude"), owner("chatgpt"));
    fs::write(claude.root.join("adapter.py"), CHANNEL_ADAPTER).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .env_remove("CODEX_THREAD_ID")
        .env("HERDER_CLAUDE_WEB_CLI", cloud_cli(&claude))
        .env("HERDER_CLAUDE_WEB_CONFIG_DIR", &claude.root)
        .arg("--trusted-owner-profile")
        .arg(&claude.profile)
        .arg("--trusted-owner-profile")
        .arg(&other.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{},
        "io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}});
    let mut call = |name: &str, args: Value| -> Value {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"_meta":meta,"name":name,"arguments":args}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_ne!(reply["result"]["isError"], true, "{name}: {reply}");
        reply["result"]["structuredContent"].clone()
    };
    let mut rows = Vec::new();
    for _ in 0..50 {
        let page = call("session_list", json!({"node_ref":"node","instance_ref":"claude-web","scope":"all"}));
        rows = page["sessions"].as_array().unwrap().clone();
        if rows.len() == 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let row = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("{id}: {rows:?}"));
    assert_eq!(row("chan_01Room")["title"], "bezhands");
    assert_eq!(row("session_01Thread")["parent"], "chan_01Room");
    let children = call("session_list", json!({"node_ref":"node","instance_ref":"claude-web","parent":"chan_01Room"}));
    assert_eq!(children["sessions"].as_array().unwrap().len(), 2, "{children}");

    // A channel outlives its sessions, so a message goes to the one it has now.
    let targets = [("claude-web:chan_01Room", "session_01Now"), ("claude-web:cmsg_01RoomNote", "session_01Now"),
        (row("chan_01Room")["session_ref"].as_str().unwrap(), "session_01Now"),
        (row("session_01Thread")["session_ref"].as_str().unwrap(), "session_01Thread")];
    for (n, (target, _)) in targets.iter().enumerate() {
        call("deliver_message", json!({"session_ref":target,"message":format!("text {n}"),
            "mode":"start","request_key":format!("key-{n}")}));
    }
    let sent = fs::read_to_string(claude.root.join("sent")).unwrap();
    let to: Vec<_> = sent.lines().filter_map(|l| l.split_once('|')).map(|(to, _)| to).collect();
    assert_eq!(to, targets.map(|(_, to)| to), "{sent}");

    drop(input);
    let _ = child.wait();
}
