//! Who is told that its turn came, where, and in which words (no I/O).
//! The letter goes through the mailbox: it reaches every kind of session, is
//! repeated after a refusal and survives a restart of herder.

use super::notice::until;
use crate::application::coordination::{channel::key_hash, mailbox_marks, mailbox_session::canonical};
use serde_json::{Value, json};

/// Turn letters have a topic of their own: they concern one reader each.
pub const TURNS: &str = "resources";
/// The sender of turn letters.
pub(super) const HERDER: &str = "herder-queue";

/// The mailbox id of a holder: ids have no spaces, and the code that a notice
/// adds to an id is not a part of it.
pub fn member(holder: &str) -> String {
    let id = holder.split_whitespace().collect::<Vec<_>>().join("-");
    mailbox_marks::without_code(&id).to_owned()
}

/// The session a holder names by itself: a herder reference or `harness:id`.
pub fn address(holder: &str) -> Option<String> {
    let session = canonical(holder);
    let (kind, id) = session.split_once(':')?;
    let whole = !kind.is_empty() && !id.is_empty() && !session.contains(char::is_whitespace);
    whole.then_some(session)
}

/// The last resort when nothing is known of a holder but its harness: the bare
/// name may be a native id, as release owners give it.
pub fn guess(known: Option<&str>, holder: &str, harness: Option<&str>) -> Option<String> {
    let harness = harness.filter(|name| known.is_none() && !name.is_empty())?;
    address(&format!("{harness}:{holder}"))
}

/// A turn letter that was written before counts as told: the lease has only
/// been prolonged since. Any other refusal is tried again.
pub fn told(posted: Result<(), &str>) -> Result<(), &str> {
    posted.or_else(|code| if code == "idempotency_conflict" { Ok(()) } else { Err(code) })
}

/// What a queued caller does meanwhile.
pub fn meanwhile(wakes: bool) -> &'static str {
    if wakes {
        "You are in the queue: switch to other work you have, herder writes into this session when your turn comes. \
Do not poll. End your turn to wait only if nothing else is left."
    } else {
        "You are in the queue, but herder cannot write to you yet: do once what wake.ask says, then switch to other work \
you have. Do not poll. End your turn to wait only if nothing else is left."
    }
}

/// `mailbox_post` arguments for the holder whose turn came. The nonce is the
/// place in the queue, so a repeated attempt writes nothing new.
pub fn turn_letter(resource: &str, holder: &Value) -> Option<Value> {
    let name = holder["session_id"].as_str()?;
    let queue_id = holder["queue_id"].as_str()?;
    let args = json!({"resource_ref": resource, "holder": name, "queue_id": queue_id});
    let take = json!({"resource_ref": resource, "holder": name, "ttl": holder["ttl"]});
    Some(json!({
        "topic": TURNS,
        "me": HERDER,
        // It must wake: whoever is in the queue was told not to poll.
        "tag": "important",
        "to": [member(name)],
        "nonce": key_hash(&format!("turn|{resource}|{queue_id}")),
        "text": format!(
            "Your turn: {resource} is kept for you until {}. Take it by then: resource_acquire {take} (ttl: seconds you need). \
If you are busy with something else, finish that step first. Done, or no longer needed: resource_lease_release {args}, \
the next in the queue is told at once. If that time has already passed, resource_acquire puts you in the queue again.",
            until(holder),
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_holder_is_found_by_whatever_it_called_itself() {
        for (holder, known) in [
            ("session:1", Some("session:1")),
            ("claude-web:session_1", Some("claude-web:session_1")),
            ("https://claude.ai/code/session_1", Some("claude-web:session_1")),
            ("claude-k3s", None),
            ("codex:", None),
            ("two words: x", None),
            ("", None),
        ] {
            assert_eq!(address(holder).as_deref(), known, "{holder}");
        }
        assert_eq!(member("claude deploy"), "claude-deploy");
        assert_eq!(member("dot~0123456789abcdef"), "dot");
        assert_eq!(member("dot~x"), "dot~x");
    }

    #[test]
    fn a_native_id_is_guessed_only_when_nothing_is_known() {
        for (known, holder, harness, guessed) in [
            (None, "ses_1", Some("opencode"), Some("opencode:ses_1")),
            (Some("session:known"), "fixer", Some("codex"), None),
            (Some(""), "silent", Some("codex"), None),
            (None, "claude-k3s", None, None),
            (None, "claude-k3s", Some(""), None),
            (None, "two words", Some("codex"), None),
        ] {
            assert_eq!(guess(known, holder, harness).as_deref(), guessed, "{holder}");
        }
    }

    #[test]
    fn only_a_written_letter_counts_as_told() {
        for (posted, result) in [
            (Ok(()), Ok(())),
            (Err("idempotency_conflict"), Ok(())),
            (Err("coordination_unavailable"), Err("coordination_unavailable")),
        ] {
            assert_eq!(told(posted), result);
        }
    }

    #[test]
    fn the_letter_says_what_to_do_with_the_turn() {
        // 2026-12-24T13:10:00Z
        let holder = json!({"session_id": "claude deploy", "queue_id": "q-1", "ttl": 60, "expires_at": 1_798_117_800});
        let letter = turn_letter("chrome-maha", &holder).unwrap();
        assert_eq!(letter["to"], json!(["claude-deploy"]));
        assert_eq!(letter["nonce"], turn_letter("chrome-maha", &holder).unwrap()["nonce"]);
        // A project release is named by the path of its repository.
        let long = turn_letter(&"/srv/project".repeat(20), &holder).unwrap();
        assert_ne!(long["nonce"], letter["nonce"]);
        assert!(long["nonce"].as_str().unwrap().len() <= 128, "the mailbox takes no longer one");
        let text = letter["text"].as_str().unwrap();
        for part in [
            "chrome-maha is kept for you until 16:10 MSK 24.12",
            r#"resource_lease_release {"holder":"claude deploy","queue_id":"q-1","resource_ref":"chrome-maha"}"#,
            r#"resource_acquire {"holder":"claude deploy","resource_ref":"chrome-maha","ttl":60}"#,
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert_eq!(turn_letter("chrome-maha", &Value::Null), None);
    }

    #[test]
    fn a_waiter_is_sent_to_other_work_first() {
        for wakes in [true, false] {
            let text = meanwhile(wakes);
            assert!(text.contains("switch to other work") && text.contains("Do not poll") && text.contains("only if nothing else"));
            assert_eq!(text.contains("wake.ask"), !wakes);
        }
    }
}
