"""Pure timestamp predicate for the isolated Codex goal recovery fixture."""


def goal_blocked_by_failed_turn(thread, turn, active_goal, blocked_goal, failed):
    # In this fixture the thread is fresh, and no goal writer exists between the
    # last active goal/set response and the terminal error. The public goal API
    # exposes threadId/objective/createdAt, not the internal goal_id.
    try:
        if (
            active_goal["status"] != "active"
            or blocked_goal["status"] != "blocked"
            or failed["status"] != "failed"
            or failed["id"] != turn
            or active_goal["threadId"] != thread
            or blocked_goal["threadId"] != thread
            or blocked_goal["objective"] != active_goal["objective"]
            or blocked_goal["createdAt"] != active_goal["createdAt"]
        ):
            return False
        times = (
            failed["startedAt"],
            active_goal["createdAt"],
            active_goal["updatedAt"],
            blocked_goal["updatedAt"],
            failed["completedAt"],
        )
        # The pinned Codex terminal error hook updates the goal before sampling
        # completion. Both API timestamps are Unix seconds, so compare the
        # causal interval rather than requiring the two clock samples to match.
        return all(type(value) is int for value in times) and all(
            earlier <= later for earlier, later in zip(times, times[1:])
        )
    except (KeyError, TypeError):
        return False
