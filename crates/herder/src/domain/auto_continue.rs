//! Pure policy for continuing a finished turn that did not report
//! completion. Callers fence human stop, outstanding questions and the
//! delivery again at effect time.
use super::stall_watchdog::Status;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// The message that asks for the next step.
pub const PROMPT: &str = "продолжай";
pub const KEY: &str = "auto-continue:";
pub const DEFAULT_MAX_CONTINUES: u32 = 20;
/// Repeated failures or offers to continue before a person decides.
pub const MAX_STALLED: u32 = 3;
/// Seconds between checks of a turn that may still finish, and of a settled one.
pub const POLL: u64 = 10;
/// The least time between two continuations decided for a session whose page cannot be read (the blind path has no answer
/// to tell one turn from the next): a send waits for this deadline (live 23.12: four continuations ten seconds apart into one
/// chat after a restart).
pub const MIN_BETWEEN: u64 = 180;

/// Pure: a continuation may be decided for the answer with this digest: not when one was already sent after exactly this
/// answer (kept across a restart, which forgets everything else; a rejected send does not count). A new answer is a new turn.
pub fn may_continue_on(sent_for: Option<&str>, digest: &str, continued: u32) -> bool {
    // `continued > 0`: this run of the state has continued before, so the ordinary rules (a repeated answer, a failure
    // marker, the limit) decide; the memory forbids only what a restart made look like a first continuation.
    sent_for != Some(digest) || continued > 0
}

/// Pure: a continuation may be decided now, given when the last one was (0: never).
pub fn spaced(now: u64, sent_at: u64) -> bool {
    sent_at == 0 || now.saturating_sub(sent_at) >= MIN_BETWEEN
}
pub const SETTLED: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    NotifyParent,
    All,
    Off,
}

impl Mode {
    /// `off` disables, `all` continues every session, anything else only the
    /// sessions created with `on_complete=notify_parent`.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("off") => Self::Off,
            Some("all") => Self::All,
            _ => Self::NotifyParent,
        }
    }
}

/// A limit below one or unreadable falls back to the default.
pub fn parse_max(raw: Option<&str>) -> u32 {
    raw.and_then(|raw| raw.trim().parse().ok())
        .filter(|max: &u32| *max > 0)
        .unwrap_or(DEFAULT_MAX_CONTINUES)
}

/// `notify_parent` describes a usable callback. All continues independently of enrollment.
pub fn enabled(mode: Mode, notify_parent: Option<bool>) -> bool {
    match mode {
        Mode::Off => false,
        Mode::All => true,
        Mode::NotifyParent => notify_parent == Some(true),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    Continue,
    Ask(Ask),
    Stop,
    Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The answer ends with a question that is not an offer to go on.
    Question,
    Stalled,
    Exhausted,
}

/// What the browser showed after the latest input.
#[derive(Clone, Copy, Debug)]
pub struct Observation<'a> {
    pub status: Status,
    /// Text of the answer that followed the latest input; empty when none is rendered.
    pub answer: &'a str,
    pub human_stop: bool,
    pub human_question: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    /// Continuations sent without a newer human or parent input in between.
    pub continued: u32,
    /// Answers in a row that repeated the answer continued from.
    pub stalled: u32,
    /// Digest of the answer continued from.
    pub answer: Option<String>,
    /// A person was already asked about this answer.
    pub asked: bool,
    /// The watchdog saw the latest input arrive or run. A resting turn it
    /// never watched, as after a rollout, is left alone.
    pub fresh: bool,
    /// Attempts in a row to deliver the pending continuation.
    pub attempts: u32,
    /// Checks in a row that found the continuation still handing off.
    pub waits: u32,
    /// Order of the newest input the watchdog has seen. A turn is new only
    /// when its input is newer than this, never when an older input returns.
    pub order: i64,
    /// When the current run of checks without a page snapshot began; 0 when there is none.
    pub blind_since: u64,
    /// When the watchdog last decided a continuation (0: none). Saved with the state, so it holds across a restart.
    pub sent_at: u64,
    /// Text of the answer continued from, for the parent when the reply only asks what to continue.
    pub finished: Option<String>,
}

static DONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        concat!(
            r"(?m)^[>*\-\s#]*(?:ГОТОВО|Готово|ИТОГ|Итог|DONE|Done|COMPLETED|Completed)[*_]*\s*(?:$|[.!…:])",
            r###"|https?://[^\s<>"'()\[\]]+/(?:pull|pull-requests|merge_requests)/\d+"###,
            r"|(?i:\b(?:всё (?:уже )?(?:сделано|выполнено|готово|завершено)",
            r"|(?:задача|работа) (?:уже )?(?:выполнена|решена|завершена|готова)",
            r"|ничего (?:больше )?не осталось|(?:уже )?нечего (?:больше )?(?:делать|продолжать|добавлять)",
            r"|\ball done\b|everything is (?:done|complete)|task (?:is )?complete",
            r"|already (?:done|complete|finished)|nothing (?:more|else) (?:to do|left))(?:[,.!…:*;]|[>*\s]*$))",
        ),
    )
    .unwrap()
});
static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^[\W_]*(?:ошибка|сбой|не удалось|не получилось|не могу|блокер|error|failed|failure|blocked|unable to|cannot|http [45]\d\d)(?:\b|_)").unwrap()
});
static WHAT_TO_CONTINUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^[\W_]*(?:что (?:именно |конкретно |же )?(?:мне |вы хотите,? чтобы я |нужно |надо |следует )?продолж|(?:продолжать|продолжить) (?:нечего|не(?:чего|т ничего))|не понимаю,? что продолж|what (?:exactly |specifically )?(?:should i|do you want me to|would you like me to|to) (?:continue|proceed)|continue (?:with )?what|nothing (?:to|left to) continue)",
    )
    .unwrap()
});
static OFFER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:продолж|continue|go on|proceed|go ahead)|(?:хотите|можно|стоит|нужно|должен ли я|могу ли я|хочу|shall i|should i|do you want me to|may i|can i|would you like me to)\b[^.?!\n]{0,24}\b(?:продолж|continue|go on|proceed|go ahead)",
    )
    .unwrap()
});

/// Only the closing question may offer to go on. An earlier sentence, a
/// question that merely mentions continuing and closing markup do not count.
fn offers_to_continue(answer: &str) -> bool {
    answer
        .split(['.', '!', '?', '？', '…', '\n'])
        .rfind(|part| part.chars().any(char::is_alphanumeric))
        .is_some_and(|last| OFFER.is_match(last.trim_start_matches(|c: char| !c.is_alphanumeric())))
}

/// A short reply that only asks what to continue, or says there is nothing to: the agent had
/// already finished the answer it was continued from.
pub fn asks_what_to_continue(answer: &str) -> bool {
    let answer = answer.trim();
    // One question at most: a further question of its own still goes to the parent.
    answer.chars().count() <= 200
        && answer.matches(['?', '？']).count() <= 1
        && (WHAT_TO_CONTINUE.is_match(answer) || super::continue_rules::asks_which_task(answer))
}


/// The text the parent reads: the finished answer when the reply only asks what to continue.
pub fn callback_text<'a>(answer: &'a str, history: &'a History) -> &'a str {
    match &history.finished {
        Some(finished) if history.continued > 0 && asks_what_to_continue(answer) => finished,
        _ => answer,
    }
}

/// The answer starts with a failure: a report that only mentions one later is still a result.
fn opens_with_failure(answer: &str) -> bool {
    answer
        .lines()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| FAILURE.is_match(line))
}

/// A final report marker, a pull request link or an explicit completion counts as done.
pub fn reports_done(answer: &str) -> bool {
    DONE.is_match(answer)
}

fn trailing_question(answer: &str) -> bool {
    answer
        .trim_end()
        .chars()
        .rev()
        .find(|c| c.is_alphanumeric() || matches!(c, '?' | '？'))
        .is_some_and(|c| matches!(c, '?' | '？'))
}

