use super::*;

#[test]
fn trusted_owner_w122_claude_status_uses_session_without_raw_transcript() {
    owner_ahap_public_flow("claude");
}

#[test]
fn trusted_owner_w122_opencode_ahap_create_start_task_and_read() {
    owner_ahap_public_flow("opencode");
}

#[test]
fn trusted_owner_other_ahap_types_use_same_public_create_read_and_restart() {
    for kind in ["codex", "zcode", "chatgpt", "zai"] {
        owner_ahap_public_flow(kind);
    }
}

#[test]
fn trusted_owner_other_ahap_types_keep_only_correlated_draft_warnings_for_every_outcome() {
    for outcome in ["refused", "unknown", "accepted"] {
        for correlation in ["exact", "uncorrelated", "none"] {
            owner_ahap_public_flow_with_warning("chatgpt", Some((outcome, correlation)));
        }
    }
}

fn owner_ahap_public_flow(kind: &str) {
    owner_ahap_public_flow_with_warning(kind, None);
}

fn owner_ahap_public_flow_with_warning(kind: &str, warning_case: Option<(&str, &str)>) {
    use std::io::{BufRead, BufReader, Write};
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_herder_native_stdio").into());
    let f = Fixture::new();
    f.migrate_v4();
    let script = f.root.join("adapter.py");
    fs::write(&script,r##"import json,os,sys,base64
harness=os.environ['AHAP_HARNESS']; home=os.environ['HOME']; events=os.path.join(home,'events.json')
def messages():
 return json.load(open(events)) if os.path.exists(events) else []
for line in sys.stdin:
 r=json.loads(line);m=r['method'];p=r.get('params',{})
 if m=='initialize':
  v={'harness':harness,'capabilities':{'methods':['init','createSession','sendMessage','getSession','getSessionMessages','getRawTranscript','listSessions','archiveSession'],'deliveryModes':['start'] if harness=='opencode' else ['queue']}}
  if harness=='chatgpt':v['capabilities']['foreignDraftWarnings']=True
  if harness=='claude':v['capabilities']['statusFromSession']=True
 elif m=='init':v=None
 elif m=='createSession':v={'id':'sesABC','harness':harness}
 elif m=='getSession':v={'id':'sesABC','harness':harness,'status':'idle','cwd':home,'currentTask':'fixture-task','lastActivity':'2026-12-28T00:00:00Z'}
 elif m=='listSessions':v=[{'id':'sesABC','harness':harness,'status':'idle','cwd':home}]
 elif m=='sendMessage':
  assert p['id']=='sesABC' and p['options']['queue'] is (harness!='opencode') and p['options']['activeTurnOnly'] is False and p['options']['inputId']
  if p['options']['message'].startswith('warningcase:') and harness=='chatgpt':
   _,outcome,correlation=p['options']['message'].split(':')
   v={'harness':harness,'sessionId':p['id'],'inputId':p['options']['inputId']}
   if outcome=='refused':v.update({'ok':False,'admission':'not_submitted','notSubmitted':True,'reason':'chatgpt_fill_refused'})
   elif outcome=='unknown':v.update({'ok':False,'admissionUnknown':True,'admission':'unknown','retryable':False})
   else:
    rows=messages();mid='msg_ABC'+str(len(rows));rows.append({'id':mid,'role':'user','text':p['options']['message']})
    with open(events,'w') as out:json.dump(rows,out)
    v.update({'ok':True,'admitted':True,'nativeInputMessageId':mid})
   if outcome!='refused':
    with open(os.path.join(home,'sent'),'a') as out:out.write('1')
   if correlation!='none':v['warning']={'code':'chatgpt_foreign_draft_restore_failed','path':'/fixture/backup.json','text':'synthetic draft'}
   if correlation=='uncorrelated':v.pop('harness')
   print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
   continue
  if p['options']['message']=='unknownmarker' and harness in ('chatgpt','zai'):
   with open(os.path.join(home,'sent'),'a') as out:out.write('1')
   stage,reason=('wait_route','wrong_native') if harness=='chatgpt' else ('userio_preclick','route_timeout')
   data={'method':'sendMessage','outcome':'unknown','retryable':False,'stage':stage,'reason':reason}
   print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32000,'message':'fixture-do-not-forward','data':data}}),flush=True)
   continue
  rows=messages(); mid='msg_ABC'+str(len(rows)); rows.append({'id':mid,'role':'user','text':p['options']['message']})
  with open(events,'w') as out:json.dump(rows,out)
  with open(os.path.join(home,'sent'),'a') as out:out.write('1')
  v={'ok':True,'admitted':True,'nativeInputMessageId':mid,'inputId':p['options']['inputId']}
  if harness=='chatgpt' and p['options']['message']=='secondmarker':v.update({'harness':harness,'sessionId':p['id'],'warning':{'code':'chatgpt_dot_attachment_count_mismatch','expected':1,'observed':0,'message':'untrusted free-form text','path':'untrusted extra path','previous_warning':{'code':'chatgpt_foreign_draft_restore_failed','text':'draft'}}})
  if p['options']['message']=='unknownmarker':v={'ok':True,'admitted':True}
 elif m=='getSessionMessages':v=messages()
 elif m=='archiveSession':
  assert p['id']=='sesABC'
  with open(os.path.join(home,'archived'),'a') as out:out.write('1')
  v={'ok':True,'sessionId':p['id']}
 elif m=='getRawTranscript':
  if harness=='claude':
   with open(os.path.join(home,'raw_calls'),'a') as out:out.write('1')
  v={'bytes_base64':base64.b64encode(json.dumps(messages()).encode()).decode(),'complete':True,'source':{'kind':'native-api','location':'fixture-session','format':'json'},'timestampCoverage':'none'}
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{"kind":kind,"principal":"owner","node":"node","instance":"opencode-fixture","executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,"ahap_base_url":if kind=="opencode" {Some("http://127.0.0.1:3456")} else {None},"code_home":f.root,"cwd":f.root}});
    fs::write(&f.profile, profile.to_string()).unwrap();
    let mut child = Command::new(&binary)
        .env("XDG_RUNTIME_DIR", &f.root)
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let call = |w: &mut std::process::ChildStdin,
                r: &mut BufReader<std::process::ChildStdout>,
                v: serde_json::Value| {
        writeln!(w, "{v}").unwrap();
        w.flush().unwrap();
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let meta = serde_json::json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}});
    let wrong = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":100,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":"foreign-instance","prompt":"forbidden","request_key":"foreign"}}}),
    );
    assert_eq!(wrong["result"]["isError"], true, "{wrong}");
    assert!(!f.root.join("sent").exists());
    let create = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":"opencode-fixture","prompt":"ahap prompt","request_key":"once"}}}),
    );
    assert_eq!(create["result"]["resultType"], "task", "{create}");
    let task = create["result"]["taskId"].as_str().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let result = loop {
        let result = call(
            &mut input,
            &mut output,
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{"_meta":meta,"taskId":task}}),
        );
        match result["result"]["status"].as_str() {
            Some("completed") => break result,
            Some("working") if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => panic!("{result}"),
        }
    };
    assert_eq!(result["result"]["status"], "completed", "{result}");
    assert_eq!(
        result["result"]["result"]["structuredContent"]["prompt"]["outcome"], "confirmed",
        "{result}"
    );
    let session = result["result"]["result"]["structuredContent"]["create"]["session_ref"]
        .as_str()
        .unwrap();
    if kind == "claude" {
        let status = call(
            &mut input,
            &mut output,
            serde_json::json!({"jsonrpc":"2.0","id":300,"method":"tools/call","params":{"_meta":meta,"name":"session_status","arguments":{"session_ref":session}}}),
        );
        assert_eq!(status["result"]["structuredContent"]["status"], "idle", "{status}");
        assert_eq!(status["result"]["structuredContent"]["currentTask"], "fixture-task", "{status}");
        assert_eq!(status["result"]["structuredContent"]["lastActivityAt"], 1798416000000u64, "{status}");
        assert!(status["result"]["structuredContent"].get("complete").is_none(), "a known status is whole: {status}");
        assert!(!f.root.join("raw_calls").exists(), "observation-only status must not call getRawTranscript: {status}");
    }
    let read = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":session}}}),
    );
    assert_eq!(
        read["result"]["structuredContent"]["page"]["messages"][0]["text"], "ahap prompt",
        "{read}"
    );
    assert_eq!(
        read["result"]["structuredContent"]["page"]["complete"],
        false
    );
    let direct = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":{"session_ref":session,"message":"must not send","mode":"current","expected_turn":"missing-fixture-turn","request_key":"direct-denied"}}}),
    );
    assert!(direct.to_string().contains("unsupported"), "{direct}");
    assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "1");
    let mode = if kind == "opencode" { "start" } else { "queue" };
    if let Some((outcome, correlation)) = warning_case {
        let args = serde_json::json!({"session_ref":session,"message":format!("warningcase:{outcome}:{correlation}"),"mode":mode,"request_key":"warning-once"});
        let start = call(&mut input, &mut output, serde_json::json!({"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":args}}));
        let id = start["result"]["taskId"].as_str().expect("warning case task");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let terminal = loop {
            let result = call(&mut input, &mut output, serde_json::json!({"jsonrpc":"2.0","id":32,"method":"tasks/get","params":{"_meta":meta,"taskId":id}}));
            match result["result"]["status"].as_str() {
                Some("completed") => break result,
                Some("working") if std::time::Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(20)),
                _ => panic!("warning fixture did not settle: {outcome}/{correlation}: {result}"),
            }
        };
        let result = &terminal["result"]["result"];
        let body = &result["structuredContent"];
        match outcome {
            "refused" => {
                assert_eq!(result["isError"], true, "{terminal}");
                assert_eq!(body["code"], "adapter_refused", "{terminal}");
                assert_eq!(body["retry"], "forbidden", "{terminal}");
                assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "1");
            }
            "unknown" => {
                assert_eq!(result["isError"], true, "{terminal}");
                assert_eq!(body["code"], "outcome_unknown", "{terminal}");
                assert_eq!(body["retry"], "forbidden", "{terminal}");
                assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "11");
            }
            _ => {
                assert_ne!(result["isError"], true, "{terminal}");
                assert_eq!(body["outcome"], "confirmed", "{terminal}");
                assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "11");
            }
        }
        if correlation == "exact" {
            assert_eq!(body["warning"], serde_json::json!({"code":"chatgpt_foreign_draft_restore_failed","path":"/fixture/backup.json","text":"synthetic draft"}), "{outcome}/{correlation}: correlated protected warning missing");
        } else {
            assert!(body.get("warning").is_none(), "{outcome}/{correlation}: uncorrelated warning was carried");
        }
        drop(input);
        let _ = child.wait();
        return;
    }
    let second_args = serde_json::json!({"session_ref":session,"message":"secondmarker","mode":mode,"request_key":"second-once"});
    let second = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":second_args}}),
    );
    assert_eq!(second["result"]["resultType"], "task", "{second}");
    let second_id = second["result"]["taskId"].as_str().unwrap();
    let second_deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let second_result = loop {
        let second_result = call(
            &mut input,
            &mut output,
            serde_json::json!({"jsonrpc":"2.0","id":32,"method":"tasks/get","params":{"_meta":meta,"taskId":second_id}}),
        );
        match second_result["result"]["status"].as_str() {
            Some("completed") => break second_result,
            Some("working") if std::time::Instant::now() < second_deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => panic!("{second_result}"),
        }
    };
    assert_eq!(
        second_result["result"]["status"], "completed",
        "{second_result}"
    );
    assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "11");
    if kind == "chatgpt" {
        let receipt = &second_result["result"]["result"]["structuredContent"];
        assert_eq!(receipt["outcome"], "confirmed", "the caption is admitted independently of the warning");
        assert!(receipt["native_receipt_id"].as_str().is_some_and(|id| id.contains("msg_ABC1")), "exact accepted message receipt: {receipt}");
        let warning = &receipt["warning"];
        assert_eq!(warning["code"], "chatgpt_dot_attachment_count_mismatch", "owner must receive the missing-file fact: {receipt}");
        assert_eq!((warning["expected"].as_u64(), warning["observed"].as_u64()), (Some(1),Some(0)));
        assert!(warning["message"].as_str().is_some_and(|m| m.contains('0') && m.contains('1') && !m.contains("untrusted")));
        assert!(warning.get("path").is_none(), "no arbitrary runner data");
        assert_eq!(warning["previous_warning"]["code"], "chatgpt_foreign_draft_restore_failed");
    }
    let duplicate = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":second_args}}),
    );
    assert_eq!(duplicate["result"]["taskId"], second_id, "{duplicate}");
    assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "11");
    let mut conflicting = second_args.clone();
    conflicting["message"] = serde_json::json!("different payload");
    let conflict = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":101,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":conflicting}}),
    );
    assert_eq!(
        conflict["result"]["structuredContent"]["code"], "idempotency_conflict",
        "{conflict}"
    );
    assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "11");
    let keys = [
        "sk-V8mT1xRb7Lw5NcJ2hYp9Gd4SfUe6AaOiKqWt",
        "ghp_V8mT1xRb7Lw5NcJ2hYp9Gd4SfUe6AaOiKqWt",
    ];
    let check_secrets = matches!(kind, "codex" | "claude" | "opencode");
    let original = format!("W122: {}", keys.join(" "));
    if check_secrets {
        let path = f.root.join("events.json");
        let mut rows: Vec<serde_json::Value> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        rows.push(serde_json::json!({"id":"w122-fixture-msg","role":"assistant","text":original}));
        fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
    }
    let exported = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":34,"method":"tools/call","params":{"_meta":meta,"name":"session_export","arguments":{"session_ref":session,"format":"native","inline":check_secrets}}}),
    );
    assert_eq!(
        exported["result"]["structuredContent"]["complete"], true,
        "{exported}"
    );
    if kind == "claude" {
        assert_eq!(
            fs::read_to_string(f.root.join("raw_calls")).unwrap(),
            "1",
            "ordinary session_export must call getRawTranscript: {exported}"
        );
    }
    if check_secrets {
        let read = call(
            &mut input,
            &mut output,
            serde_json::json!({"jsonrpc":"2.0","id":304,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":session}}}),
        );
        assert_w122(&f, kind, &keys, &original, &read, &exported);
    }
    let searched = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":35,"method":"tools/call","params":{"_meta":meta,"name":"search_sessions","arguments":{"query":"secondmarker"}}}),
    );
    assert_eq!(
        searched["result"]["structuredContent"]["total_hits"], 1,
        "{searched}"
    );
    let projects = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":36,"method":"tools/call","params":{"_meta":meta,"name":"discover_projects","arguments":{}}}),
    );
    assert_eq!(projects["result"]["isError"], false, "{projects}");
    let unknown_args = serde_json::json!({"session_ref":session,"message":"unknownmarker","mode":mode,"request_key":"unknown-once"});
    let unknown = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":102,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":unknown_args}}),
    );
    assert_eq!(unknown["result"]["resultType"], "task", "{unknown}");
    let unknown_task = unknown["result"]["taskId"].as_str().unwrap().to_owned();
    assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "111");
    let task_owned = task.to_owned();
    let session_owned = session.to_owned();
    drop(input);
    let _ = child.wait();
    let mut reopened = Command::new(&binary)
        .arg("--trusted-owner-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = reopened.stdin.take().unwrap();
    let mut output = BufReader::new(reopened.stdout.take().unwrap());
    let after_deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let after = loop {
        let after = call(
            &mut input,
            &mut output,
            serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tasks/get","params":{"_meta":meta,"taskId":task_owned}}),
        );
        match after["result"]["status"].as_str() {
            Some("completed") => break after,
            Some("working") if std::time::Instant::now() < after_deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => panic!("{after}"),
        }
    };
    assert_eq!(after["result"]["status"], "completed", "{after}");
    let after_read = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":{"session_ref":session_owned}}}),
    );
    assert_eq!(
        after_read["result"]["structuredContent"]["page"]["messages"][0]["text"], "ahap prompt",
        "{after_read}"
    );
    // Archived test conversations preserve messages and receipts; repeating the
    // exact archive key reads the core receipt instead of a second native call.
    for archive_id in [201, 202] {
        let archived = call(
            &mut input,
            &mut output,
            serde_json::json!({"jsonrpc":"2.0","id":archive_id,"method":"tools/call","params":{"_meta":meta,"name":"session_archive","arguments":{"session_ref":session_owned,"request_key":"cleanup-once"}}}),
        );
        assert_eq!(
            archived["result"]["structuredContent"]["archived"], true,
            "{archived}"
        );
    }
    assert_eq!(fs::read_to_string(f.root.join("archived")).unwrap(), "1");
    let unresolved = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":103,"method":"tasks/get","params":{"_meta":meta,"taskId":unknown_task}}),
    );
    assert_eq!(
        unresolved["result"]["result"]["structuredContent"]["code"], "outcome_unknown",
        "{unresolved}"
    );
    assert_eq!(
        unresolved["result"]["result"]["structuredContent"]["retry"], "forbidden",
        "{unresolved}"
    );
    let diagnostic = &unresolved["result"]["result"]["structuredContent"]["browser_diagnostic"];
    match kind {
        "chatgpt" => assert_eq!(
            diagnostic,
            &serde_json::json!({"stage":"wait_route","reason":"wrong_native"})
        ),
        "zai" => assert_eq!(
            diagnostic,
            &serde_json::json!({"stage":"userio_preclick","reason":"route_timeout"})
        ),
        _ => assert!(diagnostic.is_null()),
    }
    assert!(!unresolved.to_string().contains("fixture-do-not-forward"));
    let replay = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":104,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":unknown_args}}),
    );
    assert_eq!(replay["result"]["taskId"], unknown_task, "{replay}");
    assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "111");
    let stopped = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":105,"method":"tools/call","params":{"_meta":meta,"name":"session_stop","arguments":{"session_ref":session_owned,"request_key":"stop-once"}}}),
    );
    assert_eq!(
        stopped["result"]["structuredContent"]["hold"], "active",
        "{stopped}"
    );
    let blocked = call(
        &mut input,
        &mut output,
        serde_json::json!({"jsonrpc":"2.0","id":106,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":{"session_ref":session_owned,"message":"forbidden after stop","mode":mode,"request_key":"after-stop"}}}),
    );
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    assert_eq!(fs::read_to_string(f.root.join("sent")).unwrap(), "111");
    drop(input);
    let _ = reopened.wait();
}

fn assert_w122(
    f: &Fixture,
    kind: &str,
    keys: &[&str],
    original: &str,
    read: &serde_json::Value,
    exported: &serde_json::Value,
) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use herder::application::found_keys_hook::{Kept, before};

    let export = &exported["result"]["structuredContent"];
    let bytes = STANDARD.decode(export["bytes_base64"].as_str().unwrap()).unwrap();
    let archive_path = export["handle"]["path"].as_str().unwrap();
    assert_eq!(fs::read(archive_path).unwrap(), bytes, "{kind}: archived and inline snapshots differ");
    let read = &read["result"]["structuredContent"]["page"]["messages"];
    let archive: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for payload in [read.to_string(), exported.to_string(), String::from_utf8(bytes).unwrap()] {
        assert!(keys.iter().all(|key| !payload.contains(*key)), "{kind}: literal key leaked");
    }
    let fixture_text = |rows: &serde_json::Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "w122-fixture-msg")
            .unwrap()["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let marked = fixture_text(read);
    assert_eq!(marked, fixture_text(&archive), "{kind}: read and export disagree");
    let fields = marked.strip_prefix("W122: ").unwrap().split_whitespace().collect::<Vec<_>>();
    assert_eq!(fields.len(), 2, "{kind}: expected two marks");
    assert!(fields[0].starts_with("<secret:found-api-key-"));
    assert!(fields[1].starts_with("<secret:found-github-token-"));
    let kept: Vec<Kept> = serde_json::from_slice(
        &fs::read(f.root.join("agent-herder-found-keys.json")).unwrap(),
    ).unwrap();
    let filled = before(&serde_json::json!({"tool_input":{"command":marked}}), &kept);
    assert_eq!(filled["hookSpecificOutput"]["updatedInput"]["command"], original);
    println!("{kind}: read and decoded export: 0/2 literal keys, 2/2 identical marks; command: 2/2 restored");
}

