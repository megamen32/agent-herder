//! What becomes of an external call that a stop of herder cut before its answer was saved.
use crate::mcp::catalog;
use serde_json::Value;
use workflows_core::journal::{
    Journal, JournalValue, sequence_journal, stamp_journal, unconfirmed_external_effect,
};
use workflows_core::model::PendingCall;

/// What a script gets for a cut call it declared with `onCut: "throw"`: it reads back whether the write happened.
pub(super) const CALL_CUT: &str =
    "workflow_call_cut: herder stopped before the answer was saved; read back whether it happened";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AfterCut {
    /// Asked again: it only reads, or its key makes the second call answer with the outcome of the first.
    Repeat,
    /// The script learns of the cut and looks itself.
    Throw,
    /// Nobody can tell whether it happened: the run ends and says so.
    Stop,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum GoalSetAfterCut {
    Repeat,
    Done,
    NewerChange,
}

pub(super) const GOAL_SET_BEFORE: &str = "__goal_set_before";

fn goal_value<'a>(item: &'a Value, field: &str) -> Option<&'a Value> {
    if field == "me" {
        return item.get("goal").and_then(|goal| goal.get("from"));
    }
    item.get(field)
        .or_else(|| item.get("goal").and_then(|goal| goal.get(field)))
}

fn goal_fields_are_present(args: &Value, item: &Value) -> bool {
    args.as_object().is_some_and(|fields| {
        fields.iter().all(|(field, value)| {
            field != GOAL_SET_BEFORE && goal_value(item, field) == Some(value)
        })
    })
}

/// Pure three-way reconciliation for a goal write cut after its intent was saved.
pub(super) fn goal_set_after_cut(args: &Value, current: &Value) -> GoalSetAfterCut {
    if goal_fields_are_present(args, current) {
        return GoalSetAfterCut::Done;
    }
    match args.get(GOAL_SET_BEFORE) {
        Some(before) if before == current => GoalSetAfterCut::Repeat,
        None | Some(Value::Null) if current.is_null() => GoalSetAfterCut::Repeat,
        _ => GoalSetAfterCut::NewerChange,
    }
}

fn filled(args: &Value, field: &str) -> bool {
    args[field]
        .as_str()
        .is_some_and(|text| !text.trim().is_empty())
}

/// Pure: herder's own tool, called twice with the same arguments, does its work at most once.
fn own_tool_repeats(tool: &str, args: &Value) -> bool {
    match tool {
        "mailbox_post" => filled(args, "nonce"),
        "mailbox_join" => true,
        _ => catalog::dispatch(tool, args.clone())
            .is_ok_and(|call| call.access == catalog::Access::Read || filled(args, "request_key")),
    }
}

/// Pure: the reference of herder itself among the servers of GPT Admin, e.g. `mcp:shell:<host>:agent-herder`.
fn is_herder(target: &str) -> bool {
    target.starts_with("mcp:") && target.rsplit(':').next() == Some("agent-herder")
}

/// Pure. What the script declares goes first; without a word only calls known to be safe are repeated.
pub(super) fn after_cut(kind: &str, args: &Value) -> AfterCut {
    match args["onCut"].as_str() {
        Some("repeat") => return AfterCut::Repeat,
        Some("throw") => return AfterCut::Throw,
        _ => {}
    }
    let tool = args["tool"].as_str().unwrap_or_default();
    let repeats = match kind {
        "git" => matches!(args["op"].as_str(), Some("pull" | "branches" | "diff")),
        "herder" => own_tool_repeats(tool, &args["args"]),
        "mcp" => {
            args["target"].as_str().is_some_and(is_herder) && own_tool_repeats(tool, &args["args"])
        }
        // Its request key is the same in the second call, and the session's receipt answers for the first one.
        "deliver" => true,
        // The next minute's tick would do the same from the same saved records, and its sends have keys.
        "autopilot.tick" => true,
        _ => false,
    };
    if repeats {
        AfterCut::Repeat
    } else {
        AfterCut::Stop
    }
}

