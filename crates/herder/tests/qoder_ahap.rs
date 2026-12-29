use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[cfg(unix)]
#[test]
fn configured_qoder_prefix() {
    use herder::adapters::external_registry::{Backend, Registry};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let runner = root.join("runner");
    let configured = root.join("configured");
    let session = root.join("session");
    let projects = root.join("projects/work");
    for dir in [&runner, &configured, &session, &projects] {
        fs::create_dir_all(dir).unwrap();
    }
    let row = json!({"type":"user","cwd":session,"message":{"content":"Inspect"}});
    fs::write(projects.join("qs_test.jsonl"), format!("{row}\n")).unwrap();
    let cli = root.join("cli");
    let src = root.join("cli.rs");
    fs::write(
        &src,
        r#"fn main() {
        let args: Vec<_> = std::env::args().skip(1).collect();
        let name = if args.ends_with(&["--version".into()]) { "version" }
            else if args.ends_with(&["--list-models".into()]) {
                println!("MODEL\nUltimate\nLite"); "catalog"
            } else { "resume" };
        let marker = std::env::var("FAKE_QODER_MARKER").unwrap();
        std::fs::write(name, format!("{marker}\0{}", args.join("\0"))).unwrap();
    }"#,
    )
    .unwrap();
    assert!(Command::new("rustc")
        .arg(src)
        .arg("-o")
        .arg(&cli)
        .status()
        .unwrap()
        .success());
    let config = json!([{
        "harness":"qoder", "command":env!("CARGO_BIN_EXE_herder_qoder_ahap"), "cwd":runner,
        "env":{"HOME":root,"QODER_DIR":root,"QODER_BIN":cli,"QODER_CWD":configured,
               "FAKE_QODER_MARKER":"dummy","QODER_ARGS":json!(["--dummy", "a b;$HOME"]).to_string()}
    }]);
    let client = Registry::parse(Some(&config.to_string()))
        .unwrap()
        .candidate("qoder", "fixture", Backend::Rust, root)
        .unwrap()
        .connect(&[])
        .unwrap();
    assert_eq!(
        client.call("listModels", json!({})).unwrap(),
        json!(["Ultimate", "Lite"])
    );
    let send = json!({"id":"qs_test","options":{"message":"Continue"}});
    assert_eq!(client.call("sendMessage", send).unwrap()["ok"], true);
    client.stop_verified().unwrap();
    for (path, tail) in [
        (configured.join("version"), "--version"),
        (configured.join("catalog"), "--list-models"),
        (
            session.join("resume"),
            "-p\0Continue\0--resume\0qs_test\0--output-format\0json",
        ),
    ] {
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            format!("dummy\0--dummy\0a b;$HOME\0{tail}")
        );
    }
}

