#!/usr/bin/env python3
"""Call the fleet GPTAdmin MCP from the generic Codex Cloud environment."""
import json
import os
import sys
import urllib.error
import urllib.request

if len(sys.argv) != 3:
    sys.exit("Usage: python3 /tmp/herder-gptadmin/client.py TOOL JSON_ARGUMENTS")
endpoint = os.environ.get("HERDER_GPTADMIN_URL", "")
authorization = os.environ.get("HERDER_GPTADMIN_AUTHORIZATION", "")
if not endpoint or not authorization:
    sys.exit("GPTAdmin agent-phase environment missing: " + ", ".join(
        name for name, value in (
            ("HERDER_GPTADMIN_URL", endpoint),
            ("HERDER_GPTADMIN_AUTHORIZATION", authorization),
        ) if not value
    ))
request = {
    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
    "params": {"name": sys.argv[1], "arguments": json.loads(sys.argv[2])},
}
headers = {
    "Authorization": authorization,
    "Content-Type": "application/json",
    "Accept": "application/json, text/event-stream",
}


class DirectOnly(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


try:
    opener = urllib.request.build_opener(DirectOnly())
    req = urllib.request.Request(endpoint, json.dumps(request).encode(), headers)
    with opener.open(req, timeout=120) as response:
        body = response.read().decode()
except urllib.error.HTTPError as error:
    sys.exit(f"GPTAdmin HTTP {error.code}")
except urllib.error.URLError:
    sys.exit("GPTAdmin connection unavailable")

if body.lstrip().startswith("{"):
    payload = json.loads(body)
else:
    # The hub may return an SSE event instead of an application/json response.
    payload = next((json.loads(line[6:]) for line in body.splitlines() if line.startswith("data: ")), {})
print(json.dumps(payload).replace(authorization.removeprefix("Bearer "), "[redacted]"))
if not payload or "error" in payload or payload.get("result", {}).get("isError"):
    sys.exit(1)
