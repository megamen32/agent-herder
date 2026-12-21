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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesh");
    let listener = service::bind(&path).unwrap();
    let primary = owners[0].call.clone();
    let task = tokio::spawn(service::serve(
        listener,
        Default::default(),
        compose(owners.into(), primary),
    ));
    let mut socket = UnixStream::connect(path).await.unwrap();
    let request = json!({"peer":"a".repeat(64),"task_id":"test","body":{"tool":"discover_instances","arguments":{}}});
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
