use super::{Newest, Topic, changes};
use serde_json::Value;

pub struct HistoryPlan {
    /// Persist the reset before processing any rows from a discontinuous page.
    pub reset: Option<Topic>,
    pub rows: Vec<(String, String)>,
}

/// A gap in group history invalidates the previous anchor. Only a user row
/// backed by an unconsumed receipt can resume publication in this window.
pub fn plan_history(
    topic: &Topic,
    page: &Value,
    letters: bool,
    wide: bool,
    before: Option<&Newest>,
) -> Option<HistoryPlan> {
    let mut rows = changes(topic, page, letters, wide, before)?;
    let messages = page["messages"].as_array()?;
    let gap = !topic.place.private
        && topic.last.as_deref().is_some_and(|last| {
            !last.is_empty() && !messages.iter().any(|row| row["id"].as_str() == Some(last))
        });
    if !gap {
        return Some(HistoryPlan { reset: None, rows });
    }

    let mut reset = topic.clone();
    reset.reply_to = None;
    let resume = rows.iter().position(|(id, _)| {
        topic.pairs.iter().any(|pair| {
            topic.pending_group_anchors.contains(&pair.telegram) && pair.native.as_ref() == Some(id)
        }) && messages
            .iter()
            .any(|row| row["id"] == id.as_str() && row["role"] == "user")
    });
    let rows = if let Some(start) = resume {
        rows.split_off(start)
    } else {
        if let Some((id, _)) = rows.pop() {
            reset.last = Some(id);
        }
        Vec::new()
    };
    Some(HistoryPlan {
        reset: Some(reset),
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::session_mirror::Pair;
    use serde_json::json;

    #[test]
    fn group_gap_resumes_only_from_an_unconsumed_confirmed_user() {
        let mut topic = Topic {
            last: Some("missing".into()),
            reply_to: Some(10),
            ..Default::default()
        };
        topic.record_delivery(Pair {
            telegram: 10,
            native: Some("old".into()),
            text: None,
        });
        topic.advance_group_user("old".into(), "already handled", false);
        assert!(topic.pending_group_anchors.is_empty());
        topic.last = Some("missing".into());
        topic.record_delivery(Pair {
            telegram: 12,
            native: None,
            text: Some("confirmed".into()),
        });
        topic.record_delivery(Pair {
            telegram: 11,
            native: Some("new".into()),
            text: None,
        });
        assert_eq!(
            topic
                .pending_group_anchors
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![11]
        );

        let page = json!({"messages": [
            {"id":"old","role":"user","text":"already handled"},
            {"id":"stale","role":"assistant","text":"Do not replay"},
            {"id":"new","role":"user","text":"confirmed"},
            {"id":"answer","role":"assistant","text":"Fresh answer"}
        ], "ended_message_ids":["answer"]});
        assert!(plan_history(&topic, &page, false, false, None).is_none());
        let plan = plan_history(&topic, &page, false, true, None).unwrap();
        assert_eq!(
            plan.rows,
            vec![
                ("new".into(), String::new()),
                ("answer".into(), "Fresh answer".into())
            ]
        );
        let mut reset = plan.reset.unwrap();
        assert_eq!(reset.reply_to, None);
        assert_eq!(reset.last.as_deref(), Some("missing"));
        reset.advance_group_user("new".into(), "confirmed", false);
        assert_eq!(reset.reply_to, Some(11));
        assert_eq!(reset.last.as_deref(), Some("new"));

        // A subsequent gap must not revive the same anchor.
        reset.last = Some("missing again".into());
        let plan = plan_history(&reset, &page, false, true, None).unwrap();
        assert!(plan.rows.is_empty());
        let reset = plan.reset.unwrap();
        assert_eq!(reset.reply_to, None);
        assert_eq!(reset.last.as_deref(), Some("answer"));
    }

    #[test]
    fn hidden_letter_only_preserves_the_existing_group_anchor() {
        const LETTER: &str = "Mail in herder (пастух), topic fixture, synthetic notice";
        for (name, letters, text, prior, pair, expected) in [
            ("hidden letter", false, LETTER, Some(11), None, Some(11)),
            ("no anchor", false, LETTER, None, None, None),
            ("shown letter", true, LETTER, Some(11), None, None),
            ("local user", false, "local question", Some(11), None, None),
            ("confirmed pair", false, LETTER, Some(11), Some((22, true)), Some(22)),
            ("recognised pair", false, LETTER, Some(11), Some((22, false)), Some(22)),
            ("nonpositive pair", false, LETTER, Some(11), Some((0, true)), None),
        ] {
            let mut topic = Topic {
                last: Some("previous".into()),
                reply_to: prior,
                ..Default::default()
            };
            topic.record_delivery(Pair {
                telegram: 33, native: Some("future".into()), text: None,
            });
            if let Some((telegram, native)) = pair {
                topic.record_delivery(Pair {
                    telegram,
                    native: native.then(|| "row".into()),
                    text: (!native).then(|| text.into()),
                });
            }
            topic.advance_group_user("row".into(), text, letters);
            assert_eq!(topic.reply_to, expected, "{name}");
            assert_eq!(topic.last.as_deref(), Some("row"), "{name}");
            assert_eq!(topic.pending_group_anchors.iter().copied().collect::<Vec<_>>(), vec![33], "{name}");
        }
    }

    #[test]
    fn continuous_group_and_private_history_do_not_reset_the_anchor() {
        let mut topic = Topic {
            last: Some("user".into()),
            reply_to: Some(10),
            ..Default::default()
        };
        let page = json!({"messages":[
            {"id":"user","role":"user","text":"question"},
            {"id":"answer","role":"assistant","text":"Answer"}
        ]});
        let plan = plan_history(&topic, &page, false, false, None).unwrap();
        assert!(plan.reset.is_none());
        assert_eq!(plan.rows, vec![("answer".into(), "Answer".into())]);

        topic.place.private = true;
        topic.last = Some("missing".into());
        let plan = plan_history(&topic, &page, false, true, None).unwrap();
        assert!(plan.reset.is_none());
        assert!(plan.rows[0].1.starts_with("…часть сообщений пропущена\n"));
    }
}
