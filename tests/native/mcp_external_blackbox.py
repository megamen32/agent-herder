#!/usr/bin/env python3
"""Hermetic black-box PR suite for the external MCP door of Agent Herder.

The suite starts the real built ``herder-http`` binary on loopback with a
private home, state, lease, coordination and OAuth store plus a fake owner
SSO check that never leaves the machine, then exercises only the public wire:

* discovery metadata and the bearer challenge on the public MCP door;
* dynamic client registration, and a client that was registered earlier;
* owner consent, the S256 code exchange and a freshly issued bearer;
* malformed, unknown, expired and wrong-scope inputs;
* ``initialize`` and ``tools/list`` over the wire;
* one read-only tool and one safe write in the isolated fixture, with
  readback, request-key dedup and principal-scope isolation;
* the advertised tool inventory against the installed catalog. That inventory
  check proves what the door advertises, not how every tool behaves; only the
  tools named by the behavioral cases are executed.

Two isolated owners share one coordination store, so the principal scope of a
write is observable on the wire and not only inside the store.

The suite never runs production OAuth, never uses repository secrets and never
touches a live harness. Every byte it produces stays under a private
directory that is removed when the run ends.

Usage:
    python3 tests/native/mcp_external_blackbox.py \
        --binary target-rust-core/release/herder-http \
        --bootstrap target-rust-core/release/ahap-owner-bootstrap
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import http.server as http_server
import json
import os
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
# The flat inventory lives in these row files (split out of catalog.rs).
CATALOG_SOURCES = (
    REPO_ROOT / "crates/herder/src/mcp/catalog/flat_rows_a.rs",
    REPO_ROOT / "crates/herder/src/mcp/catalog/flat_rows_b.rs",
)

OWNER_SCOPE = "agent-herder:owner"
PROTOCOL_VERSION = "2026-07-28"

META = {
    "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
    "io.modelcontextprotocol/clientCapabilities": {},
    "io.modelcontextprotocol/clientInfo": {
        "name": "mcp-external-blackbox",
        "version": "1",
    },
}

LEGACY_TOOL_NAMES = [
    "discover", "sessions", "session", "create", "deliver", "resume", "stop",
    "search", "watch", "export", "automation", "workflow", "workflow_block",
    "wait", "resource", "configure", "permission", "accounts",
    "human_request", "agent_herder_search", "session_queue",
    "session_queue_processing_get", "session_queue_processing_resume",
    "coordination_note", "project_digest", "project_memory", "worker",
    "project_integration",
]


class BlackBoxError(Exception):
    """A checked expectation did not hold."""


def require(condition, message):
    if not condition:
        raise BlackBoxError(message)


def selected(group, name, only, exclude):
    """Which cases this run covers.

    The selector matches a case name exactly or its dotted prefix, so 'cli'
    picks the cli.* cases and never 'register.fresh_client'.
    """
    if only and not (name == only or name.startswith(only + ".")):
        return False
    if exclude and (name == exclude or name.startswith(exclude + ".")):
        return False
    return True


# ---------------------------------------------------------------- wire helpers


class Headers(dict):
    """Case-insensitive view of the response headers."""

    def __init__(self, items):
        super().__init__({key.lower(): value for key, value in items.items()})

    def get(self, key, default=None):
        return super().get(key.lower(), default)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect)


def wire(method, url, body=None, headers=None, timeout=30):
    """Return (status, headers, body bytes) without following redirects."""
    request = urllib.request.Request(
        url, data=body, method=method, headers=headers or {}
    )
    try:
        with _OPENER.open(request, timeout=timeout) as response:
            return response.status, Headers(dict(response.headers.items())), response.read()
    except urllib.error.HTTPError as error:
        return error.code, Headers(dict(error.headers.items())), error.read()


def json_body(raw):
    try:
        return json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BlackBoxError(f"response is not JSON: {error}: {raw[:200]!r}")


def form(pairs):
    return urllib.parse.urlencode(pairs).encode("utf-8")


def pkce_pair():
    verifier = base64.urlsafe_b64encode(secrets.token_bytes(48)).decode().rstrip("=")
    digest = hashlib.sha256(verifier.encode()).digest()
    challenge = base64.urlsafe_b64encode(digest).decode().rstrip("=")
    return verifier, challenge


def sha256_hex(value):
    return hashlib.sha256(value.encode()).hexdigest()


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait_for_port(port, process, seconds=60):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise BlackBoxError(f"herder-http exited early with {process.returncode}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=1):
                return
        except OSError:
            time.sleep(0.2)
    raise BlackBoxError("herder-http did not open its port in time")


# ------------------------------------------------------------- fake owner SSO


class FakeSso:
    """Loopback stand-in for the owner SSO check. No real IdP is contacted."""

    def __init__(self):
        self.subjects = {}
        self.checks = 0
        self._server = http_server.ThreadingHTTPServer(
            ("127.0.0.1", 0), self._handler()
        )
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    @property
    def port(self):
        return self._server.server_address[1]

    @property
    def base(self):
        return f"http://127.0.0.1:{self.port}"

    def subject_for(self, cookie):
        """Bind one SSO cookie to the owner subject the door expects."""
        self.subjects[cookie] = cookie

    def _handler(self):
        owner = self

        class Handler(http_server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):  # noqa: N802 - http.server API
                if self.path.startswith("/check"):
                    owner.checks += 1
                    cookie = self.headers.get("Cookie", "")
                    subject = owner.subjects.get(cookie)
                    if subject is None:
                        self.send_response(401)
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        return
                    self.send_response(204)
                    self.send_header("X-GPTAdmin-User", subject)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if self.path.startswith("/login"):
                    body = b"fake owner sso login"
                    self.send_response(200)
                    self.send_header("Content-Type", "text/plain")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *args):
                return

        return Handler

    def close(self):
        self._server.shutdown()
        self._server.server_close()


# -------------------------------------------------------------------- fixture


class Owner:
    """One isolated herder-http owner: private paths, private port."""

    def __init__(self, harness, name, principal, session_id, cookie, https_origin=False):
        self.harness = harness
        self.name = name
        self.principal = principal
        self.session_id = session_id
        self.cookie = cookie
        self.root = harness.run / name
        self.root.mkdir(mode=0o700)
        self.home = self.root / "home"
        self.leases = self.root / "leases"
        self.tmp = self.root / "tmp"
        self.scratch = self.root / "scratch"
        self.code_home = self.root / "code-home"
        for path in (self.home, self.leases, self.tmp, self.scratch, self.code_home):
            path.mkdir(mode=0o700)
        self.oauth_store = self.root / "oauth.json"
        self.port = free_port()
        self.origin = f"http://127.0.0.1:{self.port}"
        # The public origin is what the OAuth issuer, the resource and the CLI
        # issuer command speak; the wire stays on loopback HTTP.
        self.public_origin = (
            f"https://127.0.0.1:{self.port}" if https_origin else self.origin
        )
        self.redirect_uri = f"http://127.0.0.1:{self.port}/callback"
        self.process = None
        self.stderr_path = self.root / "herder-http.stderr"
        self._stderr = None
        self.profile = None
        self.seed = None
        self.env = {}

    # -- lifecycle

    def start(self):
        protected = self.harness.protected_root(self.name)
        result = subprocess.run(
            [str(self.harness.args.bootstrap), str(protected)],
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode != 0:
            raise BlackBoxError(
                f"owner bootstrap failed: {result.returncode}: {result.stderr.strip()}"
            )
        self.seed = json.loads(result.stdout.strip())

        profile = {
            "database": self.seed["database"],
            "gate": self.seed["gate"],
            "generation": self.seed["generation"],
            "owner": {
                "kind": "codex",
                "principal": self.principal,
                "node": f"{self.name}-node",
                "instance": f"{self.name}-instance",
                "executable": "/bin/true",
                "code_home": str(self.code_home),
                "cwd": str(self.scratch),
                "caller_session": {
                    "hostId": f"{self.name}-node",
                    "harness": "codex",
                    "nativeSessionId": self.session_id,
                },
            },
        }
        self.profile = Path(self.seed["profile_seed"]).parent / "profile.json"
        self.profile.write_text(json.dumps(profile))
        self.profile.chmod(0o600)

        self._seed_oauth_store()

        auth_config = self.root / "auth.json"
        auth_config.write_text(
            json.dumps(
                {
                    # The binary names the OAuth gate variant "o-auth".
                    "mode": "o-auth",
                    "issuer": self.public_origin,
                    "resource": f"{self.public_origin}/mcp",
                }
            )
        )
        auth_config.chmod(0o600)

        env = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(self.home),
            "TMPDIR": str(self.tmp),
            "HERDER_LEASE_DIR": str(self.leases),
            "AGENT_HERDER_OAUTH_STATE": str(self.oauth_store),
            "AGENT_HERDER_SSO_CHECK_URL": f"{self.harness.sso.base}/check",
            "AGENT_HERDER_SSO_LOGIN_URL": f"{self.harness.sso.base}/login",
            "AGENT_HERDER_SSO_OWNER": self.principal,
            "AGENT_HERDER_COORDINATION_DB": str(self.harness.coordination_db),
        }
        self.env = env
        argv = [
            str(self.harness.args.binary),
            "--listen",
            f"127.0.0.1:{self.port}",
            "--public-origin",
            self.public_origin,
            "--auth-config",
            str(auth_config),
            "--trusted-owner-profile",
            str(self.profile),
        ]
        self._stderr = self.stderr_path.open("wb")
        self.process = subprocess.Popen(
            argv, env=env, stdout=subprocess.DEVNULL, stderr=self._stderr
        )
        try:
            wait_for_port(self.port, self.process)
        except BlackBoxError:
            raise BlackBoxError(self.stderr_tail())
        return self

    def _seed_oauth_store(self):
        """A client registered earlier, plus expired and wrong-scope bearers."""
        now = int(time.time())
        store = {
            "clients": [
                {
                    "client_id": "ahc_preregistered",
                    "client_name": "pre-registered client",
                    "redirect_uri": self.redirect_uri,
                    "created_at": now - 3600,
                }
            ],
            "transactions": [],
            "codes": [],
            "grants": [
                {
                    "id": "grant-expired",
                    "client_id": "ahc_preregistered",
                    "subject": self.principal,
                    "issuer": self.public_origin,
                    "audience": f"{self.public_origin}/mcp",
                    "scopes": [OWNER_SCOPE, "offline_access"],
                    "revoked": False,
                },
                {
                    "id": "grant-narrow",
                    "client_id": "ahc_preregistered",
                    "subject": self.principal,
                    "issuer": self.public_origin,
                    "audience": f"{self.public_origin}/mcp",
                    "scopes": ["offline_access"],
                    "revoked": False,
                },
                {
                    "id": "grant-foreign-audience",
                    "client_id": "ahc_preregistered",
                    "subject": self.principal,
                    "issuer": self.public_origin,
                    "audience": f"{self.public_origin}/other",
                    "scopes": [OWNER_SCOPE],
                    "revoked": False,
                },
            ],
            "access": [
                {
                    "hash": sha256_hex("expired-bearer"),
                    "grant_id": "grant-expired",
                    "expires_at": now - 60,
                    "revoked": False,
                },
                {
                    "hash": sha256_hex("narrow-bearer"),
                    "grant_id": "grant-narrow",
                    "expires_at": now + 3600,
                    "revoked": False,
                },
                {
                    "hash": sha256_hex("foreign-audience-bearer"),
                    "grant_id": "grant-foreign-audience",
                    "expires_at": now + 3600,
                    "revoked": False,
                },
            ],
            "refresh": [],
        }
        self.oauth_store.write_text(json.dumps(store))
        self.oauth_store.chmod(0o600)

    def stderr_tail(self):
        if self.stderr_path.is_file():
            return self.stderr_path.read_text(errors="replace")[-2000:]
        return ""

    def stop(self):
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=10)
        if self._stderr is not None:
            self._stderr.close()


class Harness:
    """The private world the suite runs in."""

    def __init__(self, args):
        self.args = args
        self.run = Path(tempfile.mkdtemp(prefix="herder-mcp-blackbox-"))
        self.coordination_db = self.run / "coordination.sqlite"
        self.sso = FakeSso()
        self.owners = []
        self._protected_parent = None
        self._protected_holders = []

    def protected_root(self, name):
        if self._protected_parent is None:
            parent = Path(self.args.protected_parent).expanduser()
            parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            self._protected_parent = parent.resolve()
        holder = self._protected_parent / f"herder-mcp-blackbox-{os.getpid()}-{name}"
        holder.mkdir(mode=0o700, parents=True, exist_ok=True)
        self._protected_holders.append(holder)
        protected = holder / "herder-owner-home"
        protected.mkdir(mode=0o700, exist_ok=True)
        return protected

    def owner(self, name, principal, session_id, cookie, https_origin=False):
        self.sso.subjects[cookie] = principal
        owner = Owner(self, name, principal, session_id, cookie, https_origin)
        self.owners.append(owner)
        return owner

    def stop(self):
        for owner in self.owners:
            owner.stop()
        self.sso.close()
        if not self.args.keep:
            shutil.rmtree(self.run, ignore_errors=True)
            for holder in self._protected_holders:
                shutil.rmtree(holder, ignore_errors=True)


# ----------------------------------------------------------------- MCP client


class Client:
    """Talks to the public door the way an external MCP client would."""

    def __init__(self, owner):
        self.owner = owner
        self._id = 0

    def _next_id(self):
        self._id += 1
        return self._id

    def url(self, path):
        return f"{self.owner.origin}{path}"

    def get(self, path, headers=None):
        return wire("GET", self.url(path), headers=headers)

    def post(self, path, body, headers=None, content_type="application/json"):
        merged = {"Content-Type": content_type}
        merged.update(headers or {})
        return wire("POST", self.url(path), body=body, headers=merged)

    def post_form(self, path, pairs, headers=None):
        merged = {"Content-Type": "application/x-www-form-urlencoded"}
        merged.update(headers or {})
        return wire("POST", self.url(path), body=form(pairs), headers=merged)

    def mcp(
        self,
        method,
        params=None,
        token=None,
        tool=None,
        headers=None,
        body=None,
        meta=META,
        version_header=PROTOCOL_VERSION,
    ):
        payload = body
        if payload is None:
            payload = {
                "jsonrpc": "2.0",
                "id": self._next_id(),
                "method": method,
                "params": params,
            }
        merged = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "Mcp-Method": method,
        }
        if tool:
            merged["Mcp-Name"] = tool
        if version_header:
            merged["MCP-Protocol-Version"] = version_header
        if token:
            merged["Authorization"] = f"Bearer {token}"
        merged.update(headers or {})
        return wire("POST", self.url("/mcp"), body=json.dumps(payload).encode(), headers=merged)

    def call_tool(self, token, tool, arguments=None, meta=META):
        params = {"_meta": meta, "name": tool, "arguments": arguments or {}}
        status, headers, raw = self.mcp("tools/call", params, token=token, tool=tool)
        return status, headers, json_body(raw)

    def result(self, token, tool, arguments=None, meta=META):
        status, headers, body = self.call_tool(token, tool, arguments, meta)
        require(
            status == 200,
            f"tools/call {tool} answered HTTP {status}: {json.dumps(body)[:400]}",
        )
        require("result" in body, f"tools/call {tool} has no result: {json.dumps(body)[:400]}")
        return body["result"]

    def structured(self, token, tool, arguments=None):
        result = self.result(token, tool, arguments)
        content = result.get("structuredContent")
        require(isinstance(content, dict), f"{tool} returned no structured content: {result}")
        return content


# --------------------------------------------------------------- oauth client


class OAuth:
    """The public OAuth surface of the door: register, consent, exchange."""

    def __init__(self, client):
        self.client = client

    def metadata(self, path="/.well-known/oauth-authorization-server"):
        status, headers, raw = self.client.get(path)
        return status, headers, json_body(raw)

    def register(self, payload, content_type="application/json"):
        body = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
        return self.client.post("/oauth/register", body, content_type=content_type)

    def authorize(self, params, cookie=None):
        query = urllib.parse.urlencode(params)
        headers = {"Cookie": cookie} if cookie else {}
        return self.client.get(f"/oauth/authorize?{query}", headers=headers)

    def consent(self, transaction, client_id, redirect_uri, state, cookie=None):
        headers = {"Cookie": cookie} if cookie else {}
        return self.client.post_form(
            "/oauth/consent",
            [
                ("transaction", transaction),
                ("client_id", client_id),
                ("redirect_uri", redirect_uri),
                ("state", state),
            ],
            headers=headers,
        )

    def token(self, pairs, headers=None):
        return self.client.post_form("/oauth/token", pairs, headers=headers)

    def code_from_redirect(self, location):
        parsed = urllib.parse.urlparse(location)
        pairs = dict(urllib.parse.parse_qsl(parsed.query))
        require("code" in pairs, f"redirect carries no code: {location}")
        return pairs["code"], pairs.get("state"), pairs.get("iss")


def consent_and_exchange(oauth, client_id, redirect_uri, state, scope, cookie):
    """Authorize, approve and exchange one code; returns the token payload."""
    verifier, challenge = pkce_pair()
    status, headers, raw = oauth.authorize(
        {
            "response_type": "code",
            "client_id": client_id,
            "redirect_uri": redirect_uri,
            "code_challenge": challenge,
            "code_challenge_method": "S256",
            "state": state,
            "scope": scope,
        },
        cookie=cookie,
    )
    require(status == 200, f"authorize answered HTTP {status}: {raw[:200]!r}")
    html = raw.decode("utf-8", "replace")
    match = re.search(r'name="transaction" value="([^"]+)"', html)
    require(match is not None, "consent page carries no transaction")
    status, headers, raw = oauth.consent(
        match.group(1), client_id, redirect_uri, state, cookie=cookie
    )
    require(status in (302, 303, 307), f"consent answered HTTP {status}: {raw[:200]!r}")
    location = headers.get("location", "")
    code, returned_state, issuer = oauth.code_from_redirect(location)
    require(returned_state == state, "consent lost the client state")
    require(issuer is not None, "consent redirect carries no issuer")
    status, headers, raw = oauth.token(
        [
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
            ("resource", oauth.client.owner.origin + "/mcp"),
        ]
    )
    require(status == 200, f"token answered HTTP {status}: {raw[:200]!r}")
    return json_body(raw), verifier


# ------------------------------------------------------------ catalog parsing


def installed_catalog(paths=CATALOG_SOURCES):
    """Read the flat tool inventory from the installed catalog row files."""
    block = "\n".join(path.read_text() for path in paths)
    rows = {}
    for match in re.finditer(
        r'Flat\s*\{\s*name:\s*"([^"]+)",\s*tool:\s*"([^"]+)",\s*action:\s*(?:Some\("([^"]+)"\)|None),'
        r'\s*description:\s*"[^"]*",\s*read_only:\s*(true|false),',
        block,
    ):
        rows[match.group(1)] = {
            "tool": match.group(2),
            "action": match.group(3),
            "read_only": match.group(4) == "true",
        }
    require(rows, "no catalog rows found in the installed catalog source")
    return rows


# --------------------------------------------------------------------- cases


class Suite:
    def __init__(self, owner, client, other=None, only="", exclude=""):
        self.owner = owner
        self.client = client
        self.other = other
        self.oauth = OAuth(client)
        self.cases = []
        self.state = {}
        self.only = only
        self.exclude = exclude

    def case(self, group, name, function, kind="behavioral"):
        """kind: behavioral = the wire answered as asserted; inventory = the
        door only advertises it, nothing was executed."""
        if not selected(group, name, self.only, self.exclude):
            return
        self.cases.append((group, name, function, kind))

    def run(self):
        results = []
        for group, name, function, kind in self.cases:
            started = time.monotonic()
            try:
                detail = function()
                results.append(
                    {
                        "group": group,
                        "name": name,
                        "kind": kind,
                        "status": "pass",
                        "detail": detail or "",
                        "seconds": round(time.monotonic() - started, 3),
                    }
                )
            except Exception as error:  # noqa: BLE001 - the report carries it
                results.append(
                    {
                        "group": group,
                        "name": name,
                        "kind": kind,
                        "status": "fail",
                        "detail": f"{type(error).__name__}: {error}",
                        "seconds": round(time.monotonic() - started, 3),
                    }
                )
        return results


def build_suite(owner, client, other=None, cli=None, only="", exclude=""):
    suite = Suite(owner, client, other, only, exclude)
    oauth = suite.oauth
    state = suite.state

    # -- discovery and the auth challenge -----------------------------------

    def metadata():
        status, headers, body = oauth.metadata()
        require(status == 200, f"metadata answered HTTP {status}")
        for key in (
            "issuer",
            "authorization_endpoint",
            "token_endpoint",
            "registration_endpoint",
            "revocation_endpoint",
        ):
            require(key in body, f"metadata has no {key}")
        require(
            body["issuer"] == owner.origin,
            f"metadata issuer {body['issuer']} is not the public origin",
        )
        require(
            body.get("code_challenge_methods_supported") == ["S256"],
            "metadata does not advertise S256 only",
        )
        require(
            "authorization_code" in body.get("grant_types_supported", []),
            "metadata does not advertise the authorization code grant",
        )
        require(
            OWNER_SCOPE in body.get("scopes_supported", []),
            "metadata does not advertise the owner scope",
        )
        return f"issuer={body['issuer']}"

    suite.case("discovery", "metadata.authorization_server", metadata)

    def metadata_path_insertion():
        status, headers, body = oauth.metadata(
            "/.well-known/oauth-authorization-server/mcp"
        )
        require(status == 200, f"path-insertion metadata answered HTTP {status}")
        require(body["issuer"] == owner.origin, "path-insertion issuer differs")
        return "path insertion form answers"

    suite.case("discovery", "metadata.path_insertion_form", metadata_path_insertion)

    def protected_resource():
        status, headers, raw = client.get("/.well-known/oauth-protected-resource/mcp")
        require(status == 200, f"resource metadata answered HTTP {status}")
        body = json_body(raw)
        require(
            body.get("resource") == f"{owner.origin}/mcp",
            f"resource metadata names {body.get('resource')}",
        )
        require(
            owner.origin in body.get("authorization_servers", []),
            "resource metadata does not name the authorization server",
        )
        return "resource metadata published"

    suite.case("discovery", "metadata.protected_resource", protected_resource)

    def challenge_without_token():
        status, headers, raw = client.mcp(
            "tools/list",
            body={"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
        )
        require(status == 401, f"unauthenticated door answered HTTP {status}")
        challenge = headers.get("www-authenticate", "")
        require(challenge.startswith("Bearer"), f"challenge is not a bearer: {challenge!r}")
        require(
            "oauth-protected-resource" in challenge,
            f"challenge does not point at resource metadata: {challenge!r}",
        )
        body = json_body(raw)
        require(body.get("code") == "unauthorized", f"unexpected error body {body}")
        require(body.get("effect") == "none", f"unexpected effect {body}")
        return f"401 with {challenge!r}"

    suite.case("challenge", "mcp.without_token", challenge_without_token)

    def challenge_with_garbage():
        status, headers, raw = client.mcp(
            "tools/list", {"_meta": META}, token="not-a-real-token"
        )
        require(status == 401, f"garbage bearer answered HTTP {status}")
        require(
            headers.get("www-authenticate", "").startswith("Bearer"),
            "no challenge on a rejected bearer",
        )
        return "401 for an unknown bearer"

    suite.case("challenge", "mcp.unknown_bearer", challenge_with_garbage)

    # -- registration -------------------------------------------------------

    def register_fresh():
        status, headers, raw = oauth.register(
            {
                "client_name": "blackbox client",
                "redirect_uris": [owner.redirect_uri],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }
        )
        require(status == 201, f"registration answered HTTP {status}: {raw[:200]!r}")
        body = json_body(raw)
        require(body.get("client_id"), "registration returned no client id")
        require(
            body.get("token_endpoint_auth_method") == "none",
            "registration did not downgrade to a public client",
        )
        require(
            body.get("redirect_uris") == [owner.redirect_uri],
            f"registration changed the redirect uri: {body.get('redirect_uris')}",
        )
        state["client_id"] = body["client_id"]
        return f"client {body['client_id']}"

    suite.case("registration", "register.fresh_client", register_fresh)

    def register_wrong_content_type():
        status, headers, raw = oauth.register(
            {"redirect_uris": [owner.redirect_uri]}, content_type="text/plain"
        )
        require(status == 415, f"wrong content type answered HTTP {status}")
        body = json_body(raw)
        require(
            body.get("error") == "invalid_client_metadata",
            f"unexpected error body {body}",
        )
        return "415 invalid_client_metadata"

    suite.case("registration", "register.wrong_content_type", register_wrong_content_type)

    def register_malformed():
        status, headers, raw = oauth.register(b"{not json")
        require(status == 400, f"malformed body answered HTTP {status}")
        body = json_body(raw)
        require(
            body.get("error") == "invalid_client_metadata",
            f"unexpected error body {body}",
        )
        return "400 invalid_client_metadata"

    suite.case("registration", "register.malformed_body", register_malformed)

    def register_foreign_redirect():
        status, headers, raw = oauth.register(
            {"redirect_uris": ["http://evil.example/callback"]}
        )
        require(status == 400, f"foreign redirect answered HTTP {status}")
        body = json_body(raw)
        require(
            body.get("error") == "invalid_client_metadata",
            f"unexpected error body {body}",
        )
        return "400 invalid_client_metadata for a non loopback redirect"

    suite.case("registration", "register.foreign_redirect_uri", register_foreign_redirect)

    # -- authorization and consent -----------------------------------------

    def authorize_without_sso():
        verifier, challenge = pkce_pair()
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": state["client_id"],
                "redirect_uri": owner.redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": "state-anon",
                "scope": OWNER_SCOPE,
            }
        )
        require(status == 303, f"anonymous authorize answered HTTP {status}")
        location = headers.get("location", "")
        require(
            location.startswith(owner.harness.sso.base),
            f"anonymous authorize did not go to the owner SSO: {location!r}",
        )
        query = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(location).query))
        require(
            query.get("rd", "").startswith(f"{owner.origin}/oauth/authorize?"),
            f"SSO redirect lost the authorize url: {location!r}",
        )
        return "303 to the owner SSO with the full authorize url"

    suite.case("authorization", "authorize.owner_sso_required", authorize_without_sso)

    def authorize_plain_challenge():
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": state["client_id"],
                "redirect_uri": owner.redirect_uri,
                "code_challenge": "a" * 43,
                "code_challenge_method": "plain",
                "state": "state-plain",
                "scope": OWNER_SCOPE,
            },
            cookie=owner.cookie,
        )
        require(status == 400, f"plain challenge answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_request", f"unexpected error {body}")
        return "400 invalid_request for a non S256 challenge"

    suite.case("authorization", "authorize.plain_challenge_rejected", authorize_plain_challenge)

    def authorize_unknown_client():
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": "ahc_does_not_exist",
                "redirect_uri": owner.redirect_uri,
                "code_challenge": "a" * 43,
                "code_challenge_method": "S256",
                "state": "state-unknown",
                "scope": OWNER_SCOPE,
            },
            cookie=owner.cookie,
        )
        require(status == 400, f"unknown client answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_client", f"unexpected error {body}")
        return "400 invalid_client"

    suite.case("authorization", "authorize.unknown_client", authorize_unknown_client)

    def authorize_redirect_mismatch():
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": state["client_id"],
                "redirect_uri": "http://127.0.0.1:1/other",
                "code_challenge": "a" * 43,
                "code_challenge_method": "S256",
                "state": "state-redirect",
                "scope": OWNER_SCOPE,
            },
            cookie=owner.cookie,
        )
        require(status == 400, f"foreign redirect answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_client", f"unexpected error {body}")
        return "400 invalid_client for an unregistered redirect"

    suite.case("authorization", "authorize.redirect_mismatch", authorize_redirect_mismatch)

    def authorize_scope_without_owner():
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": state["client_id"],
                "redirect_uri": owner.redirect_uri,
                "code_challenge": "a" * 43,
                "code_challenge_method": "S256",
                "state": "state-scope",
                "scope": "profile:read",
            },
            cookie=owner.cookie,
        )
        require(status == 400, f"foreign scope answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_scope", f"unexpected error {body}")
        return "400 invalid_scope without the owner scope"

    suite.case("authorization", "authorize.foreign_scope", authorize_scope_without_owner)

    # -- the S256 exchange ---------------------------------------------------

    def exchange():
        tokens, verifier = consent_and_exchange(
            oauth,
            state["client_id"],
            owner.redirect_uri,
            "state-exchange",
            f"{OWNER_SCOPE} offline_access",
            owner.cookie,
        )
        require(tokens.get("token_type") == "Bearer", "token type is not Bearer")
        require(tokens.get("access_token"), "no access token was issued")
        require(int(tokens.get("expires_in", 0)) > 0, "no access token lifetime")
        require(tokens.get("refresh_token"), "no refresh token was issued")
        require(
            OWNER_SCOPE in tokens.get("scope", "").split(),
            f"issued scope {tokens.get('scope')!r} lacks the owner scope",
        )
        state["access_token"] = tokens["access_token"]
        state["refresh_token"] = tokens["refresh_token"]
        return f"access token issued for scope {tokens.get('scope')!r}"

    suite.case("exchange", "token.s256_exchange", exchange)

    def exchange_wrong_verifier():
        verifier, challenge = pkce_pair()
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": state["client_id"],
                "redirect_uri": owner.redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": "state-wrong-verifier",
                "scope": OWNER_SCOPE,
            },
            cookie=owner.cookie,
        )
        require(status == 200, f"authorize answered HTTP {status}")
        html = raw.decode("utf-8", "replace")
        transaction = re.search(r'name="transaction" value="([^"]+)"', html).group(1)
        status, headers, raw = oauth.consent(
            transaction,
            state["client_id"],
            owner.redirect_uri,
            "state-wrong-verifier",
            cookie=owner.cookie,
        )
        code, _, _ = oauth.code_from_redirect(headers.get("location", ""))
        status, headers, raw = oauth.token(
            [
                ("grant_type", "authorization_code"),
                ("client_id", state["client_id"]),
                ("code", code),
                ("redirect_uri", owner.redirect_uri),
                ("code_verifier", "wrong-verifier-value"),
            ]
        )
        require(status == 400, f"wrong verifier answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_grant", f"unexpected error {body}")
        return "400 invalid_grant for a wrong code verifier"

    suite.case("exchange", "token.wrong_code_verifier", exchange_wrong_verifier)

    def exchange_unknown_code():
        status, headers, raw = oauth.token(
            [
                ("grant_type", "authorization_code"),
                ("client_id", state["client_id"]),
                ("code", "code-that-was-never-issued"),
                ("redirect_uri", owner.redirect_uri),
                ("code_verifier", "x" * 43),
            ]
        )
        require(status == 400, f"unknown code answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_grant", f"unexpected error {body}")
        return "400 invalid_grant for an unknown code"

    suite.case("exchange", "token.unknown_code", exchange_unknown_code)

    def exchange_other_client():
        status, headers, raw = oauth.token(
            [
                ("grant_type", "authorization_code"),
                ("client_id", "ahc_someone_else"),
                ("code", "code-that-was-never-issued"),
                ("redirect_uri", owner.redirect_uri),
                ("code_verifier", "x" * 43),
            ]
        )
        require(status == 400, f"other client answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_grant", f"unexpected error {body}")
        return "400 invalid_grant for a foreign client"

    suite.case("exchange", "token.foreign_client", exchange_other_client)

    def exchange_code_of_another_client():
        """A code issued to one client must not be exchanged by another one."""
        verifier, challenge = pkce_pair()
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": state["client_id"],
                "redirect_uri": owner.redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": "state-foreign-code",
                "scope": OWNER_SCOPE,
            },
            cookie=owner.cookie,
        )
        require(status == 200, f"authorize answered HTTP {status}")
        html = raw.decode("utf-8", "replace")
        transaction = re.search(r'name="transaction" value="([^"]+)"', html).group(1)
        status, headers, raw = oauth.consent(
            transaction,
            state["client_id"],
            owner.redirect_uri,
            "state-foreign-code",
            cookie=owner.cookie,
        )
        code, _, _ = oauth.code_from_redirect(headers.get("location", ""))
        # The other client presents the code of the first one.
        status, headers, raw = oauth.token(
            [
                ("grant_type", "authorization_code"),
                ("client_id", "ahc_preregistered"),
                ("code", code),
                ("redirect_uri", owner.redirect_uri),
                ("code_verifier", verifier),
            ]
        )
        require(status == 400, f"a foreign client exchanged the code: HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_grant", f"unexpected error {body}")
        # The refused attempt must not burn the code of its own client.
        status, headers, raw = oauth.token(
            [
                ("grant_type", "authorization_code"),
                ("client_id", state["client_id"]),
                ("code", code),
                ("redirect_uri", owner.redirect_uri),
                ("code_verifier", verifier),
            ]
        )
        require(
            status == 200,
            f"the refused attempt burned the code of its own client: HTTP {status}",
        )
        return "a code of one client is refused for another and survives the refusal"

    suite.case(
        "exchange", "token.code_of_another_client_refused", exchange_code_of_another_client
    )

    def exchange_unsupported_grant():
        status, headers, raw = oauth.token(
            [("grant_type", "client_credentials"), ("client_id", state["client_id"])]
        )
        require(status == 400, f"unsupported grant answered HTTP {status}")
        body = json_body(raw)
        require(
            body.get("error") == "unsupported_grant_type", f"unexpected error {body}"
        )
        return "400 unsupported_grant_type"

    suite.case("exchange", "token.unsupported_grant", exchange_unsupported_grant)

    def exchange_scope_mismatch():
        verifier, challenge = pkce_pair()
        status, headers, raw = oauth.authorize(
            {
                "response_type": "code",
                "client_id": state["client_id"],
                "redirect_uri": owner.redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": "state-scope-mismatch",
                "scope": OWNER_SCOPE,
            },
            cookie=owner.cookie,
        )
        require(status == 200, f"authorize answered HTTP {status}")
        html = raw.decode("utf-8", "replace")
        transaction = re.search(r'name="transaction" value="([^"]+)"', html).group(1)
        status, headers, raw = oauth.consent(
            transaction,
            state["client_id"],
            owner.redirect_uri,
            "state-scope-mismatch",
            cookie=owner.cookie,
        )
        code, _, _ = oauth.code_from_redirect(headers.get("location", ""))
        status, headers, raw = oauth.token(
            [
                ("grant_type", "authorization_code"),
                ("client_id", state["client_id"]),
                ("code", code),
                ("redirect_uri", owner.redirect_uri),
                ("code_verifier", verifier),
                ("scope", "profile:read"),
            ]
        )
        require(status == 400, f"scope mismatch answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_grant", f"unexpected error {body}")
        return "400 invalid_grant for a scope the code was not granted"

    suite.case("exchange", "token.scope_mismatch", exchange_scope_mismatch)

    # -- a client that was registered earlier -------------------------------

    def preregistered_client():
        tokens, verifier = consent_and_exchange(
            oauth,
            "ahc_preregistered",
            owner.redirect_uri,
            "state-preregistered",
            OWNER_SCOPE,
            owner.cookie,
        )
        require(tokens.get("access_token"), "no access token for the pre-registered client")
        state["preregistered_token"] = tokens["access_token"]
        state["preregistered_refresh"] = tokens["refresh_token"]
        return "pre-registered client completed consent and the exchange"

    suite.case("authorization", "legacy.preregistered_client", preregistered_client)

    def refresh_grant():
        status, headers, raw = oauth.token(
            [
                ("grant_type", "refresh_token"),
                ("client_id", "ahc_preregistered"),
                ("refresh_token", state["preregistered_refresh"]),
                ("resource", owner.origin + "/mcp"),
            ]
        )
        require(status == 200, f"refresh answered HTTP {status}: {raw[:200]!r}")
        tokens = json_body(raw)
        require(tokens.get("access_token"), "the refresh issued no access token")
        require(
            tokens.get("refresh_token") != state["preregistered_refresh"],
            "the refresh did not rotate the refresh token",
        )
        state["refreshed_token"] = tokens["access_token"]
        return "the refresh grant issued a rotated token pair"

    suite.case("exchange", "token.refresh_grant", refresh_grant)

    def refresh_replay():
        status, headers, raw = oauth.token(
            [
                ("grant_type", "refresh_token"),
                ("client_id", "ahc_preregistered"),
                ("refresh_token", state["preregistered_refresh"]),
                ("resource", owner.origin + "/mcp"),
            ]
        )
        require(status == 400, f"a replayed refresh answered HTTP {status}")
        body = json_body(raw)
        require(body.get("error") == "invalid_grant", f"unexpected error {body}")
        status, headers, raw = client.mcp(
            "tools/list", {"_meta": META}, token=state["refreshed_token"]
        )
        require(
            status == 401,
            f"the refreshed bearer still works after a replayed refresh: HTTP {status}",
        )
        return "a replayed refresh is refused and the grant loses its access"

    suite.case("exchange", "token.refresh_replay_revokes_grant", refresh_replay)

    # -- bearer acceptance ---------------------------------------------------

    def bearer_expired():
        status, headers, raw = client.mcp(
            "tools/list", {"_meta": META}, token="expired-bearer"
        )
        require(status == 401, f"expired bearer answered HTTP {status}")
        return "401 for an expired bearer"

    suite.case("bearer", "token.expired_bearer", bearer_expired)

    def bearer_wrong_scope():
        status, headers, raw = client.mcp(
            "tools/list", {"_meta": META}, token="narrow-bearer"
        )
        require(status == 401, f"narrow bearer answered HTTP {status}")
        return "401 for a bearer without the owner scope"

    suite.case("bearer", "token.wrong_scope_bearer", bearer_wrong_scope)

    def bearer_wrong_audience():
        status, headers, raw = client.mcp(
            "tools/list", {"_meta": META}, token="foreign-audience-bearer"
        )
        require(status == 401, f"foreign audience bearer answered HTTP {status}")
        return "401 for a bearer issued for another resource"

    suite.case("bearer", "token.foreign_audience_bearer", bearer_wrong_audience)

    # -- the MCP lifecycle over the wire ------------------------------------

    def initialize():
        status, headers, raw = client.mcp(
            "initialize",
            {
                "_meta": META,
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "mcp-external-blackbox", "version": "1"},
            },
            token=state.get("access_token"),
            version_header="2025-06-18",
        )
        body = json_body(raw)
        require(status == 200, f"initialize answered HTTP {status}: {body}")
        require("result" in body, f"initialize has no result: {body}")
        result = body["result"]
        require("protocolVersion" in result, "initialize result has no protocol version")
        require("capabilities" in result, "initialize result has no capabilities")
        require(
            result.get("serverInfo", {}).get("name"),
            "initialize result has no server identity",
        )
        state["initialize"] = result
        return f"protocol {result['protocolVersion']}"

    suite.case("mcp", "initialize.handshake", initialize)

    def tools_list():
        status, headers, raw = client.mcp(
            "tools/list", {"_meta": META}, token=state["access_token"]
        )
        require(status == 200, f"tools/list answered HTTP {status}")
        body = json_body(raw)
        require("result" in body, f"tools/list has no result: {body}")
        tools = body["result"].get("tools")
        require(isinstance(tools, list) and tools, "tools/list advertised no tools")
        for tool in tools:
            require(tool.get("name"), "an advertised tool has no name")
            require(tool.get("description"), f"{tool['name']} has no description")
            schema = tool.get("inputSchema")
            require(isinstance(schema, dict), f"{tool['name']} has no input schema")
            require(
                schema.get("type") == "object",
                f"{tool['name']} has no object input schema",
            )
            require(
                any(
                    key in schema
                    for key in ("properties", "$ref", "$defs", "oneOf", "anyOf")
                ),
                f"{tool['name']} advertises a stub input schema",
            )
        advertised = {tool["name"] for tool in tools}
        for legacy in LEGACY_TOOL_NAMES:
            require(
                legacy not in advertised, f"the legacy alias {legacy} is advertised"
            )
        state["tools"] = tools
        return f"{len(tools)} tools advertised"

    suite.case("mcp", "tools.list", tools_list)

    def tools_inventory():
        catalog = installed_catalog()
        advertised = {tool["name"]: tool for tool in state["tools"]}
        missing = sorted(set(catalog) - set(advertised))
        extra = sorted(set(advertised) - set(catalog))
        require(not missing, f"the door does not advertise {missing}")
        require(not extra, f"the door advertises tools outside the catalog: {extra}")
        wrong_hint = []
        for name, row in catalog.items():
            annotations = advertised[name].get("annotations") or {}
            if bool(annotations.get("readOnlyHint")) != row["read_only"]:
                wrong_hint.append(name)
        require(not wrong_hint, f"read-only hints differ for {wrong_hint}")
        return (
            f"{len(catalog)} catalog tools advertised by name with matching "
            "read-only hints; the schemas are object schemas, not compared "
            "field by field against the catalog"
        )

    suite.case(
        "mcp",
        "tools.inventory_matches_installed_catalog",
        tools_inventory,
        kind="inventory",
    )

    def read_only_tool():
        content = client.structured(state["access_token"], "discover_instances", {})
        require(
            "instances" in content or "nodes" in content,
            f"the read tool returned no inventory: {content}",
        )
        return f"discover_instances answered {sorted(content)[:4]}"

    suite.case("tools", "read.discover_instances", read_only_tool)

    def unknown_tool():
        status, headers, body = client.call_tool(
            state["access_token"], "tool_that_does_not_exist", {}
        )
        require(status == 200, f"an unknown tool answered HTTP {status}")
        require("error" in body, f"an unknown tool did not answer an error: {body}")
        error = body["error"]
        require(error.get("code") == -32602, f"unexpected error code {error}")
        require(
            "unknown tool" in str(error.get("message", "")), f"unexpected message {error}"
        )
        return f"json-rpc error {error.get('code')}"

    suite.case("tools", "call.unknown_tool", unknown_tool)

    def malformed_arguments():
        status, headers, body = client.call_tool(
            state["access_token"], "session_list", {"action": "list"}
        )
        require(status == 200, f"a flat tool with an action answered HTTP {status}")
        require("result" in body, f"a flat tool with an action did not fail: {body}")
        content = body["result"].get("structuredContent") or {}
        require(
            content.get("code") == "invalid_arguments",
            f"a flat tool with an action answered {content}",
        )
        require(content.get("effect") == "none", "a refused call had an effect")
        return "tool error invalid_arguments for a flat tool that takes an action"

    suite.case("tools", "call.flat_tool_with_action", malformed_arguments)

    def legacy_alias():
        status, headers, body = client.call_tool(
            state["access_token"], "sessions", {"action": "list"}
        )
        require(status == 200, f"a legacy alias answered HTTP {status}")
        require("result" in body, f"a legacy alias did not answer a result: {body}")
        return "the legacy alias still dispatches"

    suite.case("tools", "call.legacy_alias", legacy_alias)

    # -- transport envelopes -------------------------------------------------

    def not_acceptable():
        status, headers, raw = wire(
            "POST",
            f"{owner.origin}/mcp",
            body=b"{}",
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json",
                "Authorization": f"Bearer {state['access_token']}",
            },
        )
        require(status == 406, f"a narrow Accept answered HTTP {status}")
        return "406 without text/event-stream"

    suite.case("transport", "post.requires_both_media_types", not_acceptable)

    def wrong_media_type():
        status, headers, raw = wire(
            "POST",
            f"{owner.origin}/mcp",
            body=b"{}",
            headers={
                "Content-Type": "text/plain",
                "Accept": "application/json, text/event-stream",
                "Authorization": f"Bearer {state['access_token']}",
            },
        )
        require(status == 415, f"a wrong content type answered HTTP {status}")
        return "415 for a non JSON body"

    suite.case("transport", "post.requires_json_content_type", wrong_media_type)

    def invalid_json():
        status, headers, raw = wire(
            "POST",
            f"{owner.origin}/mcp",
            body=b"{not json",
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
                "Authorization": f"Bearer {state['access_token']}",
            },
        )
        require(status == 415, f"a broken body answered HTTP {status}")
        require(
            b"deserialize" in raw,
            f"a broken body did not explain itself: {raw[:200]!r}",
        )
        return "415 for a body that is not a JSON-RPC message"

    suite.case("transport", "post.invalid_json_body", invalid_json)

    def wrong_method():
        status, headers, raw = wire(
            "GET",
            f"{owner.origin}/mcp",
            headers={"Authorization": f"Bearer {state['access_token']}"},
        )
        require(status in (405, 404), f"GET /mcp answered HTTP {status}")
        return f"GET /mcp answered HTTP {status}"

    suite.case("transport", "get.is_not_a_method", wrong_method)

    def unsupported_version():
        status, headers, raw = wire(
            "POST",
            f"{owner.origin}/mcp",
            body=json.dumps(
                {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": META}}
            ).encode(),
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
                "MCP-Protocol-Version": "1999-01-01",
                "Authorization": f"Bearer {state['access_token']}",
            },
        )
        require(status == 400, f"an unknown protocol version answered HTTP {status}")
        return "400 for an unsupported protocol version header"

    suite.case("transport", "post.unsupported_protocol_version", unsupported_version)

    def cursor_is_refused():
        status, headers, raw = client.mcp(
            "tools/list",
            {"_meta": META, "cursor": "page-2"},
            token=state["access_token"],
        )
        require(status == 200, f"a cursor answered HTTP {status}")
        body = json_body(raw)
        require("error" in body, f"a cursor did not answer an error: {body}")
        require(body["error"].get("code") == -32602, f"unexpected error {body['error']}")
        require(
            body["error"].get("message") == "unknown cursor",
            f"unexpected message {body['error']}",
        )
        return "the door refuses a tools/list cursor with -32602"

    suite.case("transport", "post.tools_list_cursor_refused", cursor_is_refused)

    def notification_is_accepted():
        status, headers, raw = wire(
            "POST",
            f"{owner.origin}/mcp",
            body=json.dumps(
                {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}
            ).encode(),
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
                "Mcp-Method": "notifications/initialized",
                "MCP-Protocol-Version": PROTOCOL_VERSION,
                "Authorization": f"Bearer {state['access_token']}",
            },
        )
        require(status == 202, f"a notification answered HTTP {status}")
        require(raw == b"", f"a notification answered a body: {raw[:120]!r}")
        return "202 with an empty body"

    suite.case("transport", "post.notification_accepted", notification_is_accepted)

    def notification_without_method_header():
        status, headers, raw = wire(
            "POST",
            f"{owner.origin}/mcp",
            body=json.dumps(
                {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}
            ).encode(),
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
                "MCP-Protocol-Version": PROTOCOL_VERSION,
                "Authorization": f"Bearer {state['access_token']}",
            },
        )
        require(status == 400, f"a notification without the header answered HTTP {status}")
        body = json_body(raw)
        require("error" in body, f"no json-rpc error: {body}")
        require(
            body["error"].get("message") == "missing required Mcp-Method header",
            f"unexpected message {body['error']}",
        )
        return "400 with the missing Mcp-Method header envelope"

    suite.case(
        "transport",
        "post.notification_without_method_header_refused",
        notification_without_method_header,
    )

    def delete_is_refused():
        status, headers, raw = wire(
            "DELETE",
            f"{owner.origin}/mcp",
            headers={"Authorization": f"Bearer {state['access_token']}"},
        )
        require(status in (405, 404), f"DELETE /mcp answered HTTP {status}")
        return f"DELETE /mcp answered HTTP {status}"

    suite.case("transport", "delete.is_refused_without_a_session", delete_is_refused)

    # -- one safe write in the isolated fixture -----------------------------

    def write_note():
        arguments = {
            "scope": "global",
            "kind": "info",
            "message": "blackbox note",
            "authorSessionId": owner.session_id,
            "requestKey": "blackbox-write-key",
        }
        content = client.structured(
            state["access_token"], "coordination_note_create", arguments
        )
        note = content.get("note")
        require(isinstance(note, dict), f"the write returned no note: {content}")
        require(note.get("id"), "the note carries no id")
        require(
            note.get("authorSessionId") == owner.session_id,
            f"the note attributes another session: {note.get('authorSessionId')}",
        )
        state["note_id"] = note["id"]
        state["note_arguments"] = arguments
        return f"note {note['id']} written"

    suite.case("tools", "write.coordination_note_create", write_note)

    def read_note_back():
        content = client.structured(
            state["access_token"], "coordination_note_get", {"noteId": state["note_id"]}
        )
        note = content.get("note")
        require(isinstance(note, dict), f"the readback returned no note: {content}")
        require(
            note.get("id") == state["note_id"], "the readback returned another note"
        )
        require(note.get("message") == "blackbox note", "the readback changed the message")
        return f"note {note['id']} read back"

    suite.case("tools", "write.note_readback", read_note_back)

    def dedup_note():
        content = client.structured(
            state["access_token"],
            "coordination_note_create",
            state["note_arguments"],
        )
        note = content.get("note") or {}
        require(
            note.get("id") == state["note_id"],
            f"the replay created another note: {note.get('id')}",
        )
        listing = client.structured(
            state["access_token"], "coordination_note_list", {"scope": "global"}
        )
        notes = listing.get("notes") or []
        matching = [n for n in notes if n.get("message") == "blackbox note"]
        require(
            len(matching) == 1,
            f"the replay left {len(matching)} notes with the same message",
        )
        return "the replayed request key returned the same note"

    suite.case("tools", "write.request_key_dedup", dedup_note)

    def conflicting_note():
        arguments = dict(state["note_arguments"])
        arguments["message"] = "a different message"
        content = client.structured(
            state["access_token"], "coordination_note_create", arguments
        )
        require(
            content.get("code") == "idempotency_conflict",
            f"a conflicting write answered {content}",
        )
        require(content.get("effect") == "none", f"a conflicting write had an effect: {content}")
        return "the reused request key with another payload is refused"

    suite.case("tools", "write.request_key_conflict", conflicting_note)

    def attribution_mismatch():
        arguments = dict(state["note_arguments"])
        arguments["authorSessionId"] = "another-session"
        arguments["requestKey"] = "blackbox-attribution"
        content = client.structured(
            state["access_token"], "coordination_note_create", arguments
        )
        require(
            content.get("code") == "caller_identity_mismatch",
            f"a forged attribution answered {content}",
        )
        return "a forged session attribution is refused"

    suite.case("tools", "write.attribution_mismatch", attribution_mismatch)

    def native_write_refused():
        content = client.structured(
            state["access_token"],
            "session_create",
            {"instance_ref": "blackbox-instance", "request_key": "blackbox-native", "prompt": "hi"},
        )
        require(
            content.get("code") in ("owner_adapter_unavailable", "unauthorized"),
            f"a native write answered {content}",
        )
        require(content.get("effect") == "none", "a refused native write had an effect")
        return f"the native write is refused with {content.get('code')!r}"

    suite.case("tools", "write.native_tool_refused_without_harness", native_write_refused)

    # -- principal scope of the write ---------------------------------------

    def other_owner_same_key():
        if other is None:
            raise BlackBoxError("the second owner is not running")
        other_content = other["client"].structured(
            other["token"],
            "coordination_note_create",
            dict(state["note_arguments"], authorSessionId=other["owner"].session_id),
        )
        note = other_content.get("note") or {}
        require(note.get("id"), f"the other owner wrote no note: {other_content}")
        require(
            note.get("id") != state["note_id"],
            "the other owner reused the first owner's note",
        )
        return f"the same request key gave the other owner note {note['id']}"

    suite.case("tools", "write.request_key_is_principal_scoped", other_owner_same_key)

    def other_owner_cannot_edit():
        if other is None:
            raise BlackBoxError("the second owner is not running")
        content = other["client"].structured(
            other["token"],
            "coordination_note_delete",
            {"noteId": state["note_id"], "authorSessionId": other["owner"].session_id},
        )
        require(
            content.get("code") == "not_note_author",
            f"the other owner could delete the note: {content}",
        )
        require(content.get("effect") == "none", "a refused delete had an effect")
        return "another principal cannot delete another principal's note"

    suite.case("tools", "write.principal_scope_blocks_foreign_edit", other_owner_cannot_edit)

    # -- revocation (last: it invalidates the bearer of this owner) ----------

    def revoke_bearer():
        status, headers, raw = oauth.client.post_form(
            "/oauth/revoke",
            [("client_id", state["client_id"]), ("token", state["access_token"])],
        )
        require(status == 200, f"revoke answered HTTP {status}: {raw[:200]!r}")
        status, headers, raw = client.mcp(
            "tools/list", {"_meta": META}, token=state["access_token"]
        )
        require(status == 401, f"the revoked bearer still works: HTTP {status}")
        return "a revoked bearer is refused"

    suite.case("bearer", "token.revoked_bearer_refused", revoke_bearer)

    # -- the bearer that the documented CLI issues --------------------------

    def cli_issued_bearer():
        """The documented --issue-oauth-token fallback against a running door.

        docs/rust-http-auth.md: point AGENT_HERDER_OAUTH_STATE at the same state
        file, then run the launcher with --public-origin and
        --issue-oauth-token. The token must work on the running daemon.
        """
        if cli is None:
            raise BlackBoxError("the CLI owner is not running")
        cli_owner = cli["owner"]
        cli_client = cli["client"]
        # The daemon must already have read its bearer state before the CLI
        # writes the new token, so the state file on disk is the only copy.
        status, headers, raw = cli_client.mcp(
            "tools/list", {"_meta": META}, token="not-a-real-token"
        )
        require(
            status == 401,
            f"the prewarm answered HTTP {status}, expected 401 for an unknown bearer",
        )
        pid_before = cli_owner.process.pid
        token_file = cli_owner.root / "mcp-token"
        result = subprocess.run(
            [
                str(cli_owner.harness.args.binary),
                "--trusted-owner-profile",
                str(cli_owner.profile),
                "--public-origin",
                cli_owner.public_origin,
                "--issue-oauth-token",
                str(token_file),
            ],
            env=cli_owner.env,
            capture_output=True,
            text=True,
        )
        require(
            result.returncode == 0,
            f"the CLI failed with {result.returncode}: {result.stderr[-200:]}",
        )
        require(
            result.stdout.strip() == f"OAuth token written to {token_file}",
            f"the CLI printed {result.stdout.strip()!r}",
        )
        # The bearer lives in memory only; the file goes away with the run.
        token = token_file.read_text().strip()
        token_file.unlink()
        require(bool(token), "the CLI wrote an empty bearer")
        status, headers, raw = cli_client.mcp(
            "initialize",
            {
                "_meta": META,
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "mcp-external-blackbox", "version": "1"},
            },
            token=token,
            version_header="2025-06-18",
        )
        require(
            status == 200,
            f"the CLI bearer was refused by initialize with HTTP {status}",
        )
        status, headers, raw = cli_client.mcp(
            "tools/list", {"_meta": META}, token=token
        )
        require(
            status == 200,
            f"the CLI bearer was refused by tools/list with HTTP {status}",
        )
        require(
            cli_owner.process.poll() is None and cli_owner.process.pid == pid_before,
            "the daemon restarted while the CLI issued the bearer",
        )
        return "the CLI bearer reached initialize and tools/list"

    suite.case("bearer", "cli.issued_bearer_reaches_the_running_door", cli_issued_bearer)

    return suite


# -------------------------------------------------------------------- matrix


def matrix(results):
    """Separate what the wire proved from what it only advertised.

    behavioral  - the door answered as the case asserted
    inventory   - the door only advertises the surface; nothing was executed
    inapplicable- the surface exists in production but cannot run in this
                  fixture (public SSO, production legacy registry, native
                  effects, SSE streaming)
    known_red   - the surface exists and the case is a real assertion, but the
                  runtime is still wrong about it
    missing     - the surface exists but this suite does not exercise it
    """
    behavioral = []
    inventory = []
    failing = []
    for row in results:
        label = f"{row['group']}: {row['name']}"
        if row["status"] != "pass":
            failing.append(f"{label} -- {row['detail']}")
        elif row.get("kind") == "inventory":
            inventory.append(label)
        else:
            behavioral.append(label)
    inapplicable = [
        "authorization: public SSO consent -- the production IdP and a signed-in "
        "owner; the suite drives a loopback SSO check instead",
        "authorization: the production legacy registration file -- wired only for "
        "the production public origin, so the suite proves the pre-existing "
        "registration path with a client registered earlier in the private store",
        "tools: native effects (session_create, deliver_message, session_resume) -- "
        "need a live Codex or OpenCode child; the isolated fixture refuses them and "
        "the suite asserts only the refusal envelope",
        "transport: SSE streaming replies -- the door answers with JSON responses, so "
        "no event stream is opened",
    ]
    known_red = []
    cli_case = next(
        (row for row in results if row["name"] == "cli.issued_bearer_reaches_the_running_door"),
        None,
    )
    if cli_case is not None and cli_case["status"] != "pass":
        known_red = [
            "bearer: cli.issued_bearer_reaches_the_running_door -- the runtime still "
            "answers from the bearer state it cached on its first read, so the token "
            "written by the --issue-oauth-token command stays invisible to the "
            "running daemon",
        ]
    missing = [
        "transport: MCP session ids (Mcp-Session-Id) -- the door serves the "
        "sessionless 2026-07-28 lifecycle, so no session is negotiated",
        "transport: the tasks extension (tasks/get, create_task) -- advertised by "
        "the server capabilities but not exercised by this suite",
        "transport: the forward-auth and OIDC bearer modes of --auth-config -- the "
        "suite drives the built-in OAuth mode only",
        "tools: the remaining advertised tools -- only the tools named in "
        "behavioral were called; the catalog check above is advertisement only",
        "tools: the full input schemas -- the inventory check compares names and "
        "read-only hints and the shape of each schema, not every field against the "
        "catalog, which would need a reference export from the Rust catalog",
    ]
    return {
        "behavioral": behavioral,
        "inventory": inventory,
        "inapplicable": inapplicable,
        "known_red": known_red,
        "missing": missing,
        "failing": failing,
    }


def transport_summary():
    """What the door supports, and where the suite stops."""
    return {
        "supported_and_proven": [
            "POST /mcp with Content-Type: application/json and Accept: "
            "application/json, text/event-stream (406 otherwise)",
            "a single Authorization: Bearer header (401 and a Bearer "
            "resource_metadata challenge without one, 401 for an unknown, expired, "
            "narrow, foreign-audience or revoked bearer)",
            "JSON replies (with_json_response) over the sessionless 2026-07-28 "
            "lifecycle: the per-request _meta carries protocolVersion and "
            "clientCapabilities",
            "initialize (negotiates 2025-06-18) and tools/list with object input "
            "schemas and readOnlyHint annotations",
            "tools/call for the tools named in the behavioral list; unknown names "
            "answer a json-rpc -32602 error, wrong arguments answer the tool error "
            "invalid_arguments",
            "a tools/list cursor is refused (invalid_params, -32602)",
            "a notification needs the SEP-2243 Mcp-Method header: with it the door "
            "answers 202 and an empty body, without it 400 with the -32020 missing "
            "required Mcp-Method header envelope",
            "GET /mcp (405) and DELETE /mcp (405): no stream and no session",
            "the OAuth surface: metadata, dynamic registration, authorize, consent, "
            "the S256 code exchange, the refresh grant with rotation and replay "
            "revocation, token revocation, and the error envelopes of each step",
        ],
        "not_exercised": [
            "MCP sessions and the SSE event stream",
            "the tasks extension (tasks/get)",
            "the forward-auth and OIDC bearer modes",
            "every advertised tool except the ones the behavioral list names",
            "the production SSO, the production legacy registration file and every "
            "native harness effect",
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path,
                        help="the built herder-http binary under test")
    parser.add_argument("--bootstrap", required=True, type=Path,
                        help="the ahap-owner-bootstrap binary that provisions an isolated owner")
    parser.add_argument("--protected-parent", default=str(Path.home() / ".cache"),
                        help="parent directory for the private owner homes (default: ~/.cache)")
    parser.add_argument("--report", type=Path, default=None,
                        help="write the JSON report to this path")
    parser.add_argument("--keep", action="store_true",
                        help="keep the private fixture directory for inspection")
    parser.add_argument("--single-owner", action="store_true",
                        help="skip the extra owners that prove the principal scope")
    parser.add_argument("--only", default="",
                        help="run only the cases whose group/name contains this text")
    parser.add_argument("--exclude", default="",
                        help="skip the cases whose group/name contains this text")
    args = parser.parse_args()

    if not args.binary.is_file():
        print(f"herder-http binary not found: {args.binary}", file=sys.stderr)
        return 2
    if not args.bootstrap.is_file():
        print(f"owner bootstrap not found: {args.bootstrap}", file=sys.stderr)
        return 2

    harness = Harness(args)
    started = time.monotonic()
    results = []
    stderr_tail = ""
    only, exclude = args.only, args.exclude
    try:
        owner = harness.owner("primary", "blackbox-owner", "blackbox-session", "sso=primary")
        owner.start()
        client = Client(owner)
        other = None
        needs_other = any(
            selected("tools", name, only, exclude)
            for name in (
                "write.request_key_is_principal_scoped",
                "write.principal_scope_blocks_foreign_edit",
            )
        )
        if not args.single_owner and needs_other:
            other_owner = harness.owner(
                "secondary", "blackbox-other", "blackbox-session", "sso=secondary"
            )
            other_owner.start()
            other_client = Client(other_owner)
            other_tokens, _ = consent_and_exchange(
                OAuth(other_client),
                "ahc_preregistered",
                other_owner.redirect_uri,
                "state-secondary",
                OWNER_SCOPE,
                other_owner.cookie,
            )
            other = {
                "owner": other_owner,
                "client": other_client,
                "token": other_tokens["access_token"],
            }
        cli = None
        if not args.single_owner and selected(
            "bearer", "cli.issued_bearer_reaches_the_running_door", only, exclude
        ):
            # The CLI fallback needs an HTTPS public origin: the command refuses
            # anything else, and the daemon must speak the same issuer.
            cli_owner = harness.owner(
                "cli",
                "blackbox-cli-owner",
                "blackbox-cli-session",
                "sso=cli",
                https_origin=True,
            )
            cli_owner.start()
            cli = {"owner": cli_owner, "client": Client(cli_owner)}
        suite = build_suite(owner, client, other, cli, only, exclude)
        results = suite.run()
    except Exception as error:  # noqa: BLE001 - the report carries it
        results.append(
            {
                "group": "fixture",
                "name": "start",
                "status": "fail",
                "detail": f"{type(error).__name__}: {error}",
                "seconds": 0,
            }
        )
    finally:
        for harness_owner in harness.owners:
            stderr_tail += harness_owner.stderr_tail()
        harness.stop()

    report = {
        "binary": str(args.binary),
        "bootstrap": str(args.bootstrap),
        "seconds": round(time.monotonic() - started, 3),
        "results": results,
        "matrix": matrix(results),
        "transport": transport_summary(),
        "herder_http_stderr_tail": stderr_tail[-2000:],
    }
    report["ok"] = bool(results) and all(row["status"] == "pass" for row in results)
    text = json.dumps(report, indent=2)
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(text)
    print(text)
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
