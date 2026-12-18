use serde_json::{Value,json};
use std::{io::{BufRead,BufReader,Write},process::{Command,Stdio},fs};

#[test]
fn fast_agent_file_adapter_and_runtime_script() {
    let temp=tempfile::tempdir().unwrap();
    let home=temp.path().canonicalize().unwrap();
    let bin=home.join("fast-agent");
    let python=home.join("python");
    use std::os::unix::fs::PermissionsExt;
    fs::write(&python,r##"#!/bin/sh
set -eu
test "$1" = -I
test "$(basename "$2")" = "fast-agent-create-session-$(sha256sum "$2" | cut -d' ' -f1).py"
test "$#" = 7
test "$HOME" = "$3"
test "$5" = fast-worker
mkdir -p "$HOME/sessions/test"
printf '{"session_id":"test","metadata":{"extras":{"herderManaged":true,"model":"passthrough"}}}' > "$HOME/sessions/test/session.json"
echo '{"id":"test"}'
"##).unwrap();
    fs::write(&bin,format!("#!{}\n",python.display())).unwrap();
    fs::set_permissions(&python,fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(home.join("fast-agent.yaml"),"default_model: passthrough").unwrap();
    let real=std::env::var_os("TEST_FAST_AGENT_BIN");
    let mut id=Value::Null;
    for mode in ["own","foreign","disabled"] {
        let mut cmd=Command::new(env!("CARGO_BIN_EXE_herder_fast_agent_ahap"));
        cmd.env_clear().current_dir(&home).env("FAST_AGENT_HOME",&home).env("MINIMAX_API_KEY","private-fixture")
            .env("FAST_AGENT_BIN",real.as_deref().unwrap_or(bin.as_os_str()))
            .env("HERDER_FAST_AGENT_OWN_HOME",if mode=="foreign"{temp.path().join("other")}else{home.clone()});
        if mode!="disabled" {cmd.env("HERDER_FAST_AGENT_RUNTIME","1");}
        let mut child=cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut out=BufReader::new(child.stdout.take().unwrap());
        let mut call=|method:&str,params:Value|{
            writeln!(child.stdin.as_mut().unwrap(),"{}",json!({"id":1,"jsonrpc":"2.0","method":method,"params":params})).unwrap();
            let mut line=String::new();
            out.read_line(&mut line).unwrap();
            let reply:Value=serde_json::from_str(&line).unwrap();
            assert!(reply.get("error").is_none(),"{method}: {line}");
            reply["result"].clone()
        };
        let hello=call("initialize",json!({"harness":"fast-agent","ahapVersion":"0.1"}));
        assert_eq!(hello["capabilities"]["methods"].as_array().unwrap().contains(&json!("sendMessage")),mode=="own");
        call("init",json!({}));
        if mode=="own" {
            let row=call("createSession",json!({"options":{"name":"fast-worker","model":"passthrough","cwd":home}}));
            id=row["id"].clone();
            assert_eq!(row["meta"]["readOnly"],false);
            if real.is_none(){
                fs::write(&bin,"#!/bin/sh\nset -eu\ntest \"$7\" = test\necho '{\"messages\":[{\"role\":\"assistant\",\"content\":\"pong\"}]}' > sessions/test/history_dev.json\n").unwrap();
                fs::set_permissions(&bin,fs::Permissions::from_mode(0o700)).unwrap();
            }
            assert_eq!(call("sendMessage",json!({"id":id,"options":{"message":"pong"}}))["ok"],true);
        } else {
            assert_eq!(call("listModels",json!({})),json!(["passthrough"]));
            assert_eq!(call("getSession",json!({"id":id}))["meta"]["readOnly"],true);
        }
        assert_eq!(call("getSessionMessages",json!({"id":id,"limit":1}))[0]["text"],"pong");
        if mode=="own" && real.is_none(){
            let queue=json!({"id":id,"options":{"queue":true,"message":"work"}});
            fs::write(&bin,"#!/bin/sh\necho 'Provider Error: private-fixture denied' >&2\nexit 1\n").unwrap();
            assert_eq!(call("sendMessage",queue.clone())["pending"],true);
            let error=(0..1000).find_map(|_|{
                let row=call("getSession",json!({"id":id}));
                (row["status"]=="error").then(||row["meta"]["lastError"].clone())
            }).unwrap();
            assert_eq!(error,"Provider Error: <redacted> denied");
            fs::write(&bin,"#!/bin/sh\nexec sleep 600\n").unwrap();
            assert_eq!(call("sendMessage",queue.clone())["pending"],true);
            assert_eq!(call("sendMessage",queue)["ok"],false);
            assert_eq!(call("stopSession",json!({"id":id}))["ok"],true);
            fs::remove_file(home.join("sessions/test/herder-execution.json")).unwrap();
        }
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }
}
