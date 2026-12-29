use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Case {
    Continue,
    Stalled,
    /// OpenCode runs its own agent loop: a finished answer without a marker is the result.
    LoopFinished,
    /// The agent finished without a marker, and after «продолжай» only asks what to continue.
    Unclear,
    RepeatedFailure,
    Limit,
    Question,
    Unattributed,
    Off,
    Held,
    /// A finished session nobody watched, as after a rollout, until a new input arrives.
    Resting,
    /// The page probe never correlates its input; the history read settles the turn.
    Flaps,
    /// The first delivery fails before any intent exists.
    Retry,
    /// The mode is switched off between that failure and the next check.
    OffAfterRefusal,
    /// The adapter takes the message and loses the acknowledgement.
    LostAck,
    /// The autopilot holds a finished role session: the watchdog sends nothing to it.
    AutopilotHeld,
    /// herder has just restarted: no autopilot tick yet, only the saved settings name the role.
    AutopilotRestarted,
    /// A person chatting from claude.ai is the parent.
    CloudParent,
    /// Four different answers in a row keep going: a new answer is progress.
    Progress,
    /// Every delivery fails before any intent exists.
    GivesUp,
    /// Another holder keeps the write gate busy for the first checks: the watchdog queues
    /// behind it with a growing wait instead of giving up each tick, and still continues.
    Starved,
    /// The turn starts and finishes between two checks: the watchdog never sees it run, but
    /// the input is newer than anything it knew at its start.
    Missed,
    /// The acknowledgement of the continuation is lost for good, then the page moves on.
    Unproven,
    /// The page of a chat sent to a week ago is read at last (live 26.12: a test chat of 18.12 began to work again).
    Old,
    /// A ChatGPT worker answered normally (live 29.12): the turn is done, nothing is continued.
    ChatGptAnswered,
    /// No snapshot at all: the watchdog waits for a long enough run, then continues once with
    /// a warning instead of asking a person.
    Blind,
}
