use super::{errors::*, status::*, types::*};
use crate::adapters::codex::connection::{CodexInstance, RpcError};
use crate::domain::address::{InstanceRef, NodeRef, SessionAddress};
use crate::domain::adapter::{DispatchPlan, NativeReceipt, NativeSessionControl, RequestKey, SendMode, SubmitError};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Mutex, time::{Duration, Instant}};

mod delivery_tests;
mod interrupt_tests;
mod status_tests;

    static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

    fn fixture_lock() -> std::sync::MutexGuard<'static, ()> {
        FIXTURE_LOCK.lock().unwrap()
    }
    struct ControlFixture {
        // Drop the controller (and reap its child) before removing the directory.
        control: CodexControl,
        root: tempfile::TempDir,
    }

    fn fake_control(server_body: &str, timeout: Duration) -> ControlFixture {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(&home).unwrap();
        // The script is closed before launch and read by a stable executable.
        fs::write(root.path().join("app-server"), server_body).unwrap();
        let instance = InstanceRef {
            node: NodeRef("test-node".into()),
            instance_id: "test-instance".into(),
        };
        let mut control = CodexControl::open(
            CodexInstance {
                instance_id: instance.instance_id.clone(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: home,
                cwd: root.path().to_path_buf(),
                socket_path: None,
            },
            instance,
            Duration::from_secs(2),
        )
        .unwrap();
        // Initialization is setup, not part of the operation's bounded budget.
        control.timeout = timeout;
        ControlFixture { control, root }
    }

    fn fixture_server(extra: &str) -> String {
        format!(
            "import json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'turn/start': result={{'turn':{{'id':'turn-1'}}}}\n elif m == 'turn/steer': result={{'turnId':p['expectedTurnId']}}\n elif m == 'thread/start': result={{'thread':{{'id':'thread-1'}}}}\n elif m == 'thread/items/list': result={{'data':[{{'turnId':'turn-1','item':{{'type':'userMessage','clientId':'request-1'}}}}], 'nextCursor':None}}\n elif m == 'initialize': result={{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}\n else: result={{}}\n {extra}\n print(json.dumps({{'id':r['id'],'result':result}}), flush=True)\n"
        )
    }

    fn interrupt_server(readback: &str) -> String {
        format!(
            "import json, os, sys\nstatus='inProgress'\ninterrupts=0\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}\n elif m == 'thread/turns/list': result={{'data':[{{'id':'turn-exact','status':status}}], 'nextCursor':None}}\n elif m == 'turn/interrupt':\n  interrupts += 1\n  assert interrupts == 1\n  assert p == {{'threadId':'thread-exact','turnId':'turn-exact'}}\n  status='{}'\n  continue\n else: result={{}}\n print(json.dumps({{'id':r['id'],'result':result}}), flush=True)\n",
            readback
        )
    }

    fn interrupt_target(control: &CodexControl, thread: &str) -> SessionAddress {
        SessionAddress {
            instance: control.instance().clone(),
            native_session_id: thread.into(),
        }
    }

#[test]
fn native_user_input_overlapping_id_responds_once_on_exact_control() {
    let _lock=fixture_lock();
    let fixture=fake_control(r#"
import json, os, sys
count=0
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 if 'method' not in r:
  count+=1
  assert count==1
  assert r=={'id':question_id,'result':{'answers':{'color':{'answers':['blue']},'note':{'answers':['user_note: hello']}}}}
  print(json.dumps({'method':'serverRequest/resolved','params':{'threadId':'thread-1','requestId':question_id}}),flush=True)
  continue
 if r['method']=='initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}
 else:
  assert r['method']=='fixture/question'
  question_id=r['id']
  def ask(i, item, qs):
   print(json.dumps({'id':i,'method':'item/tool/requestUserInput','params':{'threadId':'thread-1','turnId':'turn-1','itemId':item,'isBlocking':True,'questions':qs}}),flush=True)
  ask(question_id,'item-1',[{'id':'color','header':'Choice','question':'Pick','options':[{'label':'blue','description':'Blue'}]},{'id':'note','header':'Note','question':'Explain','options':None}])
  ask('secret-id','item-2',[{'id':'password','header':'Sensitive','question':'DO_NOT_DISPLAY','isSecret':True,'options':None}])
  print(json.dumps({'id':'approval-id','method':'item/commandExecution/requestApproval','params':{'threadId':'thread-1'}}),flush=True)
  result={'accepted':True}
 print(json.dumps({'id':r['id'],'result':result}),flush=True)
"#,Duration::from_secs(2));
    let control=&fixture.control;
    let reply=control.state.lock().unwrap().connection.request("fixture/question",json!({}),Duration::from_secs(2)).unwrap();
    assert_eq!(reply,json!({"accepted":true}));
    let rows=control.pending_user_input().unwrap();
    assert_eq!(rows.len(),2);
    let ordinary=rows.iter().find(|r|r["kind"]=="user").unwrap();
    let secret=rows.iter().find(|r|r["kind"]=="secret").unwrap();
    assert_eq!(secret["read_only"],true);
    assert!(secret.get("fields").is_none());
    assert!(!secret.to_string().contains("DO_NOT_DISPLAY"));
    let id=ordinary["id"].as_str().unwrap();
    let answers=std::collections::BTreeMap::from([("color".into(),"blue".into()),("note".into(),"hello".into())]);
    assert!(control.answer_user_input(&interrupt_target(control,"foreign"),id,&answers).is_err());
    let target=interrupt_target(control,"thread-1");
    assert!(control.answer_user_input(&target,secret["id"].as_str().unwrap(),&answers).is_err());
    assert!(control.answer_user_input(&target,id,&std::collections::BTreeMap::new()).is_err());
    assert!(control.answer_user_input(&target,id,&answers).unwrap());
    assert!(control.answer_user_input(&target,id,&answers).is_err());
    assert_eq!(control.pending_user_input().unwrap().len(),1);
}
