#!/usr/bin/env python3
"""FastAgent's CLI, but a refused call waits as long as the server says (Retry-After).

FastAgent only knows a growing delay (10, 20, 40 ... s). On an account with a short limit per minute shared by
many workers it sleeps through every free moment and loses the turn, while OpenCode comes back on the second.

Run it with FastAgent's own Python, for example as an executable file:
    #!/bin/sh
    exec /path/venv/bin/python /path/fast_agent_herder.py "$@"
"""
import random
import sys


def wait_seconds(retry_after, own_delay, spread):
    """The server's delay plus a spread (so that workers don't return together); without one, FastAgent's own."""
    try:
        asked = float(retry_after)
    except (TypeError, ValueError):
        return own_delay
    return round(min(max(asked, 0.0), 600.0) + 1 + 4 * spread, 3)


def patch(llm, spread=random.random):
    """Effect at the edge: replaces the class's wait before a retry."""
    wait = llm._wait_before_retry

    async def wait_before_retry(self, error, *, attempt, retries, wait_time=None):
        if wait_time is None:
            headers = getattr(getattr(error, "response", None), "headers", None) or {}
            wait_time = wait_seconds(headers.get("retry-after"), self._retry_wait_seconds(attempt), spread())
        await wait(self, error, attempt=attempt, retries=retries, wait_time=wait_time)

    llm._wait_before_retry = wait_before_retry


if __name__ == "__main__":
    from fast_agent.cli.__main__ import standalone_main
    from fast_agent.llm.fastagent_llm import FastAgentLLM

    patch(FastAgentLLM)
    sys.exit(standalone_main())
