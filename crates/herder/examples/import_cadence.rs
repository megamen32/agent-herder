//! Offline cutover: stop the legacy owner and back up the file first.
use herder::application::{
    cadence::{Store, prepare},
    fleet::relay::Relay,
};
use std::{env, io, path::PathBuf};

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let [path, target]: [String; 2] =
        env::args()
            .skip(1)
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| {
                io::Error::other("usage: import_cadence <cadence.json> <herder MCP target>")
            })?;
    let path = PathBuf::from(path).canonicalize()?;
    let relay =
        Relay::configured().ok_or_else(|| io::Error::other("configured fleet relay required"))?;
    let store = Store::new(path);
    for call in prepare(&store, chrono::Utc::now().timestamp_millis(), &target)? {
        let name = call["name"].as_str().unwrap();
        let result = relay
            .call(&target, name, call["arguments"].clone())
            .await
            .map_err(io::Error::other)?;
        let field = match name {
            "workflow_save" => "workflow",
            "workflow_state_set" => "state",
            _ => "run_id",
        };
        if result[field].is_null() {
            return Err(io::Error::other(format!(
                "unconfirmed {name}; reconcile before resuming"
            )));
        }
        println!("{name} {}", result["run_id"].as_str().unwrap_or("accepted"));
    }
    Ok(())
}