/// Pure: the journal a run goes on with after a restart.
pub(super) fn reopen(journal: &mut Journal, pending: &[PendingCall], stable_exec_order: bool) {
    for call in pending {
        if !journal
            .get(&call.key)
            .is_some_and(unconfirmed_external_effect)
        {
            continue;
        }
        match after_cut(&call.kind, &call.args) {
            AfterCut::Repeat => {
                journal.remove(&call.key);
            }
            AfterCut::Throw => {
                journal.remove(&call.key);
                stamp_journal(
                    journal,
                    call,
                    JournalValue::Err {
                        ok: false,
                        error: CALL_CUT.into(),
                        rev: 0,
                        issued_rev: 0,
                    },
                );
            }
            AfterCut::Stop => {}
        }
    }
    if stable_exec_order {
        sequence_journal(journal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use workflows_core::journal::UNCONFIRMED_EXTERNAL_EFFECT;

    #[test]
    fn after_cut_table() {
        let herder = "mcp:shell:server-100:agent-herder";
        for (kind, args, expected) in [
            ("git", json!({"op":"pull"}), AfterCut::Repeat),
            ("git", json!({"op":"branches"}), AfterCut::Repeat),
            ("git", json!({"op":"diff"}), AfterCut::Repeat),
            ("git", json!({"op":"push"}), AfterCut::Stop),
            ("autopilot.tick", json!({}), AfterCut::Repeat),
            (
                "deliver",
                json!({"session_ref":"session:a","message":"m"}),
                AfterCut::Repeat,
            ),
            (
                "callback",
                json!({"sessionId":"s","text":"t"}),
                AfterCut::Stop,
            ),
            (
                "herder",
                json!({"tool":"goal_list","args":{}}),
                AfterCut::Repeat,
            ),
            (
                "herder",
                json!({"tool":"workflow_status","args":{"run_id":"r"}}),
                AfterCut::Repeat,
            ),
            (
                "herder",
                json!({"tool":"session_list","args":{}}),
                AfterCut::Repeat,
            ),
            (
                "herder",
                json!({"tool":"mailbox_join","args":{"topic":"t"}}),
                AfterCut::Repeat,
            ),
            (
                "herder",
                json!({"tool":"mailbox_post","args":{"text":"x","nonce":"n"}}),
                AfterCut::Repeat,
            ),
            (
                "herder",
                json!({"tool":"mailbox_post","args":{"text":"x","nonce":" "}}),
                AfterCut::Stop,
            ),
            (
                "herder",
                json!({"tool":"mailbox_post","args":{"text":"x"}}),
                AfterCut::Stop,
            ),
            (
                "herder",
                json!({"tool":"goal_set","args":{"me":"m","id":"i"}}),
                AfterCut::Stop,
            ),
            (
                "herder",
                json!({"tool":"no_such_tool","args":{}}),
                AfterCut::Stop,
            ),
            (
                "mcp",
                json!({"target":herder,"tool":"session_messages","args":{"session_ref":"session:a","last":1}}),
                AfterCut::Repeat,
            ),
            (
                "mcp",
                json!({"target":herder,"tool":"deliver_message","args":{"session_ref":"session:a","message":"m","mode":"start","request_key":"k"}}),
                AfterCut::Repeat,
            ),
            (
                "mcp",
                json!({"target":herder,"tool":"goal_set","args":{"me":"m","id":"i"}}),
                AfterCut::Stop,
            ),
            (
                "mcp",
                json!({"target":"shell:server-100","tool":"goal_list","args":{}}),
                AfterCut::Stop,
            ),
            (
                "mcp",
                json!({"target":"mcp:shell:server-100:bezbrowser","tool":"browser_chat","args":{"action":"wait"}}),
                AfterCut::Stop,
            ),
            (
                "mcp",
                json!({"target":"mcp:shell:server-100:bezbrowser","tool":"browser_chat","args":{"action":"wait"},"onCut":"repeat"}),
                AfterCut::Repeat,
            ),
            (
                "mcp",
                json!({"target":"shell:server-100","tool":"shell_exec","args":{},"onCut":"throw"}),
                AfterCut::Throw,
            ),
            (
                "herder",
                json!({"tool":"goal_set","args":{},"onCut":"throw"}),
                AfterCut::Throw,
            ),
            (
                "mcp",
                json!({"target":"shell:server-100","tool":"shell_exec","args":{},"onCut":"later"}),
                AfterCut::Stop,
            ),
        ] {
            assert_eq!(after_cut(kind, &args), expected, "{kind} {args}");
        }
    }

    #[test]
    fn goal_set_recovery_table() {
        let args = json!({"topic":"t","id":"i","me":"m","state":"active",GOAL_SET_BEFORE:{"id":"i","goal":{"state":"open"}}});
        assert_eq!(
            goal_set_after_cut(
                &args,
                &json!({"id":"i","goal":{"state":"active"},"me":"m","topic":"t"})
            ),
            GoalSetAfterCut::Done
        );
        assert_eq!(
            goal_set_after_cut(&args, &json!({"id":"i","goal":{"state":"open"}})),
            GoalSetAfterCut::Repeat
        );
        assert_eq!(
            goal_set_after_cut(
                &args,
                &json!({"id":"i","goal":{"state":"blocked"},"me":"other"})
            ),
            GoalSetAfterCut::NewerChange
        );
        assert_eq!(
            goal_set_after_cut(&json!({"id":"i","me":"m"}), &Value::Null),
            GoalSetAfterCut::Repeat
        );
    }

    #[test]
    fn a_word_inside_the_arguments_of_the_tool_declares_nothing() {
        let args = json!({"target":"shell:a","tool":"shell_exec","args":{"onCut":"repeat"}});
        assert_eq!(after_cut("mcp", &args), AfterCut::Stop);
    }

    #[test]
    fn reopen_touches_only_the_cut_calls() {
        let call = |key: &str, kind: &str, args: Value| PendingCall {
            key: key.into(),
            kind: kind.into(),
            args,
            issued_rev: 0,
        };
        let pending = [
            call("read", "git", json!({"op":"pull"})),
            call(
                "told",
                "mcp",
                json!({"target":"shell:a","tool":"t","args":{},"onCut":"throw"}),
            ),
            call("write", "callback", json!({})),
            call("done", "git", json!({"op":"diff"})),
        ];
        let cut = || JournalValue::Err {
            ok: false,
            error: UNCONFIRMED_EXTERNAL_EFFECT.into(),
            rev: 1,
            issued_rev: 0,
        };
        let done = JournalValue::Ok {
            ok: true,
            value: json!(1),
            rev: 1,
            issued_rev: 0,
        };
        for stable in [false, true] {
            let mut journal: Journal = [
                ("read", cut()),
                ("told", cut()),
                ("write", cut()),
                ("done", done.clone()),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
            if stable {
                sequence_journal(&mut journal);
            }
            let before = journal.clone();
            reopen(&mut journal, &pending, stable);
            assert_eq!(
                journal.keys().collect::<Vec<_>>(),
                ["done", "told", "write"]
            );
            assert_eq!(
                (&journal["done"], &journal["write"]),
                (&before["done"], &before["write"])
            );
            assert!(!unconfirmed_external_effect(&journal["told"]) && !journal["told"].is_ok());
            assert_eq!(
                matches!(journal["told"], JournalValue::Sequenced { .. }),
                stable
            );
        }
    }
}
