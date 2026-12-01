use super::*;

// This owner cabinet has no authenticated native peer disarm transport.
// Keep the local receipt and name every outstanding confirmation.
pub(super) fn nodes(c: &Context) -> Vec<Value> {
    let mut nodes = vec![json!({"hostId":c.host,"status":"confirmed","reason":null})];
    let peers = match env::var("AGENT_HERDER_FLEET_PEERS")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        Some(raw) => serde_json::from_str::<Vec<Value>>(&raw)
            .ok()
            .and_then(|rows| {
                rows.iter()
                    .map(|p| {
                        p["sshHost"].as_str()?;
                        p["nativeUser"].as_str()?;
                        p["port"].as_u64()?;
                        Some(p["hostId"].as_str()?.trim().to_owned())
                    })
                    .collect()
            })
            .unwrap_or_default(),
        None => [
            "roomhacker-server-100",
            "server-44",
            "roomhacker-server-88",
            "mac-mini-2012.lan",
            "MacBook-Pro-User.local",
        ]
        .map(str::to_owned)
        .to_vec(),
    };
    nodes.extend(peers.into_iter().filter(|p|p!=&c.host).map(|host|json!({"hostId":host,"status":"unreachable","reason":"Нет подтверждения от авторизованного транспорта ноды."})));
    nodes
}
