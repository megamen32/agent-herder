use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CodexHandoff {
    Cohort,
    Instance,
    Workspaces,
    WorkspacesOnly,
}

pub(super) fn exercise_codex_owner_recovery(scope: CodexHandoff) {
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, BufReader, Write},
        process::Child,
        thread,
        time::{Duration, Instant},
    };

    let f = Fixture::new();
    let fake = f.root.join("fake-codex");
    let instance_wide = scope == CodexHandoff::Instance;
    let workspaces = matches!(
        scope,
        CodexHandoff::Workspaces | CodexHandoff::WorkspacesOnly
    );
    if workspaces {
        fs::write(f.root.join("workspace-mode"), "").unwrap();
    }
    fs::write(&fake, r#"#!/usr/bin/python3
import json, os, sys, time
from pathlib import Path
home=Path(os.environ['CODEX_HOME'])
styles={'preserve':'openai','quota-reset':'openai','uncertain':'openai','disabled':'openai',
        'held':'openai','old-interrupt':'openai','manual-release':'openai','explicit-legacy':'openai',
        'unknown-quota':'retired','pending-question':'openai',
        'legacy-uncertain':'openai','outside-cohort':'openai','foreign-project':'openai'}
if (home/'new-native-chats').exists():
 styles.update(dict.fromkeys(('first','later-page','old','changed','completed','held-new','stale'),'openai'))
workspace_mode=(home/'workspace-mode').exists()
if workspace_mode:
 styles.update(dict.fromkeys(('fresh','healthy','legacy-fallback','late-fallback','rerouted','sibling','outside-cohort','held-new'),'opencodex'))
 styles.update(dict.fromkeys(('reviewed-'+str(i) for i in range(10)), 'openai'))
 styles['other-provider']='openai'
 styles['missing-provider']=None
loaded={}
started=int((home/'fake-codex').stat().st_mtime)-10
def cwd(target):
 if workspace_mode:
  if target in ('fresh','healthy','legacy-fallback','late-fallback','rerouted','other-provider','held-new'): return str(home/'transferred')
  if target in ('sibling','outside-cohort'): return str(home/'transferred-old')
 if target=='later-page': return str(home/'deep-workspace')
 if target=='foreign-project': return str(home/'other-project')
 return str(home/'unverified-route') if target=='unknown-quota' else str(home)
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 m,p=r['method'],r.get('params',{})
 target=p.get('threadId')
 if target=='foreign-project': (home/'touched-foreign-project').touch()
 sent=home/('sent-'+target) if target else None
 starts=sent.read_text().splitlines() if sent and sent.exists() else []
 previous='prior-'+target if target else None
 provider=loaded.get(target,styles.get(target))
 model='old-model' if provider=='retired' else 'gpt-fixture'
 item={'id':'user-'+target,'type':'userMessage','content':[{'type':'text','text':'fixture work'}]} if target else None
 kind='failed' if target in ('quota-reset','unknown-quota') else 'interrupted'
 if target in ('completed','healthy') or (target=='changed' and (home/'changed-observed').exists()): kind='completed'
 old={'id':previous,'status':kind,'startedAt':started,
      'completedAt':started+1 if kind=='failed' else None,'itemsView':'full','items':[item]}
 if kind=='failed':
  old['error']={'message':'quota','codexErrorInfo':'usageLimitExceeded'}
 if target in ('old-interrupt','manual-release','explicit-legacy','held'):
  # A later native userMessage has a caller-supplied clientId, including on automated input.
  item['clientId']='input-'+target
  old.update(status='failed',completedAt=started+1,
             error={'codexErrorInfo':{'responseTooManyFailedAttempts':{'httpStatusCode':429}}})
 if target=='stale':
  # Listed as fresh, yet its last work ended three hours ago.
  old.update(status='failed',startedAt=started-10800,completedAt=started-10799,
             error={'codexErrorInfo':{'responseTooManyFailedAttempts':{'httpStatusCode':429}}})
 turns=[old]
 if starts and target!='uncertain':
  added={'id':'recovered-'+target,'status':'inProgress','startedAt':int(time.time()),
         'itemsView':'summary','items':[{'id':'user-resumed','type':'userMessage','clientId':starts[0]}]}
  turns.append(added)
 active=len(turns)==2
 thread={'id':target,'cwd':cwd(target),'source':'cli','modelProvider':provider,'model':model,
         'status':{'type':'active','activeFlags':[]} if active else {'type':'idle' if target in loaded else 'notLoaded'},
         'turns':turns}
 if m=='initialize': v={'codexHome':str(home)}
 elif m=='thread/read':
  v={'thread':thread} if target in styles else {}
  if target=='preserve': (home/'probed-preserve').touch()
  if target=='old': (home/'probed-old').touch()
 elif m=='thread/list' and p.get('cwd') is None:
  (home/'listed').touch()
  assert p['sortKey']=='updated_at' and p['sortDirection']=='desc' and p['archived'] is False
  assert p['modelProviders']==[] and 'subAgentThreadSpawn' in p['sourceKinds']
  cursor=p.get('cursor')
  rows=[('held-new',started-2),('first',started),('completed',started-1),('stale',started-1)] if cursor is None else [
        ('later-page',started-4),('changed',started-3),('old',started-3*86400)]
  if workspace_mode:
   rows=[('sibling',started),('outside-cohort',started),('legacy-fallback',started)] if cursor is None else [
         ('healthy',started),('late-fallback',started),('rerouted',started),('fresh',started),('other-provider',started),('held-new',started)]
  assert cursor in (None,'next-page')
  v={'data':[{'id':x,'updatedAt':updated} for x,updated in rows],'nextCursor':'next-page' if cursor is None else None}
 elif m=='thread/list':
  page=int(p.get('cursor') or 0)
  if p['cwd']==cwd('later-page') and page<16:
   assert p['sortKey']=='updated_at' and p['sortDirection']=='desc'
   v={'data':[{'id':f'recent-{page}-{i}','cwd':p['cwd'],'source':'cli','status':{'type':'idle'}}
              for i in range(p['limit'])], 'nextCursor':str(page+1)}
  else:
   v={'data':[{'id':x,'cwd':cwd(x),'source':'cli','status':{'type':'idle' if x in loaded else 'notLoaded'}}
              for x in styles if cwd(x)==p.get('cwd')], 'nextCursor':None}
 elif m=='thread/turns/list' and target in styles:
  v={'data':[dict(turns[-1],itemsView=p.get('itemsView','summary'))],'nextCursor':None}
  if target=='changed': (home/'changed-observed').touch()
 elif m=='thread/goal/get':
  if target in styles: v={'goal':None}
  else:
   code=-32603 if target=='ses_Offline' else -32600
   message='reader unavailable' if target=='ses_Offline' else 'thread not found: '+('other' if target=='ses_WrongMiss' else target)
   print(json.dumps({'id':r['id'],'error':{'code':code,'message':message}}),flush=True)
   continue
 elif m=='thread/queue/list' and target in styles: v={'data':[],'nextCursor':None}
 elif m=='thread/loaded/list': v={'data':list(loaded),'nextCursor':None}
 elif m=='thread/items/list' and target in styles:
  v={'data':[{'turnId':t['id'],'item':i} for t in turns for i in t['items']],'nextCursor':None}
 elif m=='account/rateLimits/read':
  v={'rateLimits':{'limitId':'codex','primary':{'usedPercent':25,'resetsAt':int(time.time())+1200},
                   'secondary':{'usedPercent':30,'resetsAt':int(time.time())+1200}}}
 elif m=='account/read':
  v={'account':{'type':'chatgpt'},'requiresOpenaiAuth':True}
 elif m=='config/read':
  v={'config':{'model_provider':'openai','model_providers':{},
               'openai_base_url':'http://127.0.0.1:1' if p.get('cwd')==cwd('unknown-quota') else None}}
 elif m=='thread/resume' and target in styles:
  if target=='late-fallback':
   registry=home/'unfinished-sessions.json'
   saved=json.loads(registry.read_text())
   saved['sessions'].append({'harness':'codex','sessionId':target,'state':'active','quotaRecovery':{'state':'waiting'}})
   registry.write_text(json.dumps(saved))
  with (home/('attach-'+target)).open('a') as out: out.write(json.dumps(p)+'\n')
  loaded[target]=p.get('modelProvider',provider)
  if target=='rerouted': loaded[target]='openai'
  effective_model=p.get('model',model)
  v={'thread':dict(thread,modelProvider=loaded[target],model=effective_model,status={'type':'idle'}),
     'model':effective_model,'modelProvider':loaded[target],'cwd':cwd(target)}
 elif m=='turn/start' and target in styles:
  with (home/'send-order').open('a') as order: order.write(target+'\n')
  with sent.open('a') as out: out.write(p['clientUserMessageId']+'\n')
  assert target in loaded
  v={'turn':{'id':'recovered-'+target,'status':'inProgress'}} if target!='uncertain' else {}
 else: raise RuntimeError('unexpected '+m)
 print(json.dumps({'id':r['id'],'result':v}),flush=True)
"#).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let mut profile = json!({"database":f.db,"gate":f.gate,"generation":"generation",
        "owner":{"principal":"local-owner","node":"local","instance":"codex-test",
        "executable":fake,"code_home":f.root,"cwd":f.root}});
    fs::write(&f.profile, profile.to_string()).unwrap();

    let meta = recovery_client_meta();
    let launch = || launch_recovery_owner(&f);
    let close = |mut child: Child| {
        drop(child.stdin.take());
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    let mut provisioning = launch();
    let mut reader = BufReader::new(provisioning.stdout.take().unwrap());
    let cohort = [
        "preserve",
        "quota-reset",
        "uncertain",
        "disabled",
        "unknown-quota",
        "held",
        "old-interrupt",
        "manual-release",
        "explicit-legacy",
        "pending-question",
        "legacy-uncertain",
    ];
    for (id, target) in cohort
        .iter()
        .chain([&"outside-cohort"])
        .filter(|&&target| {
            !instance_wide && target != "preserve" && (!workspaces || target == "outside-cohort")
        })
        .enumerate()
    {
        let input = provisioning.stdin.as_mut().unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":id+1,"method":"tools/call",
            "params":{"_meta":meta,"name":"session_register","arguments":{"instance_ref":"codex-test",
                        "native_session_id":target,"request_key":format!("register-{target}")}}})).unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let result: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            result["result"]["structuredContent"]["address"]["native_session_id"], *target,
            "{result}"
        );
        if *target == "held" {
            let session = &result["result"]["structuredContent"]["session_ref"];
            writeln!(
                input,
                "{}",
                json!({"jsonrpc":"2.0","id":50,"method":"tools/call",
                "params":{"_meta":meta,"name":"session_stop","arguments":{
                            "session_ref":session,"request_key":"stop-before-recovery"}}})
            )
            .unwrap();
            input.flush().unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            let result: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                result["result"]["structuredContent"]["hold"], "active",
                "{result}"
            );
        }
    }
    close(provisioning);
    if instance_wide {
        fs::write(f.root.join("new-native-chats"), "").unwrap();
    }
    let write_settings = |within_minutes: u64| {
        let settings = json!({
            "version":8,"enabled":true,"recoverOnDisconnect":true,"recoverOnFailure":true,
            "waitForQuota":true,"fallbackForQuota":true,"recoverWithinMinutes":within_minutes,
            "sessions":[{"harness":"codex","sessionId":"disabled","cwd":f.root,
                         "enabled":false,"updatedAt":"2026-01-01T00:00:00Z"}]
        });
        fs::write(f.root.join("session-autostart.json"), settings.to_string()).unwrap();
    };
    write_settings(60);
    let activation = f.root.join("recovery-enabled.json");
    let stops = f.root.join("human-stops.json");
    let questions = f.root.join("human-requests.json");
    let choices = f.root.join("choices.json");
    let unfinished = f.root.join("unfinished-sessions.json");
    let write_stops = |interrupt_active: bool| {
        let mut rows = vec![
            json!({"harness":"codex","id":"held-new","active":true,
                "stop":{"id":"explicit-stop:held-new","reason":"explicit-stop"}}),
            json!({"harness":"codex","id":"explicit-legacy","active":true,"ignoredStopIds":[],
                "stop":{"id":"explicit-stop:fixture","reason":"explicit-stop","turnId":"stopped-explicit-legacy",
                        "at":"2000-01-01T00:00:00Z"}}),
        ];
        for (target, cleared_by) in [
            ("old-interrupt", "new-user-prompt"),
            ("manual-release", "explicit-resume"),
            ("held", "explicit-resume"),
        ] {
            let turn = format!("stopped-{target}");
            let mut row = json!({"harness":"codex","id":target,"active":interrupt_active || target == "old-interrupt","ignoredStopIds":[],
                "stop":{"id":turn,"reason":"interrupted","turnId":turn,"at":"2000-01-01T00:00:00Z"}});
            if target == "manual-release" {
                row["stop"]["id"] = json!("explicit-stop:manual");
                row["stop"]["reason"] = json!("explicit-stop");
            }
            if !interrupt_active && target != "old-interrupt" {
                // Model the release as persisted by the legacy writer.
                row["clearedBy"] = json!(cleared_by);
                row["clearedAt"] =
                    json!(chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).to_rfc3339());
                row["ignoredStopIds"] = json!([row["stop"]["id"]]);
            }
            rows.push(row);
        }
        fs::write(&stops, json!({"version":1,"sessions":rows}).to_string()).unwrap();
    };
    write_stops(true);
    fs::write(&choices, r#"{"version":1,"requests":[]}"#).unwrap();
    fs::write(
        &questions,
        json!({"version":1,"requests":[
            {"target":{"agent":"codex","sessionId":"pending-question"},"status":"pending"}
        ]})
        .to_string(),
    )
    .unwrap();
    fs::write(&unfinished, json!({"version":1,"sessions":[
        {"harness":"codex","sessionId":"legacy-uncertain","deliveryPending":true},
        {"harness":"codex","sessionId":"legacy-fallback","state":"active","quotaRecovery":{"state":"waiting"}}
    ]}).to_string()).unwrap();
    profile["owner"]["codex_recovery"] = json!({"autopilot_state_dir":f.root,
        "legacy_handoff":{"native_sessions":cohort,"activation_file":activation,
            "human_stops":stops,"human_requests":questions,"choices":choices,"unfinished_sessions":unfinished},
        "fallback_routes":[
        {"workspace":f.root,"provider":"openai","model":"gpt-fixture"},
        {"workspace":f.root.join("unverified-route"),"provider":"openai","model":"gpt-fixture"}
    ]});
    if instance_wide {
        let handoff = profile["owner"]["codex_recovery"]["legacy_handoff"]
            .as_object_mut()
            .unwrap();
        handoff.remove("native_sessions");
        handoff.insert("instance_wide".into(), true.into());
    }
    if workspaces {
        let handoff = &mut profile["owner"]["codex_recovery"]["legacy_handoff"];
        if scope == CodexHandoff::Workspaces {
            let mut exact = vec![String::from("preserve")];
            exact.extend((0..10).map(|i| format!("reviewed-{i}")));
            handoff["native_sessions"] = json!(exact);
        } else {
            handoff.as_object_mut().unwrap().remove("native_sessions");
        }
        handoff["workspaces"] =
            json!([{"cwd": f.root.join("transferred"), "provider": "opencodex"}]);
    }
    fs::write(&f.profile, profile.to_string()).unwrap();

    let mut staged = launch();
    if workspaces {
        for id in ["fresh", "healthy", "late-fallback", "rerouted"] {
            let status = recovery_wait_status(&mut staged, "codex", id);
            assert_eq!(status["reason"], "rust_recovery_handoff", "{id}: {status}");
            assert_eq!(status["recoveryOwner"], "rust", "{id}: {status}");
        }
        let mixed = scope == CodexHandoff::Workspaces;
        let explicit = recovery_wait_status(&mut staged, "codex", "preserve");
        assert_eq!(explicit["blocked"], mixed, "{explicit}");
        assert_eq!(
            explicit["recoveryOwner"].as_str(),
            mixed.then_some("rust"),
            "{explicit}"
        );
        for id in [
            "sibling",
            "outside-cohort",
            "other-provider",
            "legacy-fallback",
        ] {
            let status = recovery_wait_status(&mut staged, "codex", id);
            assert_eq!(status["blocked"], false, "{id}: {status}");
            assert!(status["recoveryOwner"].is_null(), "{id}: {status}");
            assert_eq!(status["mapped"], id == "outside-cohort", "{id}: {status}");
        }
        check_unmapped_recovery_fences(&mut staged, "codex");
        let unknown = recovery_wait_status(&mut staged, "codex", "missing-provider");
        assert_eq!(
            unknown["reason"], "native_recovery_ownership_unavailable",
            "{unknown}"
        );
        assert_eq!(unknown["complete"], false, "{unknown}");
        assert!(unknown["recoveryOwner"].is_null(), "{unknown}");
        let saved_registry = unfinished.with_extension("staged");
        fs::rename(&unfinished, &saved_registry).unwrap();
        let unknown = recovery_wait_status(&mut staged, "codex", "fresh");
        assert_eq!(unknown["blocked"], true, "{unknown}");
        assert_eq!(unknown["complete"], false, "{unknown}");
        assert!(unknown["recoveryOwner"].is_null(), "{unknown}");
        assert_eq!(
            recovery_wait_status(&mut staged, "codex", "sibling")["blocked"],
            false
        );
        fs::rename(saved_registry, &unfinished).unwrap();
        close(staged);
        assert!(!f.root.join("send-order").exists());
        fs::write(&activation, "true").unwrap();
        let mut child = launch();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !f.root.join("sent-fresh").exists() || mixed && !f.root.join("sent-preserve").exists()
        {
            assert!(
                Instant::now() < deadline,
                "expected both the new workspace chat and the unlisted explicit ID"
            );
            thread::sleep(Duration::from_millis(40));
        }
        // A read during the bounded dispatch can find the authority gate busy.
        // Read from this same owner once it releases the gate.
        for id in ["late-fallback", "rerouted"] {
            loop {
                let legacy = recovery_wait_status(&mut child, "codex", id);
                if legacy["code"] != "legacy_migration_unavailable" {
                    assert_eq!(legacy["blocked"], false, "{id}: {legacy}");
                    assert!(legacy["recoveryOwner"].is_null(), "{id}: {legacy}");
                    break;
                }
                assert!(Instant::now() < deadline, "{legacy}");
                thread::sleep(Duration::from_millis(40));
            }
            assert!(f.root.join(format!("attach-{id}")).exists());
            assert!(!f.root.join(format!("sent-{id}")).exists());
        }
        close(child);
        let db = Connection::open(&f.db).unwrap();
        let mut stmt = db
            .prepare("SELECT native_session_id FROM session_bindings ORDER BY native_session_id")
            .unwrap();
        let bound = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let sends = fs::read_to_string(f.root.join("send-order")).unwrap();
        let mut ids = sends.lines().collect::<Vec<_>>();
        let reviewed = ids.iter().filter(|id| id.starts_with("reviewed-")).count();
        // Both sources must advance on the first tick, even with more explicit
        // eligible IDs than the complete start budget. No ID starts twice.
        assert!(reviewed <= 3);
        assert_eq!(ids.iter().filter(|id| **id == "fresh").count(), 1);
        assert_eq!(
            ids.iter().filter(|id| **id == "preserve").count(),
            usize::from(mixed)
        );
        assert_eq!(ids.len(), 1 + usize::from(mixed) + reviewed);
        ids.extend(["late-fallback", "outside-cohort", "rerouted"]);
        ids.sort_unstable();
        assert_eq!(bound, ids);
        return;
    }
    let fence = recovery_wait_status(
        &mut staged,
        "codex",
        if instance_wide { "first" } else { "preserve" },
    );
    assert_eq!(fence["recoveryOwner"], "rust", "{fence}");
    assert_eq!(fence["reason"], "rust_recovery_handoff", "{fence}");
    assert_eq!(fence["blocked"], true, "{fence}");
    assert_eq!(fence["mapped"], false, "{fence}");
    if scope == CodexHandoff::Cohort {
        for (id, reason) in [
            ("old-interrupt", "rust_recovery_handoff"),
            ("explicit-legacy", "human_stop_active"),
            ("held", "human_stop_active"),
        ] {
            let status = recovery_wait_status(&mut staged, "codex", id);
            assert_eq!(status["blocked"], true, "{id}: {status}");
            assert_eq!(status["reason"], reason, "{id}: {status}");
            assert_eq!(status["recoveryOwner"], "rust", "{id}: {status}");
        }
    }
    if instance_wide {
        check_unmapped_recovery_fences(&mut staged, "codex");
    } else {
        assert!(f.root.join("probed-preserve").exists());
        assert_eq!(
            recovery_wait_status(&mut staged, "codex", "outside-cohort")["blocked"],
            false
        );
        let foreign = recovery_wait_status(&mut staged, "codex", "foreign-project");
        assert_eq!(foreign["blocked"], false, "{foreign}");
        assert_eq!(foreign["mapped"], false, "{foreign}");
        assert!(foreign["recoveryOwner"].is_null(), "{foreign}");
    }
    close(staged);
    let db = Connection::open(&f.db).unwrap();
    let bindings = |id: &str| {
        db.query_row(
            "SELECT COUNT(*) FROM session_bindings WHERE native_session_id=?1",
            [id],
            |r| r.get::<_, usize>(0),
        )
        .unwrap()
    };
    assert_eq!(bindings("preserve"), 0);
    assert!(!f.root.join("touched-foreign-project").exists());
    assert!(!f.root.join("attach-preserve").exists());
    assert!(!f.root.join("listed").exists());
    fs::write(&activation, "true").unwrap();

    let wait_for = |expected: usize| {
        let db = Connection::open(&f.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let count: usize = db
                .query_row(
                    "SELECT COUNT(*) FROM intents WHERE request_key LIKE 'codex-recovery:%'
                 AND state IN ('admitted','confirmed','unknown')",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            if count == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected {expected} durable admissions, saw {count}"
            );
            thread::sleep(Duration::from_millis(40));
        }
    };
    let recovered = launch();
    wait_for(if instance_wide { 2 } else { 4 });
    close(recovered);
    if scope == CodexHandoff::Cohort {
        for target in ["manual-release", "explicit-legacy", "held"] {
            assert!(
                !f.root.join(format!("attach-{target}")).exists(),
                "{target} resumed while held"
            );
            assert!(
                !f.root.join(format!("sent-{target}")).exists(),
                "{target} started while held"
            );
        }
        write_stops(false);
    }
    let rerun = launch();
    if scope == CodexHandoff::Cohort {
        wait_for(5);
    }
    // Wait for at least one normal owner tick against the same durable state.
    thread::sleep(Duration::from_secs(3));
    close(rerun);
    if instance_wide {
        assert_eq!(
            fs::read_to_string(f.root.join("send-order")).unwrap(),
            "first\nlater-page\n"
        );
        assert!(!f.root.join("probed-old").exists());
        assert!(!f.root.join("sent-stale").exists());
        assert!(f.root.join("changed-observed").exists());
        let db = Connection::open(&f.db).unwrap();
        let registered: Vec<String> = db.prepare(
            "SELECT b.native_session_id FROM session_bindings b JOIN intents i
             ON i.payload_hash LIKE 'register-v1:%' AND json_extract(i.native_receipt,'$.session_ref')=b.session_ref
             ORDER BY b.native_session_id"
        ).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(registered, ["changed", "first", "later-page"]);
        write_settings(600);
        let widened = launch();
        wait_for(3);
        close(widened);
        assert!(f.root.join("sent-stale").exists());
        return;
    }
    for target in [
        "preserve",
        "quota-reset",
        "uncertain",
        "old-interrupt",
        "manual-release",
    ] {
        let sends = fs::read_to_string(f.root.join(format!("sent-{target}"))).unwrap();
        assert_eq!(sends.lines().count(), 1, "{target}");
        assert!(sends.starts_with("codex-recovery:"));
        let attach = fs::read_to_string(f.root.join(format!("attach-{target}"))).unwrap();
        assert_eq!(attach.lines().count(), 1, "{target}");
        let params: Value = serde_json::from_str(attach.trim()).unwrap();
        assert_eq!(params["threadId"], target);
        assert!(params.get("modelProvider").is_none(), "{params}");
        assert_eq!(params["model"], "gpt-fixture", "{params}");
    }
    for target in [
        "disabled",
        "held",
        "explicit-legacy",
        "unknown-quota",
        "pending-question",
        "legacy-uncertain",
        "outside-cohort",
    ] {
        assert!(!f.root.join(format!("sent-{target}")).exists(), "{target}");
        assert!(
            !f.root.join(format!("attach-{target}")).exists(),
            "{target}"
        );
    }
    assert!(!f.root.join("listed").exists());
    assert!(!f.root.join("touched-foreign-project").exists());
    assert_eq!(bindings("foreign-project"), 0);
    assert_eq!(bindings("preserve"), 1);
    let registrations: usize = db
        .query_row(
            "SELECT COUNT(*) FROM intents WHERE request_key='codex-recovery-register:preserve'
         AND native_receipt IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(registrations, 1);
    let ids: Vec<String> = db.prepare(
        "SELECT b.native_session_id FROM intents i JOIN session_bindings b ON b.session_ref=i.target
         WHERE i.request_key LIKE 'codex-recovery:%' AND i.native_receipt IS NOT NULL ORDER BY b.native_session_id",
    ).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(
        ids,
        ["manual-release", "old-interrupt", "preserve", "quota-reset"]
    );
    let held: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM humanstop_holds h JOIN session_bindings b
         ON h.scope_ref='session:'||b.session_ref WHERE b.native_session_id='held'
         AND h.reason='mcp_stop' AND h.released_at IS NULL)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        held,
        "legacy release must preserve the explicit Rust session stop"
    );
}
