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
    let send = compose(owners.into(), primary);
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
    socket_call(owners.into(), "discover_instances").await
}

async fn socket_call(owners: Vec<Owner>, tool: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesh");
    let listener = service::bind(&path).unwrap();
    let primary = owners[0].call.clone();
    let task = tokio::spawn(service::serve(
        listener,
        Default::default(),
        compose(owners, primary),
    ));
    let mut socket = UnixStream::connect(path).await.unwrap();
    let request =
        json!({"peer":"a".repeat(64),"task_id":"test","body":{"tool":tool,"arguments":{}}});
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
async fn socket_keeps_first_page_when_second_times_out() {
    let owner = Owner {
        instance: "a".into(),
        node: "host".into(),
        knows: Arc::new(|_| Some(false)),
        call: Arc::new(|_, args| {
            Box::pin(async move {
                if args["cursor"] == "later" {
                    std::future::pending::<()>().await;
                }
                Ok(json!({"sessions":[1],"complete":false,"next_cursor":"later"}))
            })
        }),
    };
    let data = socket_call(vec![owner], "session_list").await;
    assert_eq!(data["sessions"], json!([1]));
    assert_eq!(data["complete"], false);
    assert_eq!(data["sources"][0]["complete"], false);
    assert_eq!(data["sources"][0]["error"], "owner_deadline");
}

#[tokio::test]
async fn socket_reads_each_owners_remaining_pages() {
    let owners = ["a", "b"].map(|id| Owner {
        instance: id.into(),
        node: "host".into(),
        knows: Arc::new(|_| Some(false)),
        call: Arc::new(move |_, args| {
            Box::pin(async move {
                if args["cursor"].is_null() {
                    Ok(json!({"sessions":[id],"complete":false,"next_cursor":id}))
                } else {
                    assert_eq!(args["cursor"], id);
                    Ok(json!({"sessions":[format!("{id}2")],"complete":true,"next_cursor":null}))
                }
            })
        }),
    });
    let data = socket_call(owners.into(), "session_list").await;
    assert_eq!(data["sessions"], json!(["a", "a2", "b", "b2"]));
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