/// Decide the next step for the latest answer and return the history to persist.
/// `digest` identifies the latest answer text. `continue_unmarked` is whether an answer
/// without a completion report or an offer to go on is still continued: a single-turn
/// harness stops after every reply, while a harness that runs its own agent loop
/// finished the task when it ended the turn this way.
pub fn plan(
    current: Observation<'_>,
    digest: &str,
    history: &History,
    max_continues: u32,
    continue_unmarked: bool,
) -> (Plan, History) {
    if current.human_stop {
        return (Plan::Stop, History::default());
    }
    if current.status != Status::Idle || current.human_question {
        return (Plan::Wait, history.clone());
    }
    let repeated =
        history.fresh && history.continued > 0 && history.answer.as_deref() == Some(digest);
    let unclear = history.fresh && history.continued > 0 && asks_what_to_continue(current.answer);
    if reports_done(current.answer)
        || unclear
        || (repeated
            && !current.answer.trim().is_empty()
            && !trailing_question(current.answer)
            && !FAILURE.is_match(current.answer))
    {
        // Keep the order of the input that was answered: a cleared order lets the next tick take
        // the same, already finished input for a fresh one and continue it after its report.
        return (
            Plan::Stop,
            History {
                order: history.order,
                ..History::default()
            },
        );
    }
    if !history.fresh {
        return (Plan::Wait, history.clone());
    }
    // Nothing is rendered yet, or the turn ended without an answer.
    if current.answer.trim().is_empty() {
        return (Plan::Wait, history.clone());
    }
    let mut next = history.clone();
    next.stalled = if history.answer.as_deref() == Some(digest) {
        history.stalled + 1
    } else {
        0
    };
    next.answer = Some(digest.to_owned());
    let question = trailing_question(current.answer) && !offers_to_continue(current.answer);
    // A loop harness that ended its turn without a question or an offer has finished; the
    // continuation limit only bounds further continuations, it never rejects a final answer.
    if !continue_unmarked
        && !question
        && !offers_to_continue(current.answer)
        && !opens_with_failure(current.answer)
    {
        return (
            Plan::Stop,
            History {
                order: history.order,
                ..History::default()
            },
        );
    }
    let ask = if question {
        Some(Ask::Question)
    } else if next.stalled >= MAX_STALLED {
        Some(Ask::Stalled)
    } else if history.continued >= max_continues {
        Some(Ask::Exhausted)
    } else {
        None
    };
    if let Some(reason) = ask {
        next.asked = true;
        return (Plan::Ask(reason), next);
    }
    next.continued = history.continued + 1;
    next.finished = Some(head(current.answer, 3000).to_owned());
    (Plan::Continue, next)
}

/// A chat last sent to a day ago or more is not set to work again when its page can finally be read (live 26.12: a test
/// chat of 18.12 went on and opened a PR). Its parent hears the answer it ended with.
pub fn unless_old(plan: Plan, history: History, old: bool) -> (Plan, History) {
    match plan {
        Plan::Continue if old => (Plan::Stop, History { order: history.order, ..History::default() }),
        plan => (plan, history),
    }
}

/// Whether the watchdog remembers the newest input at its start, so that a later input is
/// known to be new even if the turn finished between two checks. A single-turn adapter
/// answers in seconds, so waiting to see it run would leave most of its sessions unwatched.
pub fn tracks_boundary(single_turn: bool, idle_continuation: bool) -> bool {
    single_turn || idle_continuation
}

#[test]
fn boundary_is_kept_for_single_turn_and_idle_continuation_adapters() {
    for (single_turn, idle, expected) in [
        (false, false, false),
        (true, false, true),
        (false, true, true),
        (true, true, true),
    ] {
        assert_eq!(
            tracks_boundary(single_turn, idle),
            expected,
            "single_turn={single_turn} idle={idle}"
        );
    }
}

/// The latest input is known to be new when the watchdog saw it run, or when
/// it is newer than the newest input of a session the watchdog had already
/// watched. An older input that returns after a newer one was rejected is not.
pub fn fresh_input(known: bool, watched: bool, newer: bool) -> bool {
    known || watched && newer
}

#[test]
fn watchdog_first_tick_distinguishes_fast_turn_from_preexisting_idle() {
    assert!(fresh_since(false, 0, 11, Some(10)));
    assert!(!fresh_since(false, 0, 10, Some(10)));
    assert!(!fresh_since(false, 0, 11, None));
    assert!(fresh_since(true, 10, 10, None));
    assert!(!fresh_since(false, 12, 11, Some(10)));
}

pub fn fresh_since(known: bool, last: i64, current: i64, initial: Option<i64>) -> bool {
    let baseline = if last > 0 { Some(last) } else { initial };
    fresh_input(
        known,
        baseline.is_some(),
        baseline.is_some_and(|order| current > order),
    )
}

/// Seconds until the next check: soon while a turn may still finish or a
/// continuation is in flight, later once the session settled.
pub fn delay(enabled: bool, active: bool, interval: u64) -> u64 {
    if !enabled {
        interval
    } else if active {
        POLL
    } else {
        SETTLED
    }
}

