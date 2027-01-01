//! Compiled against each checkout so the probe actually uses that release's peer client.
use herder::application::fleet::owner_http::OwnerHttp;
use reqwest::header::{AUTHORIZATION, HeaderMap};
use serde_json::json;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let endpoint = std::env::args().nth(1).expect("fixture endpoint");
    let token = std::env::var("HERDER_COMPAT_TOKEN").expect("fixture bearer");
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    let client = OwnerHttp::new(endpoint.parse().unwrap(), headers).unwrap();
    let result = client
        .call("discover_instances", json!({"node_ref":"compat-node"}))
        .await
        .expect("cross-version peer discovery");
    let instances = result["instances"].as_array().expect("instances field");
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0]["node_ref"], "compat-node");
    assert_eq!(instances[0]["instance_ref"], "compat-instance");
    assert_eq!(instances[0]["harness"], "codex");
    println!("{result}");
}
