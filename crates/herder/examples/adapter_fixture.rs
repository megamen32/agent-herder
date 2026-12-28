//! Account-free native Codex process for offline adapter acceptance.
use serde_json::{Value, json};
use std::{env, io};

fn main() -> io::Result<()> {
    if env::args().nth(1).as_deref() == Some("zcode") {
        use herder::{
            adapters::zcode::{ahap_projection::Observer, connection::ZcodeInstance},
            domain::address::{InstanceRef, NodeRef},
        };
        let root = env::current_dir()?;
        let reference = InstanceRef {
            node: NodeRef("local".into()),
            instance_id: "isolated".into(),
        };
        let instance =
            ZcodeInstance::new(reference, root.clone()).map_err(|_| io::Error::other("fixture root"))?;
        let tasks = root.join("tasks.sqlite");
        rusqlite::Connection::open(&tasks).and_then(|db|db.execute_batch("create table if not exists tasks(task_id primary key,workspace_path,title,task_status,model,created_at,updated_at,deleted,archived); insert or ignore into tasks values('task','/repo','T','completed',null,1,2,0,0);")).map_err(io::Error::other)?;
        return Observer {
            instance,
            tasks,
            native: root.join("missing"),
            window_ms: 300000,
            cold_queue: None,
        }
        .serve(|_| None);
    }
    if env::args().nth(1).as_deref() == Some("--version") {
        println!("codex-cli 0.0.0");
        return Ok(());
    }
    let home = env::var("CODEX_HOME").unwrap();
    for line in io::stdin().lines() {
        let frame: Value = serde_json::from_str(&line?)?;
        let Some(id) = frame.get("id") else { continue };
        let result = match frame["method"].as_str() {
            Some("session/list") => json!({"sessions":[{"sessionId":"a","cwd":"/fixture"}]}),
            Some("initialize") => {
                json!({"codexHome":home,"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"list":{}}}})
            }
            Some("thread/read") => {
                json!({"thread":{"id":"11111111-2222-4333-8444-555555555555","name":"fixture","cwd":home,"status":{"type":"idle"},"updatedAt":1710000000}})
            }
            _ => return Err(io::Error::other("unexpected native request")),
        };
        println!("{}", json!({"jsonrpc":"2.0","id":id,"result":result}));
    }
    Ok(())
}
