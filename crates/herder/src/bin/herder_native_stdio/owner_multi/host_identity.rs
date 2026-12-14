pub(in crate::local_owner) fn canonical_host_id(value: &str) -> &str {
    match value {
        "104.bezrabotnyi.com" | "remote-ssh-discovered:104.bezrabotnyi.com" => {
            "roomhacker-server-100"
        }
        "44.bezrabotnyi.com" | "remote-ssh-discovered:44.bezrabotnyi.com" => "server-44",
        "88.bezrabotnyi.com" | "remote-ssh-discovered:88.bezrabotnyi.com" => "roomhacker-server-88",
        other => other,
    }
}
