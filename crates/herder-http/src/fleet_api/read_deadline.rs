//! How long a fleet read may take before the caller gives up on it.

use std::time::Duration;

const DEFAULT: Duration = Duration::from_secs(10);
/// An open-tab chat read takes 10-12 s on a healthy browser runner (open, navigate, page load).
const CHAT_READ: Duration = Duration::from_secs(30);

pub(super) fn of(tool: &str) -> Duration {
    match tool {
        "session_messages" | "session_context" => CHAT_READ,
        _ => DEFAULT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_api::Peer;
    use serde_json::json;

    #[test]
    fn table_chat_reads_get_the_long_deadline_and_metadata_reads_the_short_one() {
        for (tool, secs) in [
            ("session_messages", 30),
            ("session_context", 30),
            ("discover_instances", 10),
            ("session_list", 10),
            ("", 10),
        ] {
            assert_eq!(of(tool), Duration::from_secs(secs), "{tool}");
        }
    }

    fn slow_peer(secs: u64) -> Peer {
        Peer {
            host: "h".into(),
            instance: "i".into(),
            harness: "chatgpt".into(),
            call: Box::new(move |name, _| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(secs)).await;
                    Ok(json!({"name": name}))
                })
            }),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_eleven_second_chat_read_is_answered_but_a_slow_listing_is_still_cut_off() {
        let peer = slow_peer(11);
        assert!(peer.read("session_messages", json!({})).await.is_ok());
        assert_eq!(peer.read("session_list", json!({})).await, Err("fleet_read_deadline"));
    }
}