#[test]
fn qoder_stdio() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("projects/work");
    fs::create_dir_all(&dir).unwrap();
    for id in ["qs_test", "other"] {
        let user = json!({"type":"user","cwd":root,"message":{"content":"Inspect"}});
        let reply = json!({"type":"assistant","uuid":"reply","message":{"model":"Lite","content":[{"type":"text","text":"Done"}]}});
        fs::write(dir.join(format!("{id}.jsonl")), format!("broken\n{user}\n{reply}")).unwrap();
    }
    fs::write(dir.join("bad.jsonl"), "broken").unwrap();
    let cli = root.join(if cfg!(windows) { "cli.exe" } else { "cli" });
    let src = root.join("cli.rs");
    fs::write(
        &src,
        r#"fn main(){
 let args:Vec<_>=std::env::args().skip(1).collect();
 match args[0].as_str(){
 "--version"=>(),"--list-models"=>println!("MODEL\nUltimate\nLite"),
 _=>match args[1].as_str(){
 "fail"=>std::process::exit(1),
 "wait"=>{std::fs::write(&args[3],std::process::id().to_string()).unwrap();loop{std::thread::park()}},
 _=>std::fs::write("args",args.join(" ")).unwrap()}}
 }"#,
    )
    .unwrap();
    assert!(Command::new("rustc").arg(src).arg("-o").arg(&cli).status().unwrap().success());
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder_qoder_ahap"));
    command.env_clear();
    #[cfg(windows)]
    if let Some(systemroot) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", systemroot);
    }
    let mut child = command
        .env("HOME", root)
        .env("QODER_DIR", root)
        .env("QODER_BIN", cli)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut send = |id: u32, method: &str, params: Value| {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).unwrap()
    };
    let mut read = || {
        let mut s = String::new();
        output.read_line(&mut s).unwrap();
        serde_json::from_str::<Value>(&s).unwrap()
    };
    macro_rules! rpc {
        ($m:literal,$p:tt) => {{
            send(1, $m, json!($p));
            let r = read();
            assert_eq!(r["id"], 1, "{r}");
            r.get("result").expect("AHAP error").clone()
        }};
    }
    assert_eq!(rpc!("initialize",{"harness":"qoder","ahapVersion":"0.1"})["harness"], "qoder");
    assert!(rpc!("init", {}).is_null());
    assert_eq!(rpc!("listModels", {}), json!(["Ultimate", "Lite"]));
    let sessions = rpc!("listSessions", {});
    let sessions = sessions.as_array().unwrap();
    assert_eq!(sessions.len(), 3);
    // Qoder keeps a fallback session even when every transcript line is malformed.
    let bad = sessions.iter().find(|s| s["id"] == "bad").unwrap();
    assert_eq!(bad["title"], "Untitled Qoder session");
    assert_eq!(rpc!("getSession",{"id":"qs_test"})["model"], "Lite");
    assert_eq!(rpc!("getSessionMessages",{"id":"qs_test","limit":1})[0]["id"], "reply");
    assert_eq!(rpc!("resumeSession",{"id":"missing"})["ok"], false);
    assert_eq!(rpc!("resumeSession",{"id":"qs_test"})["ok"], true);
    assert_eq!(rpc!("sendMessage",{"id":"qs_test","options":{"message":"m","start":true}})["ok"], false);
    assert_eq!(rpc!("changeModel",{"id":"qs_test","model":"Ultimate"})["ok"], true);
    #[cfg(not(unix))]
    {
        // Local archive/config reads and the real fake CLI model/version
        // calls above remain available. No uncontained session send or
        // external PID stop is attempted on this platform.
        assert_eq!(rpc!("getSession",{"id":"qs_test"})["status"], "unknown");
        let refused = rpc!("sendMessage",{"id":"qs_test","options":{"message":"Continue","queue":false}});
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"], "Qoder send requires verified native process containment");
        assert!(!root.join("args").exists());
        let stop = rpc!("stopSession",{"id":"other"});
        assert_eq!(stop["ok"], false);
        assert_eq!(stop["error"], "External Qoder process discovery unsupported platform");
        drop(input);
        assert!(child.wait().unwrap().success());
    }
    #[cfg(unix)]
    {
        assert_eq!(rpc!("sendMessage",{"id":"qs_test","options":{"message":"Continue","queue":false}})["ok"], true);
        assert_eq!(
            fs::read_to_string(root.join("args")).unwrap(),
            "-p Continue --resume qs_test --output-format json --model Ultimate"
        );
        assert_eq!(rpc!("sendMessage",{"id":"qs_test","options":{"message":"fail"}})["ok"], false);
        assert_eq!(rpc!("stopSession",{"id":"other"})["ok"], false);
        assert_eq!(rpc!("sendMessage",{"id":"other","options":{"message":"wait","queue":true}})["ok"], true);
        send(2, "sendMessage", json!({"id":"qs_test","options":{"message":"wait"}}));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let pid = |id| loop {
            if let Ok(n) = fs::read_to_string(root.join(id))
                && let Ok(pid) = n.parse::<i32>()
            {
                break pid;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now()
        };
        let (a, b) = (pid("qs_test"), pid("other"));
        send(3, "stopSession", json!({"id":"qs_test"}));
        let mut replies = [read(), read()];
        replies.sort_by_key(|r| r["id"].as_u64());
        assert_eq!(replies[0]["result"]["ok"], false);
        assert_eq!(replies[1]["result"]["ok"], true);
        assert_eq!(unsafe { libc::kill(a, 0) }, -1);
        assert_eq!(unsafe { libc::kill(b, 0) }, 0);
        fs::remove_file(root.join("qs_test")).unwrap();
        send(4, "sendMessage", json!({"id":"qs_test","options":{"message":"wait"}}));
        let c = pid("qs_test");
        drop(input);
        assert!(child.wait().unwrap().success());
        assert_eq!(unsafe { libc::kill(b, 0) }, -1);
        assert_eq!(unsafe { libc::kill(c, 0) }, -1);
    }
}