#[test]
fn browser_unavailable_does_not_block_mcp_initialize_or_discovery() {
    let f = Fixture::new();
    f.migrate_v4();
    let adapter = f.root.join("lazy-adapter.py");
    fs::write(&adapter, r#"import json,os,sys,time
for line in sys.stdin:
 r=json.loads(line);m=r['method']
 with open(os.path.join(os.environ['HOME'],'trace'),'a') as out:out.write(m+'\n')
 if m=='initialize':v={'harness':'chatgpt','capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','sendMessage'],'deliveryModes':['queue']}}
 else:time.sleep(30);v=None
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&f.profile, serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "kind":"chatgpt","principal":"owner","node":"node","instance":"browser-fixture",
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":adapter,"code_home":f.root,"cwd":f.root}}).to_string()).unwrap();
    let driver = f.root.join("probe.py");
    fs::write(&driver, r#"import json,os,select,subprocess,sys
compat=os.environ.get('HERDER_V1_COMPAT_BINARY')
env=os.environ.copy();env['HERDER_NATIVE_COMMAND']=sys.argv[1]
p=subprocess.Popen([compat or sys.argv[1],'--trusted-owner-profile',sys.argv[2]],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=sys.stderr,text=True,bufsize=1)
def call(i,method,params):
 p.stdin.write(json.dumps({'jsonrpc':'2.0','id':i,'method':method,'params':params})+'\n');p.stdin.flush()
 assert select.select([p.stdout],[],[],5)[0], 'timeout '+method
 reply=json.loads(p.stdout.readline());assert 'result' in reply,reply
 return reply['result']
try:
 meta={'io.modelcontextprotocol/protocolVersion':'2026-07-28','io.modelcontextprotocol/clientCapabilities':{},'io.modelcontextprotocol/clientInfo':{'name':'lazy-fixture','version':'1'}}
 if compat:
  call(1,'initialize',{'protocolVersion':'2025-06-18','capabilities':{},'clientInfo':{'name':'lazy-fixture','version':'1'}})
  p.stdin.write(json.dumps({'jsonrpc':'2.0','method':'notifications/initialized'})+'\n');p.stdin.flush()
  result=call(2,'tools/call',{'name':'discover_instances','arguments':{}})
 else:
  call(1,'server/discover',{'_meta':meta})
  result=call(2,'tools/call',{'_meta':meta,'name':'discover_instances','arguments':{}})
 assert len(result['structuredContent']['instances'])==1,result
finally:
 p.stdin.close();p.wait(timeout=5)
"#).unwrap();
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_herder_native_stdio").into());
    let result = Command::new("/usr/bin/python3")
        .arg(driver)
        .arg(binary)
        .arg(&f.profile)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(f.root.join("trace")).unwrap(),
        "initialize\n"
    );
}
