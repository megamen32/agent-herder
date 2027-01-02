//! Decide a shared item update, fencing terminal hand-out recovery before the write.

use super::{SetArgs, answered};
use super::super::channel::{Channel, Clock, Code, GoalLine, TaskDecision, TaskLine, decide_task, tree};
use super::super::channel_store::ChannelStore;
use super::super::mailbox::Context;
use super::super::{hand_out, lessons, worker_models};
use crate::application::automation_jobs::JobRecord;

pub(super) fn item_decision_with_recovery(
    store: &ChannelStore,
    channel: &Channel,
    topic: &str,
    args: &SetArgs,
    ctx: &Context,
    recover_job: Option<&JobRecord>,
) -> Result<TaskDecision, Code> {
    let me = args.me.trim();
    let judged = args.kind_answer.as_deref().and_then(|answer| {
        let (models, _) = worker_models::file::read(store);
        hand_out::router_kind(&models, answer)
    });
    let (kind, kind_by, kind_reason) = match &args.kind {
        Some(kind) => (Some(kind.clone()), args.kind_by.clone(), args.kind_reason.clone()),
        None => judged.map_or((None, None, None), |(kind, reason)| (Some(kind), Some(args.kind_by.clone().unwrap_or_else(|| "router".into())), Some(reason))),
    };
    let line = TaskLine {
        id: args.id.clone().unwrap_or_default(),
        parent: args.parent.clone(),
        level: args.level.clone(),
        lead: args.lead.clone(),
        measure: args.measure.clone(),
        title: args.title.clone(),
        area: args.area.clone(),
        assignee: args.assignee.clone(),
        needs_owner: args.needs_owner,
        question: args.question.clone(),
        choice: args.choice.clone().filter(|choice| !choice.answer.trim().is_empty()),
        owner_said: args.say.clone(),
        due: args.due.clone(),
        due_for_hand_out: args.due_for_hand_out && hand_out::is_hands(me),
        after: args.after.clone(),
        until: args.until.clone(),
        remind: args.remind,
        cwd: args.cwd.clone().filter(|path| std::path::Path::new(path).is_absolute()),
        size: args.size.clone(),
        gain: args.gain.clone(),
        urgent: args.urgent,
        kind,
        kind_by,
        kind_reason,
        follow: args.follow,
        trial: None, tries: None,
        without_gpt: None,
        goal: GoalLine {
            from: me.to_owned(),
            text: args.text.clone(),
            check: args.check.clone(),
            state: args.state,
            note: args.note.clone(),
            todos: args.todos.clone(),
            session: args.session.clone(),
            via: Some(ctx.via.clone()),
            at: Some(ctx.at.clone()),
        },
    };
    let clock = Clock {
        now_ms: ctx.now_ms,
        at: &ctx.at,
        new_id: &ctx.new_id,
    };
    let fitting = if hand_out::is_hands(me) {
        lessons::fitting(topic, lessons::read(topic), &lessons::read(lessons::COMMON))
    } else { vec![] };
    let mut line = line;
    if let Some(revision) = args.recover_revision.as_deref() {
        let job = recover_job.ok_or("hand_out_holder_changed")?;
        let eligible = channel.tasks
            .get(&line.id.trim().to_lowercase())
            .filter(|task| !tree::cancelled(channel, task)
                && hand_out::matching_recovery(job, topic, task, me, revision));
        let Some(task) = eligible else {
            return Err("hand_out_holder_changed");
        };
        let reason = line.goal.note.as_deref().unwrap_or("Hand-out run ended without an answer");
        line.goal.note = Some(hand_out::recovery_note(job, topic, task, reason));
    }
    let line = lessons::taken(channel, topic, line, &fitting, ctx.now_ms);
    let line = answered(channel, line, args.answer.as_ref(), args.answer_revision.as_deref(), ctx.now_ms);
    decide_task(channel, topic, line, &clock)
}
