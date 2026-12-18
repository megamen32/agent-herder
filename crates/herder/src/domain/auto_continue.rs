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
/// Answers in a row that repeat the previous one before a person decides.
pub const MAX_STALLED: u32 = 3;
/// Seconds between checks of a turn that may still finish, and of a settled one.
pub const POLL: u64 = 10;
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

/// `notify_parent` is whether the session was created with `on_complete=notify_parent`.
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
        .is_some_and(|last| {
            OFFER.is_match(last.trim_start_matches(|c: char| !c.is_alphanumeric()))
        })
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
/// `digest` identifies the latest answer text.
pub fn plan(
    current: Observation<'_>,
    digest: &str,
    history: &History,
    max_continues: u32,
) -> (Plan, History) {
    if current.human_stop {
        return (Plan::Stop, History::default());
    }
    if current.status != Status::Idle || current.human_question {
        return (Plan::Wait, history.clone());
    }
    if reports_done(current.answer) {
        return (Plan::Stop, History::default());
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
    let ask = if trailing_question(current.answer) && !offers_to_continue(current.answer) {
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
    (Plan::Continue, next)
}

/// Whether the watchdog remembers the newest input at its start, so that a later input is
/// known to be new even if the turn finished between two checks. A single-turn adapter
/// answers in seconds, so waiting to see it run would leave most of its sessions unwatched.
pub fn tracks_boundary(single_turn: bool, idle_continuation: bool) -> bool {
    single_turn || idle_continuation
}

#[test]
fn boundary_is_kept_for_single_turn_and_idle_continuation_adapters() {
    for (single_turn, idle, expected) in [(false, false, false), (true, false, true), (false, true, true), (true, true, true)] {
        assert_eq!(tracks_boundary(single_turn, idle), expected, "single_turn={single_turn} idle={idle}");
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
    fresh_input(known, baseline.is_some(), baseline.is_some_and(|order| current > order))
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
        now.saturating_add(interval.min(POLL.saturating_mul(1 << failures)).min(SETTLED))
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

/// Checks (one `POLL` apart) to leave an unconfirmed send to that reconcile before a person is
/// asked. The reconcile starts only after its own grace of 30 s and retries every 30 s, so this
/// outlasts both; asking earlier reports a delivery that is merely not recorded yet.
pub const SETTLE_CHECKS: u32 = 4;

/// Reconcile a continuation sent on an earlier tick. `ours` says it is the
/// latest input, `displaced` that another input took over; `delivery` is the
/// stored state of its intent and `receipt` that its native receipt is stored.
/// A delivery that may have reached the adapter without a receipt is never
/// resent: a person decides.
pub fn pending(ours: bool, displaced: bool, delivery: Option<&str>, receipt: bool, waits: u32) -> Pending {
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

/// The store accepts 4096 bytes per question; keep whole characters.
pub fn question(reason: Ask, answer: &str) -> String {
    let head = match reason {
        Ask::Question => "Агент ждёт ответа на вопрос.",
        Ask::Stalled => "Агент три хода подряд не продвигается после «продолжай».",
        Ask::Exhausted => "Агент не сообщил о готовности после предела автопродолжений.",
    };
    let mut end = answer.len().min(3000);
    while !answer.is_char_boundary(end) {
        end -= 1;
    }
    format!("{head} Автопродолжение остановлено. Последнее сообщение:\n{tail}", tail = &answer[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_limit_and_audience() {
        for (raw, expected) in [
            (None, Mode::NotifyParent),
            (Some(""), Mode::NotifyParent),
            (Some("off"), Mode::Off),
            (Some(" all "), Mode::All),
            (Some("on"), Mode::NotifyParent),
        ] {
            assert_eq!(Mode::parse(raw), expected, "{raw:?}");
        }
        for (raw, expected) in [
            (None, 20),
            (Some("5"), 5),
            (Some(" 7 "), 7),
            (Some("0"), 20),
            (Some("-3"), 20),
            (Some("many"), 20),
        ] {
            assert_eq!(parse_max(raw), expected, "{raw:?}");
        }
        for (mode, notify, expected) in [
            (Mode::Off, Some(true), false),
            (Mode::Off, None, false),
            (Mode::All, Some(false), true),
            (Mode::All, None, true),
            (Mode::NotifyParent, Some(true), true),
            (Mode::NotifyParent, Some(false), false),
            (Mode::NotifyParent, None, false),
        ] {
            assert_eq!(enabled(mode, notify), expected, "{mode:?} {notify:?}");
        }
    }

    #[test]
    fn done_markers_pr_links_and_completions() {
        for (answer, expected) in [
            ("ГОТОВО: ✅ PR открыт", true),
            ("шаг 2 готов\n\n**ГОТОВО:** 🔴", true),
            ("- Готово! Обновил файл.", true),
            ("**ГОТОВО** — всё сделано", true),
            ("## Итог\n- сделано", true),
            ("Done. Here is the patch.", true),
            ("Смотри https://github.com/o/r/pull/42", true),
            ("MR: https://gitlab.com/o/r/-/merge_requests/7.", true),
            ("Всё сделано, файлы на месте.", true),
            ("Task is complete.", true),
            ("Задача уже завершена.", true),
            ("Нечего больше добавлять.", true),
            ("Nothing else to do.", true),
            ("Nothing else to do in this step.", false),
            ("уже сделал первый шаг", false),
            ("Done with step 1. Step 2 is still pending.", false),
            ("ГОТОВО к запуску, жду команду.", false),
            ("Шаг 1 готов, перехожу к шагу 2.", false),
            ("всё готово для второго шага", false),
            ("Итоги шага 1: разобрался с кодом.", false),
            ("Продолжаю работу.", false),
            ("", false),
            ("Ссылка: https://github.com/o/r/issues/42", false),
            ("Ссылка: https://github.com/o/r/pull", false),
        ] {
            assert_eq!(reports_done(answer), expected, "{answer:?}");
        }
    }

    #[test]
    fn plan_covers_every_outcome() {
        fn idle(answer: &str) -> Observation<'_> {
            Observation {
                status: Status::Idle,
                answer,
                human_stop: false,
                human_question: false,
            }
        }
        let first = History {
            fresh: true,
            ..History::default()
        };
        let rest = History::default();
        let once = History {
            continued: 1,
            stalled: 0,
            answer: Some("a1".into()),
            asked: false,
            ..first.clone()
        };
        let same = History {
            continued: 2,
            stalled: 2,
            ..once.clone()
        };
        let capped = History {
            continued: 20,
            ..once.clone()
        };
        let kept = |history: &History| (Plan::Wait, history.clone());
        for (name, current, digest, history, max, expected) in [
            ("human stop resets", Observation { human_stop: true, ..idle("частичный ответ") }, "x", &first, 20, (Plan::Stop, History::default())),
            ("running", Observation { status: Status::Working, ..idle("") }, "", &first, 20, kept(&first)),
            ("unknown", Observation { status: Status::Unknown, ..idle("") }, "", &first, 20, kept(&first)),
            ("outstanding question", Observation { human_question: true, ..idle("ответ") }, "a1", &once, 20, kept(&once)),
            ("done marker", idle("ГОТОВО: ✅"), "x", &once, 20, (Plan::Stop, History::default())),
            ("answer not rendered", idle("  \n "), "", &once, 20, kept(&once)),
            ("resting turn never watched", idle("старый ответ"), "s", &rest, 20, kept(&rest)),
            ("resting turn with a report", idle("ГОТОВО"), "s", &rest, 20, (Plan::Stop, History::default())),
            ("first answer continues", idle("шаг 1"), "a1", &first, 20, (Plan::Continue, once.clone())),
            ("new answer is progress", idle("шаг 2"), "a2", &same, 20,
                (Plan::Continue, History { continued: 3, stalled: 0, answer: Some("a2".into()), asked: false, ..first.clone() })),
            ("repeated answer continues", idle("шаг 1"), "a1", &once, 20,
                (Plan::Continue, History { continued: 2, stalled: 1, ..once.clone() })),
            ("three repeats ask", idle("шаг 1"), "a1", &same, 20,
                (Plan::Ask(Ask::Stalled), History { stalled: 3, asked: true, ..same.clone() })),
            ("limit reached asks", idle("шаг 21"), "a21", &capped, 20,
                (Plan::Ask(Ask::Exhausted), History { stalled: 0, answer: Some("a21".into()), asked: true, ..capped.clone() })),
            ("custom limit", idle("шаг 3"), "a3", &History { continued: 2, ..once.clone() }, 2,
                (Plan::Ask(Ask::Exhausted), History { continued: 2, stalled: 0, answer: Some("a3".into()), asked: true, ..first.clone() })),
            ("clarifying question asks", idle("Какой вариант: A или B?"), "q", &first, 20,
                (Plan::Ask(Ask::Question), History { answer: Some("q".into()), asked: true, ..first.clone() })),
            ("offer to continue continues", idle("Шаг 2 сделан. Продолжить?"), "o", &first, 20,
                (Plan::Continue, History { continued: 1, stalled: 0, answer: Some("o".into()), asked: false, ..first.clone() })),
            ("closing offer continues", idle("Продолжить?"), "c", &first, 20,
                (Plan::Continue, History { continued: 1, answer: Some("c".into()), ..first.clone() })),
            ("fullwidth question offer continues", idle("Продолжить？"), "f", &first, 20,
                (Plan::Continue, History { continued: 1, answer: Some("f".into()), ..first.clone() })),
            ("fullwidth clarifying question asks", idle("Продолжить？ Какую ветку использовать？"), "g", &first, 20,
                (Plan::Ask(Ask::Question), History { answer: Some("g".into()), asked: true, ..first.clone() })),
            ("closing offer in markup continues", idle("**Продолжить?**"), "m", &first, 20,
                (Plan::Continue, History { continued: 1, answer: Some("m".into()), ..first.clone() })),
            ("permission to continue continues", idle("Хотите, я продолжу?"), "p", &first, 20,
                (Plan::Continue, History { continued: 1, answer: Some("p".into()), ..first.clone() })),
            ("parameter question that mentions continuing asks", idle("Какую ветку использовать, чтобы продолжить?"), "v", &first, 20,
                (Plan::Ask(Ask::Question), History { answer: Some("v".into()), asked: true, ..first.clone() })),
            ("what next asks", idle("Что дальше делать?"), "n", &first, 20,
                (Plan::Ask(Ask::Question), History { answer: Some("n".into()), asked: true, ..first.clone() })),
            ("earlier offer does not mask a question", idle("Могу продолжить после выбора. Какую ветку использовать?"), "b", &first, 20,
                (Plan::Ask(Ask::Question), History { answer: Some("b".into()), asked: true, ..first.clone() })),
            ("done wins over a question", idle("ГОТОВО: ✅\nНужны ещё правки?"), "d", &first, 20, (Plan::Stop, History::default())),
        ] {
            let actual = plan(current, digest, history, max);
            assert_eq!(actual, expected, "{name}");
            if matches!(actual.0, Plan::Continue | Plan::Ask(_)) {
                assert_eq!(actual.1.answer.as_deref(), Some(digest), "{name}");
            }
        }
    }

    #[test]
    fn cadence_pending_and_question() {
        for (enabled, active, expected) in [(false, true, 1800), (false, false, 1800), (true, true, 10), (true, false, 60)] {
            assert_eq!(delay(enabled, active, 1800), expected);
        }
        for (known, watched, replaced, expected) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, false),
            (true, false, false, true),
            (false, true, true, true),
        ] {
            assert_eq!(fresh_input(known, watched, replaced), expected);
        }
        // A short backoff at first, then never longer than the stall interval.
        for (enabled, failures, expected) in [
            (false, 0, 2800),
            (false, 2, 8200),
            (true, 0, 1010),
            (true, 1, 1020),
            (true, 3, 1080),
            (true, 6, 1640),
            (true, 7, 2280),
            (true, 8, 2800),
            (true, 9, 2800),
        ] {
            assert_eq!(retry_due(enabled, 1000, 1800, failures), expected, "failures={failures}");
        }
        // The first checks stay short, then the ordinary backoff takes over again.
        for (failures, expected) in [(0, 10), (1, 20), (2, 40), (3, 60), (4, 60), (9, 60), (10, 1800), (11, 1800)] {
            assert_eq!(observation_retry_due(true, 1000, 1800, failures), 1000 + expected, "failures={failures}");
        }
        assert_eq!(observation_retry_due(false, 1000, 1800, 1), retry_due(false, 1000, 1800, 1));
        for (ours, displaced, delivery, receipt, waits, expected) in [
            (true, false, Some("confirmed"), true, 0, Pending::Delivered),
            (true, false, Some("admitted"), true, 0, Pending::Delivered),
            (true, true, Some("admitted"), true, 0, Pending::Displaced),
            (false, false, None, false, 0, Pending::NotSent),
            (false, true, None, false, 0, Pending::Displaced),
            (false, true, Some("prepared"), false, 0, Pending::Displaced),
            (false, true, Some("rejected"), false, 0, Pending::Displaced),
            (false, false, Some("rejected"), false, 0, Pending::Unproven),
            (true, false, Some("rejected"), false, 0, Pending::Unproven),
            (false, false, Some("prepared"), false, 0, Pending::NotSent),
            (false, false, Some("unknown"), false, 0, Pending::Wait),
            (false, false, Some("confirmed"), false, 0, Pending::Wait),
            // Ours with an unknown outcome: left to the reconcile for a while, then a person decides.
            (true, false, Some("unknown"), false, 0, Pending::Settling),
            (true, false, Some("unknown"), false, SETTLE_CHECKS - 1, Pending::Settling),
            (true, false, Some("unknown"), false, SETTLE_CHECKS, Pending::Unproven),
            (true, false, Some("unknown"), false, u32::MAX, Pending::Unproven),
            // Other doubts about ours still go to a person.
            (true, false, Some("unknown"), true, 0, Pending::Ask),
            (true, false, Some("confirmed"), false, 0, Pending::Ask),
            (true, false, Some("admitted"), false, 0, Pending::Ask),
            // Still handing off, with or without us: watched for a bounded time.
            (true, false, Some("dispatching"), false, 0, Pending::HandingOff),
            (true, false, Some("dispatching"), true, 0, Pending::HandingOff),
        ] {
            assert_eq!(pending(ours, displaced, delivery, receipt, waits), expected, "{ours} {displaced} {delivery:?} {receipt} {waits}");
        }
        assert!(!waited_out(MAX_HANDOFF_CHECKS - 1));
        assert!(waited_out(MAX_HANDOFF_CHECKS));
        assert!(waited_out(u32::MAX));
        assert!(NOT_CONFIRMED.len() <= 4096 && NOT_DELIVERED.len() <= 4096);
        // Eight attempts with a growing pause, then a person.
        for (attempts, expected) in [(0, false), (1, false), (MAX_DELIVERY_ATTEMPTS - 1, false), (MAX_DELIVERY_ATTEMPTS, true), (u32::MAX, true)] {
            assert_eq!(gave_up(attempts, 1800), expected, "attempts={attempts}");
            assert_eq!(gave_up(0, 10), true, "no room for a pause means no retry");
        }
        for (attempts, expected) in [(0, 10), (1, 20), (7, 1280), (8, SETTLED), (u32::MAX, SETTLED)] {
            assert_eq!(attempt_delay(attempts, 1800), expected, "attempts={attempts}");
        }
        for reason in [Ask::Question, Ask::Stalled, Ask::Exhausted] {
            let text = question(reason, "последнее сообщение");
            assert!(text.ends_with("Последнее сообщение:\nпоследнее сообщение"), "{text}");
            let long = question(reason, &"я".repeat(10_000));
            assert!(long.len() <= 4096 && !long.is_empty());
        }
    }
}
