//! An answered routing judgement has no interactive follow-up. Give its exact
//! tab back immediately, not at the next idle sweep.
use super::*;
use crate::adapters::browser::{
    tab_capacity::{Lease, Slot, Use},
    tab_room,
};
use std::time::Duration;

// The hand-out router sends this prompt as data and records the admitted input.
// Neither a page title nor a user-opened copy of the chat authorizes a close.
fn answered_tab(draft: &Draft, rows: &Value) -> Option<u64> {
    let first = draft.first_message.as_deref()?;
    let prompt = &draft.chatgpt_attempt.as_ref()?.text;
    let (heading, instructions) = prompt.split_once('\n')?;
    if !heading.starts_with("Which kind of work is ")
        || !instructions.starts_with("This item of a to-do list goes to an AI model.")
        || draft.state != DraftState::Admitted
    {
        return None;
    }
    final_answer(rows)?;
    let mut users = rows.as_array()?.iter().filter(|row| row["role"] == "user");
    if users.next()?["id"] != first || users.next().is_some() {
        return None;
    }
    draft
        .target_id
        .as_deref()?
        .strip_prefix("bezbrowser-tab-")?
        .parse()
        .ok()
}

fn eligible(slot: &Slot, tab: u64, remote: &str) -> bool {
    slot.id == tab
        && slot.herder
        && matches!(slot.used, Use::Read | Use::Unread)
        && matches!(slot.lease, Lease::Free | Lease::Expired)
        && !crate::adapters::chatgpt::dots::is_session(remote)
        && slot.remote().as_deref() == Some(remote)
}

pub(in crate::adapters::browser::sessions) async fn close_after_answer(
    config: &Config,
    draft: &Draft,
    rows: &Value,
) {
    if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() {
        return;
    }
    let (Some(tab), Some(remote)) = (answered_tab(draft, rows), draft.remote_id.as_deref()) else {
        return;
    };
    let work = async {
        let memory = tab_open::memory(config)?;
        let listing = tab_open::list_tabs(config).await?;
        let slots = tab_room::classify(config, &memory, &listing).await?;
        if let Some(slot) = slots.iter().find(|slot| eligible(slot, tab, remote)) {
            tab_room::look(config, &memory, slot).await?;
        }
        Ok::<(), RpcError>(())
    };
    // A close failure must not discard the answer. The next sweep checks the
    // current listing before attempting any cleanup, including after a timeout.
    let _ = tokio::time::timeout(Duration::from_secs(4), work).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::browser::drafts::ChatGptAttempt;

    const ROUTE: &str = "c0010000-0000-4000-8000-000000000001";
    const PROMPT: &str =
        "Which kind of work is cleanup?\nThis item of a to-do list goes to an AI model.";
    fn draft(text: &str) -> Draft {
        Draft {
            id: "draft:one".into(),
            title: "Work".into(),
            state: DraftState::Admitted,
            remote_id: Some(ROUTE.into()),
            target_id: Some("bezbrowser-tab-10".into()),
            first_message: Some("original".into()),
            zai_attempt: None,
            chatgpt_attempt: Some(ChatGptAttempt {
                input: String::new(),
                text: text.into(),
                ticket: None,
                remote: None,
                target: String::new(),
                boundary: vec![],
                binding: String::new(),
            }),
        }
    }

    #[test]
    fn only_a_final_answer_to_the_one_routing_question_can_close_immediately() {
        let answer = json!({"role":"assistant","id":"answer","_herder_index":{
            "phase":"final","completionStatus":"finished_successfully","endTurn":true
        }});
        let question = json!({"role":"user","id":"original"});
        for (text, rows, expected) in [
            (PROMPT, json!([question, answer]), Some(10)),
            ("Another prompt", json!([question, answer]), None),
            (PROMPT, json!([question]), None),
            (PROMPT, json!([answer]), None),
            (
                PROMPT,
                json!([question, {"role":"user","id":"follow-up"}, answer]),
                None,
            ),
        ] {
            assert_eq!(
                answered_tab(&draft(text), &rows),
                expected,
                "{text}: {rows}"
            );
        }
    }

    #[test]
    fn close_respects_anchor_pin_live_lease_and_exact_route_and_tab() {
        let slot = Slot {
            id: 10,
            title: String::new(),
            route: format!("/c/{ROUTE}"),
            used: Use::Read,
            lease: Lease::Free,
            herder: true,
            read_at: 0,
            lease_id: None,
            used_ago: None,
        };
        assert!(eligible(&slot, 10, ROUTE));
        for other in [
            Slot {
                used: Use::Anchor,
                ..slot.clone()
            },
            Slot {
                used: Use::Pinned,
                ..slot.clone()
            },
            Slot {
                lease: Lease::Live,
                ..slot.clone()
            },
            Slot {
                herder: false,
                ..slot.clone()
            },
            Slot {
                id: 11,
                ..slot.clone()
            },
            Slot {
                route: "/".into(),
                ..slot.clone()
            },
        ] {
            assert!(!eligible(&other, 10, ROUTE), "{other:?}");
        }
    }
}
