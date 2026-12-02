#!/usr/bin/env python3
"""Stage the configured Codex GPTAdmin endpoint and authorization for Cloud provisioning."""
import json
import os
import pathlib
import tempfile
import tomllib
import urllib.parse

home = pathlib.Path.home()
target = pathlib.Path(os.environ.get("XDG_CONFIG_HOME", home / ".config")) / "agent-herder"
try:
    with (home / ".codex/config.toml").open("rb") as source:
        entry = tomllib.load(source)["mcp_servers"]["gptadmin"]
    url = entry["url"]
    authorization = entry.get("http_headers", {}).get("Authorization")
    if not authorization and entry.get("bearer_token_env_var"):
        authorization = "Bearer " + os.environ[entry["bearer_token_env_var"]]
    parsed = urllib.parse.urlsplit(url)
    if (parsed.scheme != "https" or not parsed.hostname or parsed.query
            or parsed.fragment or parsed.username or parsed.password
            or not authorization or not authorization.startswith("Bearer ")
            or not authorization[7:] or any(not 33 <= ord(c) <= 126 for c in authorization[7:])):
        raise ValueError()
    target.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", dir=target, delete=False) as staged:
        try:
            json.dump({"url":url, "authorization":authorization}, staged)
            staged.write("\n")
            staged.flush()
            os.fsync(staged.fileno())
            os.replace(staged.name, target / "codex-cloud-gptadmin.json")
        finally:
            pathlib.Path(staged.name).unlink(missing_ok=True)
    print("Configured GPTAdmin for Codex Cloud.")
except Exception:
    raise SystemExit("Unable to stage a valid GPTAdmin HTTPS MCP configuration.")
