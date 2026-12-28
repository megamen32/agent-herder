use super::*;

const RENAME_ADAPTER: &str = r#"import json,os,sys
from pathlib import Path
home=Path(os.environ['HOME'])
scenario=(home/'scenario').read_text()
title='Fixture current'
for line in sys.stdin:
 r=json.loads(line);m=r['method'];params=r.get('params',{})
 if (home/'live_title').exists():title=(home/'live_title').read_text()
 session={'id':'http-session','hostId':'fixture-host','harness':'chatgpt','title':title,'status':'idle','cwd':os.getcwd(),'lastActivity':'2026-12-25T00:00:00Z'}
 if m=='initialize':v={'harness':'chatgpt','capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','renameSession','sendMessage'],'deliveryModes':['queue'],'renameSessionExpectedTitleV1':scenario!='unsupported'}}
 elif m=='init':v=None
 elif m=='listSessions':v=[session]
 elif m=='getSession':v=session
 elif m=='getSessionMessages':v=[]
 elif m=='renameSession':
  first=not (home/'rename_marker').exists()
  expected_title='Explicit title' if first else 'Later explicit title'
  expected_prior='Fixture current' if first else 'Current native title'
  assert params=={'id':'http-session','options':{'title':expected_title,'expectedPriorTitle':expected_prior}},params
  with (home/'rename_marker').open('a') as marker:marker.write(json.dumps(params)+'\n')
  confirmed=scenario=='gone' or not first
  if confirmed:title=expected_title
  v={'ok':confirmed,'sessionId':'http-session','title':expected_title,'previousTitle':expected_prior,'renameReceiptType':'rename-expected-title-v1','state':'confirmed' if confirmed else 'unknown'}
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#;
async fn rename_case(scenario:&str) {
    let root=tempfile::Builder::new().prefix("herder-rename-").tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    fs::set_permissions(root.path(),fs::Permissions::from_mode(0o700)).unwrap();
    seed(root.path(),"chatgpt");
    fs::write(root.path().join("scenario"),scenario).unwrap();
    fs::write(root.path().join("adapter.py"),RENAME_ADAPTER).unwrap();
    let executable=root.path().join("fixture-python");
    fs::copy(fs::canonicalize("/usr/bin/python3").unwrap(),&executable).unwrap();
    fs::set_permissions(&executable,fs::Permissions::from_mode(0o700)).unwrap();
    let profile=root.path().join("owner.json");
    fs::write(&profile,json!({"database":root.path().join("state.db"),"gate":root.path().join("gate"),"generation":"generation","owner":{"kind":"chatgpt","principal":"owner","node":"fixture-host","instance":"fixture-instance","code_home":root.path(),"cwd":root.path(),"executable":executable,"ahap_script":root.path().join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}}).to_string()).unwrap();
    fs::set_permissions(&profile,fs::Permissions::from_mode(0o600)).unwrap();
    let (server,addr)=launch(root.path(),&profile);
    let client=reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(10)).build().unwrap();
    let endpoint=format!("http://{addr}/api/sessions/chatgpt/http-session/rename");
    let foreign=client.get(format!("{endpoint}?hostId=foreign")).send().await.unwrap();
    assert!(!foreign.status().is_success());
    let read=client.get(format!("{endpoint}?hostId=fixture-host")).send().await.unwrap().json::<Value>().await.unwrap();
    if scenario=="unsupported" {
      assert_eq!(read["state"],"unsupported");assert!(read.get("title").is_none());
      let refused=client.post(&endpoint).json(&json!({"hostId":"fixture-host","title":"Explicit title","expectedPriorTitle":"Fixture current","operationId":"11111111-2222-4333-8444-555555555555"})).send().await.unwrap().json::<Value>().await.unwrap();
      assert_eq!(refused["state"],"unsupported");
      assert!(!root.path().join("rename_marker").exists());return;
    }
    let target=json!({"hostId":"fixture-host","harness":"chatgpt","sessionId":"http-session"});
    assert_eq!(read,json!({"target":target,"state":"available","title":"Fixture current"}));
    let send=|expected:&str,id:&str| {
      let endpoint=endpoint.clone();let client=client.clone();let payload=json!({"hostId":"fixture-host","title":"Explicit title","expectedPriorTitle":expected,"operationId":id});
      async move {client.post(endpoint).json(&payload).send().await.unwrap().json::<Value>().await.unwrap()}
    };
    let other_tab=client.get(format!("{endpoint}?hostId=fixture-host")).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(other_tab,read,"two previews see the same title before any uncertain write");
    let first_id="11111111-2222-4333-8444-555555555555";
    assert_eq!(send("Stale prior",first_id).await["state"],"not_attempted");
    assert!(!root.path().join("rename_marker").exists());
    let first=send("Fixture current",first_id).await;
    let expected=if scenario=="gone"{"confirmed"}else{"unknown"};
    assert_eq!(first["state"],expected);
    assert_eq!(send("Fixture current",first_id).await,first);
    assert_eq!(send("Changed prior",first_id).await["state"],"not_attempted");
    if scenario=="unknown" {
        let changed_ack=json!({"hostId":"fixture-host","title":"Explicit title","expectedPriorTitle":"Fixture current","operationId":first_id,"priorUnknownAcknowledged":true});
        assert_eq!(client.post(&endpoint).json(&changed_ack).send().await.unwrap().json::<Value>().await.unwrap()["state"],"not_attempted");
        // A preview made before the uncertain effect cannot acknowledge it.
        // The native title remains unchanged, so prior-title equality alone is insufficient.
        let stale_tab=json!({"hostId":"fixture-host","title":"Later explicit title","expectedPriorTitle":"Fixture current","operationId":"bbbbbbbb-bbbb-4ccc-8ddd-eeeeeeeeeeee","priorUnknownAcknowledged":false});
        assert_eq!(client.post(&endpoint).json(&stale_tab).send().await.unwrap().json::<Value>().await.unwrap()["state"],"not_attempted");
        assert_eq!(fs::read_to_string(root.path().join("rename_marker")).unwrap().lines().count(),1);
    }
    drop(server);
    let (_restarted,addr)=launch(root.path(),&profile);
    let endpoint=format!("http://{addr}/api/sessions/chatgpt/http-session/rename");
    let replay=client.post(&endpoint).json(&json!({"hostId":"fixture-host","title":"Explicit title","expectedPriorTitle":"Fixture current","operationId":first_id})).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(replay,first);
    assert_eq!(fs::read_to_string(root.path().join("rename_marker")).unwrap().lines().count(),1);
    if scenario=="unknown" {
        fs::write(root.path().join("live_title"),"Current native title").unwrap();
        let preview=client.get(format!("{endpoint}?hostId=fixture-host")).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(preview,json!({"target":target,"state":"available","title":"Current native title","priorUnknown":true}));
        assert_eq!(fs::read_to_string(root.path().join("rename_marker")).unwrap().lines().count(),1,"preview never dispatches");
        let second_id="aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        let second=json!({"hostId":"fixture-host","title":"Later explicit title","expectedPriorTitle":"Current native title","operationId":second_id,"priorUnknownAcknowledged":true});
        fs::write(root.path().join("live_title"),"Changed after preview").unwrap();
        let stale=client.post(&endpoint).json(&second).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(stale["state"],"not_attempted");
        assert_eq!(fs::read_to_string(root.path().join("rename_marker")).unwrap().lines().count(),1);
        fs::write(root.path().join("live_title"),"Current native title").unwrap();
        let fresh=client.get(format!("{endpoint}?hostId=fixture-host")).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(fresh,preview);
        let accepted=client.post(&endpoint).json(&second).send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(accepted,json!({"target":target,"operationId":second_id,"state":"confirmed","title":"Later explicit title","previousTitle":"Current native title"}));
        assert_eq!(client.post(&endpoint).json(&second).send().await.unwrap().json::<Value>().await.unwrap(),accepted);
        assert_eq!(client.post(&endpoint).json(&json!({"hostId":"fixture-host","title":"Explicit title","expectedPriorTitle":"Fixture current","operationId":first_id})).send().await.unwrap().json::<Value>().await.unwrap(),first);
        assert_eq!(fs::read_to_string(root.path().join("rename_marker")).unwrap().lines().count(),2);
    }
}
#[tokio::test]
async fn named_rename_prior_and_exact_receipt_never_replay() {rename_case("gone").await;}
#[tokio::test]
async fn named_rename_unknown_allows_only_fresh_explicit_operation() {rename_case("unknown").await;}
#[tokio::test]
async fn named_rename_unsupported_has_no_native_effect() {rename_case("unsupported").await;}
