use super::*;

async fn post(c: &Context, path: &str, body: Value) -> Value {
    // Exercise the same handler after its environment-token gate, using an
    // isolated process so other tests cannot observe a modified environment.
    let response = disarm::handle(
        State(c.clone()),
        OriginalUri(path.parse().unwrap()),
        Method::POST,
        HeaderMap::new(),
        Bytes::from(body.to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 100000)
            .await
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn scoped_disarm_and_stop_current() {
    const MARKER: &str = "HERDER_SCOPED_AUTOMATION_TEST_CHILD";
    if env::var_os(MARKER).is_none() {
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args(["scoped_disarm_and_stop_current", "--test-threads=1"])
            .env(MARKER, "1")
            .env("AGENT_HERDER_DISARM_TOKEN", "fixture")
            .env("AGENT_HERDER_FLEET_PEERS", "[]")
            .env_remove("AGENT_HERDER_UNFINISHED_SESSION_STORE")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let c = Context {
        server: None,
        harness: "codex".into(),
        dir: dir.path().into(),
        host: "fixture".into(),
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
        let disarm="/api/settings/automation/disarm";
        for (scope,forbidden) in [("/fixture/a",true),("/fixture/ab",true),("/fixture/a",false)]{
            assert_eq!(post(&c,disarm,json!({"source":"owner","scope":scope,"forbidden":forbidden})).await["applied"],true);
        }
        let stored=||serde_json::from_slice::<Value>(&fs::read(c.dir.join("automation-disarm.json")).unwrap()).unwrap();
        assert_eq!(stored()["records"][0]["forbidden"],false);
        assert_eq!(stored()["records"][1]["forbidden"],true);
        let row=|id:&str,cwd:&str,state:&str|json!({"sessionId":id,"harness":"codex","cwd":cwd,"state":state});
        fs::write(c.dir.join("unfinished-sessions.json"),json!({"version":1,"sessions":[row("selected","/fixture/a/sub","recovering"),row("sibling","/fixture/ab","active"),row("finished","/fixture/a","completed")],"inventory":[row("manual","/fixture/a","active")]}).to_string()).unwrap();
        let answer=post(&c,"/api/settings/automation/stop-current",json!({"source":"owner","scope":"/fixture/a","forbidden":false,"workKeys":["project|other"]})).await;
        assert_eq!(stored()["records"][0]["forbidden"],true);
        assert!(stored()["records"][0].get("workKeys").is_none());
        assert_eq!(answer["applied"],true);assert_eq!(answer["ok"],false);
        assert_eq!(answer["stopped"],json!([]));assert_eq!(answer["stillRunning"].as_array().unwrap().len(),1);
        assert_eq!(answer["stillRunning"][0]["sessionId"],"selected");
        assert_eq!(answer["stillRunning"][0]["stopAttempted"],false);
    });
}
