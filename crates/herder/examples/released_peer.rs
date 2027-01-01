//! Interoperability probe compiled against both the released and candidate library.
#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() {
    use herder::application::fleet::meshd::{service, wire, MeshdClient};
    use serde_json::json;
    use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

    let mut args = std::env::args_os().skip(1);
    let mode = args.next().expect("serve or call");
    let socket = PathBuf::from(args.next().expect("socket path"));
    let peer = "a".repeat(64);
    if mode == "serve" {
        let listener = service::bind(&socket).expect("bind isolated service socket");
        let dispatch: service::Dispatch = Arc::new(|tool, args| {
            Box::pin(async move {
                if tool != "discover_instances" || args["node_ref"] != "fixture" {
                    return Err("unsupported");
                }
                Ok(
                    json!({"instances":[{"node_ref":"fixture","instance_ref":"test","harness":"zcode"}]}),
                )
            })
        });
        println!("ready");
        service::serve(listener, BTreeSet::from([peer]), dispatch).await;
    } else {
        assert_eq!(mode, "call");
        let client = MeshdClient::new(socket);
        let hello = client
            .call(&peer, wire::PING, &json!({}))
            .await
            .expect("peer ping");
        assert_eq!(hello["service"], "herder");
        let result = client
            .call(&peer, "discover_instances", &json!({"node_ref":"fixture"}))
            .await
            .expect("peer discovery");
        assert_eq!(result["instances"][0]["instance_ref"], "test");
        println!("{hello}");
    }
}

#[cfg(not(unix))]
fn main() {}
