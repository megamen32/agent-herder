//! What becomes of an external call that a stop of herder cut before its answer was saved.
use crate::mcp::catalog;
use serde_json::{Value, json};
use workflows_core::journal::{Journal, JournalValue, sequence_journal, stamp_journal, unconfirmed_external_effect};
use workflows_core::model::PendingCall;

/// What a script gets for a cut call it declared with `onCut: "throw"`: it reads back whether the write happened.
pub(super) const CALL_CUT: &str = "workflow_call_cut: herder stopped before the answer was saved; read back whether it happened";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AfterCut {
    /// Asked again: it only reads, or its key makes the second call answer with the outcome of the first.
    Repeat,
    /// The script learns of the cut and looks itself.
    Throw,
    /// Nobody can tell whether it happened: the run ends and says so.
    Stop,
}

/// What becomes of a `goal_set` with an id that was cut, after the item was read back.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum GoalSetAfterCut {
    /// The item is as it was when the intent was saved: the write did not happen, write it.
    Repeat,
    /// The fields of the call are in the item: it was written.
    Done,
    /// Somebody else changed the item meanwhile: a second write would undo it, so the call counts as done.
    NewerChange,
    /// No snapshot or no item: nobody can tell.
    Stop,
}

/// The fields of `goal_set` that an item shows under the same name; the rest (who asks, where) is not state.
const GOAL_ITEM_FIELDS: [&str; 11] =
    ["text", "check", "state", "note", "area", "title", "assignee", "due", "dueForHandOut", "until", "after"];

/// Pure: three-way comparison of the arguments of the call, the item saved with the intent and the item now.
pub(super) fn goal_set_after_cut(args: &Value, before: Option<&Value>, now: Option<&Value>) -> GoalSetAfterCut {
    let (Some(before), Some(now)) = (before, now) else { return GoalSetAfterCut::Stop };
    let asked: Vec<_> = GOAL_ITEM_FIELDS.iter().filter_map(|field| Some((*field, args.get(*field).filter(|v| !v.is_null())?))).collect();
    // An untouched item comes first: the call may change fields that no item shows, so matching fields prove nothing.
    if before == now {
        GoalSetAfterCut::Repeat
    } else if !asked.is_empty() && asked.iter().all(|(field, value)| now.get(*field) == Some(value)) {
        GoalSetAfterCut::Done
    } else {
        GoalSetAfterCut::NewerChange
    }
}

/// Pure: the journal after the decision. Repeat only opens the call again; the others settle it with the item read back.
pub(super) fn settle_goal_set(journal: &mut Journal, call: &PendingCall, decision: &GoalSetAfterCut, now: &Value) {
    match decision {
        GoalSetAfterCut::Stop => {}
        GoalSetAfterCut::Repeat => { journal.remove(&call.key); }
        GoalSetAfterCut::Done | GoalSetAfterCut::NewerChange => {
            journal.remove(&call.key);
            let value = json!({"readBack": true, "item": now});
            stamp_journal(journal, call, JournalValue::Ok { ok: true, value, rev: 0, issued_rev: 0 });
        }
    }
}

fn filled(args: &Value, field: &str) -> bool {
    args[field].as_str().is_some_and(|text| !text.trim().is_empty())
}

/// Pure: herder's own tool, called twice with the same arguments, does its work at most once.
fn own_tool_repeats(tool: &str, args: &Value) -> bool {
    match tool {
        #[cfg(unix)]
        "memory_tidy_prepare" | "memory_tidy_apply" => true,
        "ci_marks_reconcile" | "ci_marks_overdue" => true,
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
        "mcp" => args["target"].as_str().is_some_and(is_herder) && own_tool_repeats(tool, &args["args"]),
        // Its request key is the same in the second call, and the session's receipt answers for the first one.
        "deliver" => true,
        // The next minute's tick would do the same from the same saved records, and its sends have keys.
        "autopilot.tick" => true,
        _ => false,
    };
    if repeats { AfterCut::Repeat } else { AfterCut::Stop }
}

