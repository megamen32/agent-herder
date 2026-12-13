use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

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
    let cli = root.join("cli");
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_qoder_ahap"))
        .env_clear()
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
    assert_eq!(rpc!("listSessions", {}).as_array().unwrap().len(), 2);
    assert_eq!(rpc!("getSession",{"id":"qs_test"})["model"], "Lite");
    assert_eq!(rpc!("getSessionMessages",{"id":"qs_test","limit":1})[0]["id"], "reply");
    assert_eq!(rpc!("resumeSession",{"id":"missing"})["ok"], false);
    assert_eq!(rpc!("resumeSession",{"id":"qs_test"})["ok"], true);
    assert_eq!(rpc!("sendMessage",{"id":"qs_test","options":{"message":"m","start":true}})["ok"], false);
    assert_eq!(rpc!("changeModel",{"id":"qs_test","model":"Ultimate"})["ok"], true);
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
