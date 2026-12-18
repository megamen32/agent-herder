#!/usr/bin/env bash
# Legacy hook entry point. Autopilot stops are owned by herder-http now,
# so the hook is a deliberate no-op that never blocks the session (fail open).
cat >/dev/null 2>&1 || true
echo "{}"
exit 0