/// Pure: the journal a run goes on with after a restart.
pub(super) fn reopen(journal: &mut Journal, pending: &[PendingCall], stable_exec_order: bool) {
    for call in pending {
        if !journal.get(&call.key).is_some_and(unconfirmed_external_effect) {
            continue;
        }
        match after_cut(&call.kind, &call.args) {
            AfterCut::Repeat => { journal.remove(&call.key); }
            AfterCut::Throw => {
                journal.remove(&call.key);
                stamp_journal(journal, call, JournalValue::Err { ok: false, error: CALL_CUT.into(), rev: 0, issued_rev: 0 });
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
            ("deliver", json!({"session_ref":"session:a","message":"m"}), AfterCut::Repeat),
            ("callback", json!({"sessionId":"s","text":"t"}), AfterCut::Stop),
            ("herder", json!({"tool":"goal_list","args":{}}), AfterCut::Repeat),
            ("herder", json!({"tool":"workflow_status","args":{"run_id":"r"}}), AfterCut::Repeat),
            ("herder", json!({"tool":"session_list","args":{}}), AfterCut::Repeat),
            ("herder", json!({"tool":"mailbox_join","args":{"topic":"t"}}), AfterCut::Repeat),
            ("herder", json!({"tool":"mailbox_post","args":{"text":"x","nonce":"n"}}), AfterCut::Repeat),
            ("herder", json!({"tool":"mailbox_post","args":{"text":"x","nonce":" "}}), AfterCut::Stop),
            ("herder", json!({"tool":"mailbox_post","args":{"text":"x"}}), AfterCut::Stop),
            ("herder", json!({"tool":"goal_set","args":{"me":"m","id":"i"}}), AfterCut::Stop),
            ("herder", json!({"tool":"no_such_tool","args":{}}), AfterCut::Stop),
            ("mcp", json!({"target":herder,"tool":"session_messages","args":{"session_ref":"session:a","last":1}}), AfterCut::Repeat),
            ("mcp", json!({"target":herder,"tool":"deliver_message","args":{"session_ref":"session:a","message":"m","mode":"start","request_key":"k"}}), AfterCut::Repeat),
            ("mcp", json!({"target":herder,"tool":"goal_set","args":{"me":"m","id":"i"}}), AfterCut::Stop),
            ("mcp", json!({"target":"shell:server-100","tool":"goal_list","args":{}}), AfterCut::Stop),
            ("mcp", json!({"target":"mcp:shell:server-100:bezbrowser","tool":"browser_chat","args":{"action":"wait"}}), AfterCut::Stop),
            ("mcp", json!({"target":"mcp:shell:server-100:bezbrowser","tool":"browser_chat","args":{"action":"wait"},"onCut":"repeat"}), AfterCut::Repeat),
            ("mcp", json!({"target":"shell:server-100","tool":"shell_exec","args":{},"onCut":"throw"}), AfterCut::Throw),
            ("herder", json!({"tool":"goal_set","args":{},"onCut":"throw"}), AfterCut::Throw),
            ("mcp", json!({"target":"shell:server-100","tool":"shell_exec","args":{},"onCut":"later"}), AfterCut::Stop),
        ] {
            assert_eq!(after_cut(kind, &args), expected, "{kind} {args}");
        }
    }

    #[test]
    fn goal_set_with_an_id_is_decided_by_reading_the_item_back() {
        use GoalSetAfterCut::*;
        let args = json!({"topic":"t","id":"i","me":"m","state":"active","note":"n"});
        let open = json!({"id":"i","state":"open","note":"old","from":"m"});
        let written = json!({"id":"i","state":"active","note":"n"});
        let other = json!({"id":"i","state":"blocked","note":"theirs"});
        for (args, before, now, expected, why) in [
            (&args, Some(&open), Some(&written), Done, "the fields are there"),
            (&args, Some(&open), Some(&open), Repeat, "unchanged since the intent"),
            (&args, Some(&open), Some(&other), NewerChange, "somebody else changed it"),
            (&args, None, Some(&open), Stop, "no snapshot: unknown"),
            (&args, None, Some(&written), Stop, "no snapshot: unknown even if it looks written"),
            (&args, Some(&open), None, Stop, "no item now"),
            (&json!({"id":"i","me":"m","parent":"p"}), Some(&open), Some(&open), Repeat, "only a field that is not compared, item unchanged"),
            (&json!({"id":"i","me":"m","state":"open","gain":"owner"}), Some(&open), Some(&open), Repeat, "a compared field was already so, the other change is still missing"),
            (&json!({"id":"i","me":"m","parent":"p"}), Some(&open), Some(&other), NewerChange, "only a field that is not compared, item changed"),
        ] {
            assert_eq!(goal_set_after_cut(args, before, now), expected, "{why}");
        }
    }

    #[test]
    fn only_a_decision_that_wrote_nothing_opens_the_call_again() {
        use GoalSetAfterCut::*;
        let call = PendingCall { key: "k".into(), kind: "herder".into(), args: json!({}), issued_rev: 0 };
        let item = json!({"state":"active"});
        let cut = || -> Journal {
            [("k".to_owned(), JournalValue::Err { ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0 })].into()
        };
        for (decision, present, settled) in [(Repeat, false, false), (Done, true, true), (NewerChange, true, true), (Stop, true, false)] {
            let mut journal = cut();
            settle_goal_set(&mut journal, &call, &decision, &item);
            assert_eq!(journal.contains_key("k"), present, "{decision:?}");
            assert_eq!(journal.get("k").is_some_and(JournalValue::is_ok), settled, "{decision:?}");
        }
    }

    #[test]
    fn a_word_inside_the_arguments_of_the_tool_declares_nothing() {
        let args = json!({"target":"shell:a","tool":"shell_exec","args":{"onCut":"repeat"}});
        assert_eq!(after_cut("mcp", &args), AfterCut::Stop);
    }

    #[test]
    fn reopen_touches_only_the_cut_calls() {
        let call = |key: &str, kind: &str, args: Value| PendingCall { key: key.into(), kind: kind.into(), args, issued_rev: 0 };
        let pending = [
            call("read", "git", json!({"op":"pull"})),
            call("told", "mcp", json!({"target":"shell:a","tool":"t","args":{},"onCut":"throw"})),
            call("write", "callback", json!({})),
            call("done", "git", json!({"op":"diff"})),
        ];
        let cut = || JournalValue::Err { ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0 };
        let done = JournalValue::Ok { ok: true, value: json!(1), rev: 1, issued_rev: 0 };
        for stable in [false, true] {
            let mut journal: Journal = [("read", cut()), ("told", cut()), ("write", cut()), ("done", done.clone())]
                .into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
            if stable { sequence_journal(&mut journal); }
            let before = journal.clone();
            reopen(&mut journal, &pending, stable);
            assert_eq!(journal.keys().collect::<Vec<_>>(), ["done", "told", "write"]);
            assert_eq!((&journal["done"], &journal["write"]), (&before["done"], &before["write"]));
            assert!(!unconfirmed_external_effect(&journal["told"]) && !journal["told"].is_ok());
            assert_eq!(matches!(journal["told"], JournalValue::Sequenced { .. }), stable);
        }
    }
}
