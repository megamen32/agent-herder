use super::*;

#[tokio::test]
async fn sync_notifies_only_consensual_stale_peer_and_keeps_owner_document() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().to_path_buf();
    let config = home.join(".config/agent-herder");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("herder.env"), "NOTIFY_CENTER_PROJECT=fixture\n").unwrap();
    let c = Arc::new(Context {
        policy_dir: home.join("policy"),
        home,
        host: "owner".into(),
        owner: Some("owner".into()),
        peers: ["stale", "current", "opted-out", "offline"]
            .map(str::to_owned)
            .to_vec(),
        identity: Mutex::default(),
        lock: Mutex::default(),
    });
    let expected = local::document(&c, "owner").unwrap();
    let revision = &expected["revision"];
    assert!(revision.as_str().is_some_and(|s| s.starts_with("sha256:")));
    let polled = Mutex::new(Vec::new());
    let notices = Mutex::new(Vec::new());
    let request = |host: &str, tool: &str, args: Value| {
        let reply = match tool {
            "common_settings_status" => {
                polled.lock().unwrap().push(host.to_owned());
                match host {
                    "offline" => None,
                    "current" => Some(json!({"optIn":true, "appliedRevision":revision})),
                    "stale" | "opted-out" => {
                        Some(json!({"optIn":host=="stale","appliedRevision":"older"}))
                    }
                    _ => panic!("unexpected peer"),
                }
            }
            "common_settings_notice" => {
                notices
                    .lock()
                    .unwrap()
                    .push((host.to_owned(), args.clone()));
                Some(json!({"optIn":true,"appliedRevision":args["revision"]}))
            }
            _ => panic!("unexpected peer tool"),
        };
        std::future::ready(reply)
    };
    let Json(view) = common_view(&c, true, request).await.unwrap();
    let mut polls = polled.into_inner().unwrap();
    polls.sort();
    assert_eq!(polls, ["current", "offline", "opted-out", "stale"]);
    assert_eq!(
        notices.into_inner().unwrap(),
        [("stale".to_owned(), json!({"revision":revision}))]
    );
    assert_eq!(view["ok"], true);
    assert_eq!(view["owner"], "owner");
    assert_eq!(view["document"], expected);
    assert_eq!(view["revision"], *revision);
    assert_eq!(
        view["document"]["environment"]["NOTIFY_CENTER_PROJECT"]["value"],
        "fixture"
    );
    assert_eq!(view["notParticipating"], json!(["opted-out"]));
    assert_eq!(view["unreachable"], json!(["offline"]));
    assert_eq!(view["confirmed"], 2);
    assert_eq!(view["total"], 3);
}
