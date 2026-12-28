use super::*;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

#[tokio::test]
async fn address_selects_one_owner_or_the_actual_primary() {
    let owners = ["one", "two", "three"].map(|id| Owner {
        instance: id.into(),
        node: "host".into(),
        knows: Arc::new(move |session| Some(session == "shared" || session == id)),
        call: Arc::new(move |_, _| Box::pin(async move { Ok(json!(id)) })),
    });
    let primary = owners[1].call.clone();
    let owners: Arc<Vec<Owner>> = Arc::new(owners.into());
    let send = compose(move || owners.clone(), primary);
    for (args, expected) in [
        (json!({"instance_ref":"three"}), "three"),
        (json!({"session_ref":"one"}), "one"),
        (json!({"session_ref":"shared"}), "two"),
        (json!({"session_ref":"unknown"}), "two"),
        (json!({}), "two"),
    ] {
        assert_eq!(send("session_stop".into(), args).await.unwrap(), expected);
    }
}

async fn discover(hung: bool) -> Value {
    let owners = ["one", "two", "three"].map(|id| Owner {
        instance: id.into(),
        node: "host".into(),
        knows: Arc::new(|_| Some(false)),
        call: Arc::new(move |tool, _| {
            Box::pin(async move {
                assert_eq!(tool, "discover_instances");
                if hung && id == "two" {
                    std::future::pending::<()>().await;
                }
                Ok(json!({"instances":[id],"complete":true}))
            })
        }),
    });
    socket_call(owners.into(), "discover_instances", json!({})).await
}

async fn socket_call(owners: Vec<Owner>, tool: &str, args: Value) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesh");
    let listener = service::bind(&path).unwrap();
    let primary = owners[0].call.clone();
    let task = tokio::spawn(service::serve(
        listener,
        Default::default(),
        compose(
            {
                let owners = Arc::new(owners);
                move || owners.clone()
            },
            primary,
        ),
    ));
    let mut socket = UnixStream::connect(path).await.unwrap();
    let request =
        json!({"peer":"a".repeat(64),"task_id":"test","body":{"tool":tool,"arguments":args}});
    socket
        .write_all(request.to_string().as_bytes())
        .await
        .unwrap();
    socket.shutdown().await.unwrap();
    let mut bytes = Vec::new();
    socket.read_to_end(&mut bytes).await.unwrap();
    task.abort();
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
    reply["result"].clone()
}

#[tokio::test]
async fn socket_reads_each_owners_remaining_pages() {
    let owners = || {
        ["a", "b", "done"].map(|id| Owner {
        instance: id.into(),
        node: "host".into(),
        knows: Arc::new(|_| Some(false)),
        call: Arc::new(move |_, args| {
            Box::pin(async move {
                if id == "done" {
                    Ok(json!({"sessions":[id],"complete":true}))
                } else if args["cursor"].is_null() {
                    Ok(json!({"sessions":[id],"complete":false,"next_cursor":id}))
                } else {
                    assert_eq!(args["cursor"], id);
                    Ok(json!({"sessions":[format!("{id}2")],"complete":true,"next_cursor":null}))
                }
            })
        }),
    })
    };
    let first = socket_call(owners().into(), "session_list", json!({})).await;
    assert_eq!(first["sessions"], json!(["a", "b", "done"]));
    assert_eq!(first["complete"], false);
    assert!(first["next_cursor"].is_string());
    let data = socket_call(
        owners().into(),
        "session_list",
        json!({"cursor":first["next_cursor"]}),
    )
    .await;
    assert_eq!(data["sessions"], json!(["a2", "b2"]));
    assert_eq!(data["sources"].as_array().unwrap().len(), 2);
    assert_eq!(data.get("next_cursor"), Some(&Value::Null));
    assert_eq!(data["complete"], true);
}

#[tokio::test]
async fn socket_lists_all_owners() {
    let data = discover(false).await;
    assert_eq!(data["instances"], json!(["one", "two", "three"]));
    assert_eq!(data["complete"], true);
    assert_eq!(data["sources"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn socket_keeps_healthy_owners() {
    let data = discover(true).await;
    assert_eq!(data["instances"], json!(["one", "three"]));
    assert_eq!(data["complete"], false);
    assert_eq!(data["sources"][1]["instance_ref"], "two");
    assert_eq!(data["sources"][1]["error"], "owner_deadline");
}

#[test]
fn only_the_session_list_gets_a_long_deadline() {
    for (tool, seconds) in [("session_list", 10), ("discover_nodes", 2), ("discover_instances", 2), ("session_messages", 2)] {
        assert_eq!(patience(tool), Duration::from_secs(seconds), "{tool}");
    }
}

/// One native page may be larger than a meshd reply, also when one instance is asked.
#[tokio::test]
async fn a_large_page_of_one_instance_arrives_in_parts() {
    let owner = |id: &'static str| Owner {
        instance: id.into(),
        node: "host".into(),
        knows: Arc::new(|_| Some(false)),
        call: Arc::new(move |_, _| {
            Box::pin(async move {
                let rows: Vec<_> = (0..50).map(|i| json!({"id":format!("{id}-{i}"),"title":"x".repeat(4096)})).collect();
                Ok(json!({"sessions":rows,"complete":true}))
            })
        }),
    };
    let (mut found, mut args) = (Vec::new(), json!({"instance_ref":"big"}));
    for _ in 0..5 {
        let page = socket_call(vec![owner("other"), owner("big")], "session_list", args.clone()).await;
        found.extend(page["sessions"].as_array().unwrap_or_else(|| panic!("{page}")).iter().map(|row| row["id"].clone()));
        match page["next_cursor"].as_str() {
            Some(cursor) => args["cursor"] = json!(cursor),
            None => break,
        }
    }
    assert_eq!(found, (0..50).map(|i| json!(format!("big-{i}"))).collect::<Vec<_>>());
}