/// When to look again after an observation that could not be bound to our input.
/// A session without a mounted tab is never bound, so its backoff grows back
/// to the ordinary interval instead of polling forever.
pub fn retry_due(enabled: bool, now: u64, interval: u64, failures: u32) -> u64 {
    if enabled {
        now.saturating_add(interval.min(POLL.saturating_mul(1 << failures.min(8))))
    } else {
        now.saturating_add(interval.saturating_mul(1 << failures))
    }
}

/// How soon to look again after an observation that could not be bound, for the first checks
/// of a session the watchdog may be able to continue: at most a `SETTLED` pause, so a turn
/// that just ended is not left for minutes. After `QUICK_CHECKS` misses the ordinary backoff
/// applies again, so a session that stays unbound does not keep a short poll for good.
pub const QUICK_CHECKS: u32 = 10;
pub fn observation_retry_due(enabled: bool, now: u64, interval: u64, failures: u32) -> u64 {
    if enabled && failures < QUICK_CHECKS {
        now.saturating_add(
            interval
                .min(POLL.saturating_mul(1 << failures))
                .min(SETTLED),
        )
    } else {
        retry_due(enabled, now, interval, failures)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    /// The continuation is the latest input.
    Delivered,
    /// Another input took over before it was delivered; decide again.
    Displaced,
    /// It never left: no intent, or one still queued and never dispatched.
    NotSent,
    /// The adapter refused the send of its own accord, or an unconfirmed send may have landed.
    Ask,
    /// Its handoff is still in progress.
    HandingOff,
    /// Still queued, or not the latest input yet.
    Wait,
    /// It may have arrived: the background reconcile of unknown sends still has time to settle it.
    Settling,
    /// Still unproven once that time is up. Sending it again is harmless, so the watchdog goes on
    /// with a warning; its ordinary checks resend only if the page shows no progress.
    Unproven,
}

/// An unproven send may still show the previous turn, not a repeated reply.
pub fn after_delivery(history: &History, outcome: Pending) -> History {
    History {
        answer: if outcome == Pending::Unproven {
            None
        } else {
            history.answer.clone()
        },
        attempts: 0,
        waits: 0,
        ..history.clone()
    }
}

/// Checks (one `POLL` apart) to leave an unconfirmed send to that reconcile before a person is
/// asked. The reconcile starts only after its own grace of 30 s and retries every 30 s, so this
/// outlasts both; asking earlier reports a delivery that is merely not recorded yet.
pub const SETTLE_CHECKS: u32 = 4;

/// Reconcile a continuation sent on an earlier tick. `ours` says it is the
/// latest input, `displaced` that another input took over; `delivery` is the
/// stored state of its intent and `receipt` that its native receipt is stored.
/// A delivery that may have reached the adapter without a receipt is never
/// resent: a person decides.
pub fn pending(
    ours: bool,
    displaced: bool,
    delivery: Option<&str>,
    receipt: bool,
    waits: u32,
) -> Pending {
    use Pending::*;
    if displaced {
        Displaced
    } else if matches!(delivery, None | Some("prepared")) {
        NotSent
    } else if delivery == Some("rejected") {
        // The key is spent and nothing went out (or the watchdog let an unconfirmed send go):
        // go on, and the next check sends a new continuation under a new key.
        Unproven
    } else if delivery == Some("dispatching") {
        HandingOff
    } else if ours {
        match (delivery, receipt) {
            (Some("confirmed" | "admitted"), true) => Delivered,
            (Some("unknown"), false) if waits < SETTLE_CHECKS => Settling,
            (Some("unknown"), false) => Unproven,
            _ => Ask,
        }
    } else {
        Wait
    }
}

/// Nothing else reads an `auto-continue:` key, so a handoff that stays in
/// progress this many checks is brought to a person. It is never resent.
pub const MAX_HANDOFF_CHECKS: u32 = 12;
pub const NOT_CONFIRMED: &str =
    "Доставка «продолжай» не подтверждена. Проверьте чат перед повтором: как продолжить работу?";

pub fn waited_out(waits: u32) -> bool {
    waits >= MAX_HANDOFF_CHECKS
}

/// A delivery that never left is sent again until its backoff would wait a
/// whole stall interval; from then on a person decides and it is not resent.
/// `attempts` counts every send of the pending continuation, the first one too.
pub const MAX_DELIVERY_ATTEMPTS: u32 = 8;
pub const NOT_DELIVERED: &str =
    "«Продолжай» не доставлено после восьми попыток. Как продолжить работу?";

pub fn gave_up(attempts: u32, interval: u64) -> bool {
    retry_due(true, 0, interval, attempts) >= interval
}

/// The pause after an attempt: the growing backoff, or a short one when the
/// next check can only bring it to a person.
pub fn attempt_delay(attempts: u32, interval: u64) -> u64 {
    if gave_up(attempts, interval) {
        SETTLED
    } else {
        retry_due(true, 0, interval, attempts)
    }
}

/// At most `max` bytes of `text`, cut on a character boundary.
fn head(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The store accepts 4096 bytes per question; keep whole characters.
pub fn question(reason: Ask, answer: &str) -> String {
    let lead = match reason {
        Ask::Question => "Агент ждёт ответа на вопрос.",
        Ask::Stalled => "Агент три хода подряд не продвигается после «продолжай».",
        Ask::Exhausted => "Агент не сообщил о готовности после предела автопродолжений.",
    };
    format!(
        "{lead} Автопродолжение остановлено. Последнее сообщение:\n{tail}",
        tail = head(answer, 3000)
    )
}

/// `plan` for a single-turn harness, which continues an unmarked answer.
#[cfg(test)]
fn continued_plan(
    current: Observation<'_>,
    digest: &str,
    history: &History,
    max: u32,
) -> (Plan, History) {
    plan(current, digest, history, max, true)
}

/// The table in `tests` checks everything but the remembered answer, which is checked here.
#[cfg(test)]
fn forget((plan, history): (Plan, History)) -> (Plan, History) {
    let history = History {
        finished: None,
        ..history
    };
    (plan, history)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod repeat_tests;


#[cfg(test)]
mod spacing_tests {
    use super::*;

    #[test]
    fn table_a_continuation_waits_for_the_deadline_after_the_last_one() {
        for (now, sent, expected) in [(1_000, 0, true), (1_000, 1_000, false), (1_000 + MIN_BETWEEN - 1, 1_000, false), (1_000 + MIN_BETWEEN, 1_000, true), (500, 1_000, false)] {
            assert_eq!(spaced(now, sent), expected, "{now} {sent}");
        }
    }

    /// A restart in the middle of the wait: the state is saved and read back between the passes, four passes ten seconds apart
    /// make one send.
    #[test]
    fn four_passes_ten_seconds_apart_with_a_restart_between_them_send_once() {
        let mut history = History::default();
        let mut sends = 0;
        for pass in 0..4u64 {
            let now = 1_000 + pass * POLL;
            if spaced(now, history.sent_at) {
                sends += 1;
                history.sent_at = now;
            }
            // Saved with the state and read back by the next process.
            history = serde_json::from_str(&serde_json::to_string(&history).unwrap()).unwrap();
        }
        assert_eq!(sends, 1);
        // A new turn later still continues.
        assert!(spaced(1_000 + MIN_BETWEEN + POLL, history.sent_at));
    }

    /// A restart in the middle: the state is saved and read back, the generation changes (all else is forgotten, the answer
    /// a continuation was sent after is kept): four passes with one answer send nothing when a continuation was sent before
    /// the restart, and once when none was; a new answer continues at once.
    #[test]
    fn after_a_restart_four_passes_with_one_answer_send_once_or_never_and_a_new_answer_at_once() {
        for (before, expected) in [(true, 0), (false, 1)] {
            let mut sent_for: Option<String> = before.then(|| "answer-1".to_owned());
            let mut sends = 0;
            for _ in 0..4 {
                if may_continue_on(sent_for.as_deref(), "answer-1", 0) {
                    sends += 1;
                    sent_for = Some("answer-1".to_owned());
                }
                sent_for = serde_json::from_str(&serde_json::to_string(&sent_for).unwrap()).unwrap();
            }
            assert_eq!(sends, expected, "continued before the restart: {before}");
            assert!(may_continue_on(sent_for.as_deref(), "answer-2", 0), "a new answer is a new turn");
        }
        assert!(may_continue_on(None, "answer-1", 0), "an old state without the field reads as empty");
        assert!(may_continue_on(Some("answer-1"), "answer-1", 1), "the same run's own rules decide a repeated answer");
    }
}
