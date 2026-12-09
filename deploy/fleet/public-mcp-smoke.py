#!/usr/bin/env python3
"""Opt-in public edge smoke invoked by dev-release.py; never reads credentials."""

import ipaddress
import json
from pathlib import Path
import re
import runpy
import subprocess

ORIGIN = "https://agent.bezrabotnyi.com"
HOST = "agent.bezrabotnyi.com"
RESOURCE_PATH = "/.well-known/oauth-protected-resource/mcp"
OWNER_SCOPE = "agent-herder:owner"


def public_ip(value):
    ip = ipaddress.ip_address(value)
    if not ip.is_global or ip.is_multicast or getattr(ip, "scope_id", None):
        raise ValueError("a public unicast IP is required")
    return f"[{ip}]" if ip.version == 6 else str(ip)


def exchange(ip, request_id, path, *, headers=(), body=None):
    # Pin a public DNS answer so the installed host's /etc/hosts or a local
    # proxy cannot turn the check into a private nginx or loopback probe.
    command = ["/usr/bin/curl", "--disable", "--silent", "--http1.1", "--include",
               "--noproxy", "*", "--proto", "=https", "--resolve", f"{HOST}:443:{ip}",
               "--max-time", "10", "--max-filesize", "65536", "--limit-rate", "128K",
               "--header", f"X-Request-ID: {request_id}"]
    for header in headers:
        command.extend(("--header", header))
    if body is not None:
        command.extend(("--data-binary", body))
    try:
        result = subprocess.run([*command, ORIGIN + path], capture_output=True,
                                env={"LC_ALL": "C"}, timeout=12, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return None, "", {}
    if result.returncode or len(result.stdout) > 65536:
        return None, "", {}
    head, _, raw = result.stdout.partition(b"\r\n\r\n")
    lines = head.decode("latin1").splitlines()
    status = re.match(r"HTTP/1\.[01] ([1-5][0-9]{2})(?: |$)", lines[0]) if lines else None
    challenges = [line.partition(":")[2].strip() for line in lines[1:]
                  if line.lower().startswith("www-authenticate:")]
    try:
        body = json.loads(raw)
    except (ValueError, RecursionError):
        body = {}
    return (int(status[1]) if status else None, challenges[0] if len(challenges) == 1 else "",
            body if isinstance(body, dict) else {})


def run(run_id, source_sha, binary_sha, ip, read_identity):
    expected_metadata = f'{ORIGIN}{RESOURCE_PATH}'
    checks = []

    def request(name, path, **kwargs):
        request_id = f"{run_id}-{name}"
        status, challenge, body = exchange(ip, request_id, path, **kwargs)
        evidence = {"check": name, "request_id": request_id, "http_status": status}
        checks.append(evidence)
        return status, challenge, body, evidence

    def summary(installed):
        return {
            "run_id": run_id, "origin": ORIGIN, "public_ip": ip, "installed": installed, "checks": checks,
            "status": "BLOCKED" if installed["stable"] and all(x["pass"] for x in checks) else "FAIL",
            "grant": {"status": "BLOCKED", "fresh_pkce_grant": False,
                      "reason": "approved_external_qa_client_and_matching_sso_principal_missing",
                      "consumer_status": "not_run_without_fresh_grant"},
        }

    generation = read_identity()
    if not generation:
        return summary({"stable": False, "expected_source_sha": source_sha})

    rpc_headers = ("Content-Type: application/json", "Accept: application/json, text/event-stream")
    initialize = json.dumps({"jsonrpc": "2.0", "id": f"{run_id}-mcp-unauthenticated",
                             "method": "initialize", "params": {"protocolVersion": "2025-06-18",
                             "capabilities": {}, "clientInfo": {"name": "herder-public-smoke", "version": "1"}}})
    status, challenge, body, row = request("mcp-unauthenticated", "/mcp", headers=rpc_headers, body=initialize)
    row["challenge_matches"] = bool(re.fullmatch(
        fr'(?i:Bearer)\s+resource_metadata="{re.escape(expected_metadata)}"(?:,\s*scope="{OWNER_SCOPE}")?',
        challenge,
    ))
    row["denied_without_effect"] = body.get("code") == "unauthorized" and body.get("effect") == "none"
    row["pass"] = status == 401 and row["challenge_matches"] and row["denied_without_effect"]

    status, _, body, row = request("resource-metadata", RESOURCE_PATH)
    row["pass"] = (status == 200 and body.get("resource") == ORIGIN + "/mcp"
                   and body.get("authorization_servers") == [ORIGIN]
                   and supports(body, "bearer_methods_supported", "header")
                   and supports(body, "scopes_supported", OWNER_SCOPE))

    status, _, body, row = request("authorization-server", "/.well-known/oauth-authorization-server")
    row["pass"] = (status == 200 and body.get("issuer") == ORIGIN
                   and body.get("authorization_endpoint") == ORIGIN + "/oauth/authorize"
                   and body.get("token_endpoint") == ORIGIN + "/oauth/token"
                   and supports(body, "grant_types_supported", "authorization_code")
                   and supports(body, "response_types_supported", "code")
                   and supports(body, "code_challenge_methods_supported", "S256"))

    status, _, body, row = request(
        "mcp-invalid-bearer", "/mcp", headers=(*rpc_headers, "Authorization: Bearer herder-smoke-invalid"),
        body=json.dumps({"jsonrpc": "2.0", "id": f"{run_id}-mcp-invalid-bearer", "method": "tools/list"}),
    )
    row["denied_without_effect"] = body.get("code") == "unauthorized" and body.get("effect") == "none"
    row["pass"] = status == 401 and row["denied_without_effect"]

    status, _, body, row = request("token-missing-client", "/oauth/token",
                                   headers=("Content-Type: application/x-www-form-urlencoded",),
                                   body="grant_type=authorization_code")
    row["invalid_client"] = body.get("error") == "invalid_client"
    row["pass"] = status == 401 and row["invalid_client"] and "access_token" not in body

    return summary({"stable": generation == read_identity(), "source_sha": source_sha, "binary_sha256": binary_sha})


def supports(document, key, value):
    values = document.get(key)
    return isinstance(values, list) and value in values


def main(args):
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,47}", args.run_id) or not re.fullmatch(r"[a-f0-9]{40}", args.sha):
        print(json.dumps({"status": "FAIL", "code": "invalid_run_id_or_source_sha"}))
        return 1
    try:
        ip = public_ip(args.public_ip)
        rollout = runpy.run_path(str(Path(__file__).with_name("rollout-rust-http.py")))
        release, manifest = rollout["candidate"](args.catalog, args.sha)
    except (OSError, ValueError, TypeError):
        print(json.dumps({"run_id": args.run_id, "status": "FAIL", "code": "public_ip_or_installed_manifest_invalid"}))
        return 1

    def read_identity():
        try:
            generation = rollout["active_generation"]("agent-herder.service", release / "herder-http")
            if generation is not None:
                argv = Path(f"/proc/{generation[0]}/cmdline").read_bytes().split(b"\0")
                pairs = list(zip(argv, argv[1:]))
                if ((b"--public-origin", ORIGIN.encode()) in pairs
                        and (b"--listen", b"127.0.0.1:18787") in pairs):
                    return generation
        except (OSError, subprocess.TimeoutExpired):
            return None
        return None

    result = run(args.run_id, args.sha, manifest["binary_sha256"], ip, read_identity)
    print(json.dumps(result, sort_keys=True))
    return 2 if result["status"] == "BLOCKED" else 1
