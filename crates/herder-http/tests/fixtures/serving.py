"""Exercise the built HTTP launcher. Set HX_HTTP_EVIDENCE to retain sanitized curl output."""
import base64
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import select
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import urllib.parse

binary, mode, directory = sys.argv[1:]
root = Path(directory)
os.umask(0o077)
profile = root / "owner.json"
profile.write_text(json.dumps({"database": str(root/"state.db"), "gate": str(root/"gate"),
    "generation": "generation", "owner": {"kind": "chatgpt", "principal": "test-owner",
    "node": "http-node", "instance": "fixture", "code_home": directory, "cwd": directory,
    "executable": str(root/"peer"), "ahap_script": str(root/"peer"),
    "ahap_env": {"AHAP_BROWSER_PAGE_ID": "fixture"}}}))
sensitive = ["private-fixture-cookie-marker"]
transcript = []
artifact = os.getenv("HX_HTTP_EVIDENCE")


def record(text):
    assert all(secret not in text for secret in sensitive), "secret in response or logs"
    transcript.append(text)


AUTH_TRACE = "herder-http auth_trace "


class Lines(list):
    """The child's stderr as it arrives: a line can come after the response it describes."""
    def __init__(self):
        super().__init__()
        self.arrived = threading.Condition()
    def add(self, line):
        with self.arrived:
            self.append(line)
            self.arrived.notify_all()
    def events(self):
        return [json.loads(line[len(AUTH_TRACE):]) for line in self if line.startswith(AUTH_TRACE)]
    def wait(self, done):
        with self.arrived:
            assert self.arrived.wait_for(lambda: done(self.events()), timeout=20), "authorization events did not arrive"


@contextlib.contextmanager
def launcher(config, extra=(), sso=False, stderr=None):
    args = [binary, "--listen", "127.0.0.1:0", "--trusted-owner-profile", str(profile), *extra]
    if config:
        path = root/"auth.json"
        path.write_text(json.dumps(config))
        args += ["--auth-config", str(path)]
    if os.getenv("HX_HTTP_WEB_ROOT"):
        args += ["--web-root", os.environ["HX_HTTP_WEB_ROOT"]]
    sso_server = None
    sso_thread = None
    environment = os.environ.copy()
    if sso:
        class SsoHandler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(self):
                if self.path != "/check":
                    self.send_response(404)
                    self.end_headers()
                    return
                self.send_response(204)
                self.send_header("X-GPTAdmin-User", "test-owner" if self.headers.get("Cookie") == "owner=fixture-private-sso" else "foreign")
                self.end_headers()

        sso_server = ThreadingHTTPServer(("127.0.0.1", 0), SsoHandler)
        sso_thread = threading.Thread(target=sso_server.serve_forever, daemon=True)
        sso_thread.start()
        environment["AGENT_HERDER_SSO_CHECK_URL"] = f"http://127.0.0.1:{sso_server.server_port}/check"
    with tempfile.TemporaryFile(mode="w+t") as child_stdout, tempfile.TemporaryFile(mode="w+t") as child_stderr, subprocess.Popen(args, stdout=child_stdout, stderr=subprocess.PIPE, text=True, env=environment) as child:
        line = ""
        preamble = []
        drain = None
        try:
            # Admission logs can precede the listener: skip them inside the same 20 s window.
            deadline = time.monotonic() + 20
            while "listening on " not in line:
                left = deadline - time.monotonic()
                assert left > 0 and select.select([child.stderr], [], [], left)[0], \
                    "startup timeout, stderr so far:\n" + "\n".join(preamble)
                line = child.stderr.readline().strip()
                if "listening on " not in line:
                    preamble.append(line)
                    assert line, "startup failed before listening, stderr so far:\n" + "\n".join(preamble)
            def drain_stderr():
                for chunk in child.stderr:
                    child_stderr.write(chunk)
                    if stderr is not None:
                        stderr.add(chunk.rstrip("\n"))
            drain = threading.Thread(target=drain_stderr)
            drain.start()
            yield "http://" + line.split("listening on ")[1]
        finally:
            child.terminate()
            child.wait(timeout=10)
            if drain is not None:
                drain.join(timeout=5)
            child_stdout.seek(0)
            child_stderr.seek(0)
            out, err = child_stdout.read(), child_stderr.read()
            if (root/"windows.json").exists():
                subprocess.run([root/"peer", "--timings"], input=err, text=True, check=True)
            record("\n".join([*preamble, line]) + "\n" + out + err)
    if sso_server is not None:
        sso_server.shutdown()
        sso_server.server_close()
        sso_thread.join(timeout=5)


def snapshot():
    with sqlite3.connect(f"file:{root}/state.db?mode=ro", uri=True) as db:
        return hashlib.sha256("\n".join(db.iterdump()).encode()).digest(), (root/"messages.json").read_bytes() if (root/"messages.json").exists() else b""


def curl(base, path, label, expected, headers=(), data=None, source=None):
    args = ["curl", "--silent", "--show-error", "--noproxy", "*", "--max-time", "25",
            "-D", str(root/"headers"), "-w", "\n%{http_code}", "-H", "@-"]
    if source:
        args += ["--interface", source]
    if data is not None:
        args += ["-H", "Content-Type: application/json", "--data-binary", json.dumps(data)]
    before = snapshot() if expected in (401, 403) else None
    record(f"{label}: curl {'POST' if data is not None else 'GET'} {base}{path}" +
           ("\nrequest body: " + json.dumps(data, separators=(",", ":")) if data is not None else ""))
    raw = subprocess.run(args + [base + path], input="\n".join([*headers,"Cookie: test=private-fixture-cookie-marker"]) + "\n", text=True,
                         check=True, capture_output=True).stdout
    body, status = raw.rsplit("\n", 1)
    record(f"HTTP {status}\n{body}")
    assert int(status) == expected, (label, status, body[:500])
    if before is not None:
        assert before == snapshot(), "denial changed the store"
        record("Store and adapter journal unchanged. SQL dump SHA256 "+before[0].hex())
        assert json.loads(body)["effect"] == "none"
    return json.loads(body) if body else None


def http_call(base, method, path, headers=(), body=b""):
    parsed = base.removeprefix("http://")
    host, _, port = parsed.partition(":")
    connection = http.client.HTTPConnection(host, int(port), timeout=25)
    try:
        connection.request(method, path, body=body, headers=dict(headers))
        response = connection.getresponse()
        if path == "/api/events/stream":
            response.close()
            return response.status, dict(response.getheaders()), b""
        return response.status, dict(response.getheaders()), response.read()
    finally:
        connection.close()


def tool(base, name, args, label=None, expected=200, headers=(), source=None, tool_error=False):
    meta = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "http-fixture", "version": "1"}}
    data = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"_meta": meta, "name": name, "arguments": args}}
    value = curl(base, "/mcp", label or name, expected, [*headers,
        "Accept: application/json, text/event-stream", "MCP-Protocol-Version: 2026-07-28",
        "Mcp-Method: tools/call", "Mcp-Name: "+name], data, source)
    if expected == 200:
        assert "result" in value and bool(value["result"].get("isError")) == tool_error, value
        return value["result"]["structuredContent"]


create = {"instance_ref": "fixture", "prompt": "first", "request_key": "http-create"}


def serving():
    for args in [[], ["--insecure-no-auth"]]:
        p = subprocess.run([binary, "--listen", "0.0.0.0:0", *args], capture_output=True, text=True)
        assert p.returncode != 0
        # With opt-in the address check succeeds and startup reaches profile loading.
        assert ("--trusted-owner-profile required" if args else "non-loopback mode none") in p.stderr
        record("non-loopback " + ("opt-in accepted; profile required" if args else "refused"))
    with launcher(None) as base:
        metadata = curl(base, "/.well-known/oauth-authorization-server", "oauth metadata", 200)
        assert metadata["authorization_endpoint"].endswith("/oauth/authorize")
        client = curl(base, "/oauth/register", "oauth register", 201, data={
            "client_name": "fixture", "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
            "token_endpoint_auth_method": "none",
        })
        assert client["token_endpoint_auth_method"] == "none"
        assert tool(base,"discover_nodes",{})["nodes"][0]["node_ref"]=="http-node"
        assert tool(base,"session_list",{})["sessions"] == []
        ref = tool(base, "session_create", create)["create"]["session_ref"]
        subprocess.run([root/"peer", "--exercise-http", base], input=json.dumps(ref), text=True, check=True)
        ctx = tool(base,"session_context",{"session_ref":ref})
        assert ctx["address"]["native_session_id"]=="http-session"
        tool(base, "deliver_message", {"session_ref":ref,"mode":"queue","message":"second","request_key":"http-send"})
        prefix = "/api/sessions/chatgpt/http-session/"
        sent = curl(base,prefix+"message","panel send",200,data={"message":"third","inputId":"panel-3","mode":"queue","humanRequested":True})
        assert sent["admitted"]
        assert curl(base,prefix+"message-status?inputId=panel-3","panel receipt",200)["admitted"]
        details = curl(base,prefix+"details?limit=2","panel readback",200)
        assert [m["text"] for m in details["messages"]]==["third","Fixture reply to third"]
        assert details["session"]["id"]=="http-session"
        if os.getenv("HX_HTTP_SCREENSHOT"):
            observed = subprocess.check_output(["node",str(Path(__file__).with_name("panel.cjs")),base,os.environ["HX_HTTP_SCREENSHOT"]])
            subprocess.run([root/"peer", "--check-browser"], input=observed, check=True)
        for action in ["resume","stop"]:
            tool(base,"session_"+action,{"session_ref":ref,"request_key":"http-"+action})

        native_before=(root/"messages.json").read_bytes()
        tool(base,"session_resume",{"session_ref":ref,"request_key":"held-resume"},"resume while held",tool_error=True)
        assert native_before==(root/"messages.json").read_bytes()


def forward():
    cfg={"mode":"forward-auth","header":"X-Owner-Email","identity":"owner@example.invalid","trusted_proxies":["127.0.0.1","::1/128"]}
    good=["X-Owner-Email: owner@example.invalid"]
    with launcher(cfg) as base:
        for label,code,headers,source in [
            ("trusted",200,good,None),("missing header",401,[],None),("foreign owner",403,["X-Owner-Email: other"],None),
            ("untrusted TCP peer",403,good+["X-Forwarded-For: 127.0.0.1"],"127.0.0.2")]:
            tool(base,"discover_nodes" if code==200 else "session_create",{} if code==200 else create,label,code,headers,source)
        curl(base,"/api/sessions","forward panel",200,good)
        curl(base,"/api/sessions","forward panel denied",401)
        tool(base,"session_create",create,"forward create",headers=good)
        if os.getenv("HX_HTTP_SCREENSHOT"):
            subprocess.run(["node",str(Path(__file__).with_name("panel.cjs")),base,
                str(Path(os.environ["HX_HTTP_SCREENSHOT"]).with_name("forward-session-list.png")),"forward"],check=True)


def oidc():
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa, utils
    def b64(data):
        return base64.urlsafe_b64encode(data).rstrip(b"=").decode()
    def number(n, length=None):
        return b64(n.to_bytes(length or ((n.bit_length()+7)//8), "big"))
    rsa_key=rsa.generate_private_key(public_exponent=65537,key_size=2048)
    ec_key=ec.generate_private_key(ec.SECP256R1())
    rsa_pub=rsa_key.public_key().public_numbers()
    ec_pub=ec_key.public_key().public_numbers()
    keys=[{"kty":"RSA","alg":"RS256","kid":"first","n":number(rsa_pub.n),"e":number(rsa_pub.e)}]
    class Idp(BaseHTTPRequestHandler):
        reads=0
        def log_message(self,*_): pass
        def do_GET(self):
            if self.path=="/.well-known/openid-configuration": obj={"issuer":issuer,"jwks_uri":issuer+"/keys"}
            elif self.path=="/keys":
                Idp.reads+=1
                obj={"keys":keys}
            else:
                self.send_error(503);return
            self.send_response(200);self.end_headers();self.wfile.write(json.dumps(obj).encode())
    http=ThreadingHTTPServer(("127.0.0.1",0),Idp)
    issuer=f"http://127.0.0.1:{http.server_port}"
    threading.Thread(target=http.serve_forever,daemon=True).start()
    cfg={"mode":"oidc","issuer":issuer,"audience":"herder-fixture","resource":"https://fixture.invalid/mcp",
         "subject":"owner-a","email":"owner@example.invalid","required_scope":"herder"}
    def token(kid="first", alg="RS256", bad=False, **changes):
        now=int(time.time())
        claims=dict(iss=issuer,sub="owner-a",email="owner@example.invalid",email_verified=True,
                    aud="herder-fixture",scope="herder read",exp=now+120,nbf=now-5)
        claims.update(changes)
        data=".".join(b64(json.dumps(obj).encode()) for obj in [{"alg":alg,"kid":kid},claims]).encode()
        if alg=="RS256": sig=rsa_key.sign(data,padding.PKCS1v15(),hashes.SHA256())
        else:
            r,s=utils.decode_dss_signature(ec_key.sign(data,ec.ECDSA(hashes.SHA256())))
            sig=r.to_bytes(32,"big")+s.to_bytes(32,"big")
        if bad:sig=bytes([sig[0]^1])+sig[1:]
        jwt=data.decode()+"."+b64(sig)
        sensitive.append(jwt)
        return ["Authorization: Bearer "+jwt]
    try:
        with launcher(cfg) as base:
            for path in ["/.well-known/oauth-protected-resource", "/.well-known/oauth-protected-resource/mcp"]:
                meta=curl(base,path,"metadata",200)
                assert meta=={"resource":cfg["resource"],"authorization_servers":[issuer],"scopes_supported":["herder"],"bearer_methods_supported":["header"]}
            for label,status,headers in [
                ("valid RS256",200,token()),("expired",401,token(exp=10)),("future nbf",401,token(nbf=int(time.time())+90)),
                ("wrong audience",401,token(aud="other")),("wrong issuer",401,token(iss="other")),("bad signature",401,token(bad=True)),("issuer array",401,token(iss=[issuer])),
                ("other owner",403,token(sub="owner-b")),("wrong email",403,token(email="other")),("scope",403,token(scope="read")),("missing",401,[])]:
                tool(base,"discover_nodes" if status==200 else "session_create",{} if status==200 else create,label,status,headers)
                if status==401:assert 'resource_metadata="https://fixture.invalid/.well-known/oauth-protected-resource/mcp"' in (root/"headers").read_text()
            ref=tool(base,"session_create",create,"owner A creates",headers=token())["create"]["session_ref"]
            tool(base,"session_context",{"session_ref":ref},"owner B reads A",403,token(sub="owner-b"))
            assert Idp.reads==1
            keys.append({"alg":"ES256","kty":"EC","crv":"P-256","kid":"second","x":number(ec_pub.x,32),"y":number(ec_pub.y,32)})
            tool(base,"discover_nodes",{},"rotated ES256",headers=token("second","ES256"))
            assert Idp.reads==2
            time.sleep(2.05)
            tool(base,"session_create",create,"unknown kid",401,token("missing"))
            assert Idp.reads==3
        with launcher(dict(cfg,jwks_ttl_seconds=1)) as base:
            tool(base,"discover_nodes",{},"warm TTL",headers=token())
            keys.pop(0)
            time.sleep(1.05)
            tool(base,"session_create",create,"removed key after TTL",401,token())
        with launcher(dict(cfg,issuer=issuer+"/unavailable")) as base:
            tool(base,"session_create",create,"discovery unavailable",401,token())
    finally:
        http.shutdown();http.server_close()


def oauth_lock():
    origin = "https://agent.bezrabotnyi.com"
    metadata_path = "/.well-known/oauth-protected-resource/mcp"
    register_headers = [("Content-Type", "application/json"), ("Accept", "application/json")]

    stderr, expected = Lines(), []
    host = (("Host", "agent.bezrabotnyi.com"),)
    owner_cookie = (("Cookie", "owner=fixture-private-sso"),)
    verifier = "fixture-private-pkce-verifier-" + "v" * 32
    code_challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")
    state = "fixture-private-oauth-state"
    redirect = ("https://client.example/callback?fixture-private-redirect=%2f+original"
                "&%69ss=fixture-stale-issuer&state=fixture-stale-state&code=fixture-stale-code")
    basic_secret = "fixture-private-basic-secret"
    unknown_bearer = "fixture-private-unknown-bearer"
    placeholder = "${FIXTURE_PRIVATE_TOKEN}"
    sensitive.extend([owner_cookie[0][1], verifier, code_challenge, state, redirect, basic_secret,
                      "fixture-stale-issuer", "fixture-stale-state", "fixture-stale-code",
                      unknown_bearer, placeholder, "fixture-private-client-name", "fixture-private-bad-json"])

    with launcher(None, ("--public-origin", origin), sso=True, stderr=stderr) as base:
        def request(method, path, headers=(), body=b""):
            return http_call(base, method, path, headers, body)

        def watch(headers, step, status, reason, client_id=None, route=None, fields=None):
            request_id = next((value for key, value in headers.items() if key.lower() == "x-herder-request-id"), None)
            expected.append({"request_id": request_id, "mode": "oauth", "step": step,
                             "route": route or f"/oauth/{step}", "status": status,
                             "reason": reason, **({"client_id": client_id} if client_id else {}),
                             **(fields or {})})

        for path in ("/.well-known/oauth-protected-resource", metadata_path):
            status, _, body = request("GET", path, (("Host", "agent.bezrabotnyi.com"),))
            assert status == 200 and json.loads(body)["resource"] == origin + "/mcp", (path, status, body)
            assert json.loads(body)["authorization_servers"] == [origin]
        status, _, body = request("GET", "/.well-known/oauth-authorization-server", host)
        assert status == 200
        discovery = json.loads(body)
        assert discovery["issuer"] == origin
        assert discovery["authorization_response_iss_parameter_supported"] is True

        mcp_headers = (("Host", "agent.bezrabotnyi.com"), ("Accept", "application/json, text/event-stream"),
                       ("Content-Type", "application/json"), ("MCP-Protocol-Version", "2026-07-28"),
                       ("Mcp-Method", "tools/list"))
        status, response_headers, _ = request("POST", "/mcp", mcp_headers + (("X-Herder-Request-Id", "injected-id"),),
                                              b'{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}')
        assert status == 401, status
        challenge = next((value for key, value in response_headers.items() if key.lower() == "www-authenticate"), None)
        assert challenge == f'Bearer resource_metadata="{origin}{metadata_path}"', response_headers
        assert "injected-id" not in response_headers.values()
        watch(response_headers, "mcp_entry", status, "missing_bearer", route="/mcp")

        initialize = b'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}'
        init_headers = host + (("Accept", "application/json, text/event-stream"),
                               ("Content-Type", "application/json"))
        status, headers, _ = request("POST", "/mcp", init_headers + (("Origin", "https://foreign.example"),), initialize)
        assert status == 403, status
        watch(headers, "mcp_entry", status, "host_or_origin_rejected", route="/mcp",
              fields={"host": "agent.bezrabotnyi.com", "agent": "none", "origin_host": "foreign.example"})
        sensitive.append("fixture-private-secret")
        bad_headers = (("Host", "127.0.0.1:18787"), ("User-Agent", "python-httpx/0.27"),
                       ("Origin", origin), ("Authorization", "Bearer fixture-private-secret"),
                       ("Accept", "application/json, text/event-stream"), ("Content-Type", "application/json"))
        status, headers, _ = request("POST", "/mcp", bad_headers, initialize)
        assert status == 403, status
        watch(headers, "mcp_entry", status, "host_or_origin_rejected", route="/mcp",
              fields={"host": "127.0.0.1:18787", "agent": "python-httpx/0.27"})
        multi_origin = (("Host", "agent.bezrabotnyi.com"), ("Origin", origin),
                        ("Origin", "https://foreign.example"))
        status, headers, _ = request("POST", "/mcp", multi_origin, initialize)
        assert status == 403, status
        watch(headers, "mcp_entry", status, "host_or_origin_rejected", route="/mcp",
              fields={"host": "agent.bezrabotnyi.com", "agent": "none",
                      "origin_host": "foreign.example"})

        for value, reason in [("Bearer", "malformed_authorization"), ("Bearer " + placeholder, "placeholder_credential"),
                              ("Bearer " + unknown_bearer, "bearer_rejected")]:
            status, headers, _ = request("POST", "/mcp", init_headers + (("Authorization", value),), initialize)
            assert status == 401, status
            watch(headers, "mcp_entry", status, reason, route="/mcp")

        def register(redirect):
            payload = json.dumps({"client_name": "fixture-private-client-name", "redirect_uris": [redirect],
                                  "token_endpoint_auth_method": "none",
                                  "grant_types": ["authorization_code", "refresh_token"],
                                  "response_types": ["code"], "application_type": "web"}).encode()
            status, headers, body = request("POST", "/oauth/register", register_headers, payload)
            data = json.loads(body) if body else {}
            reason = "client_registered" if status == 201 else "registration_rejected"
            watch(headers, "register", status, reason, data.get("client_id"))
            return status, data

        status, client = register(redirect)
        assert status == 201 and client["redirect_uris"] == [redirect], client
        status, loopback = register("http://127.0.0.1:43123/callback")
        assert status == 201 and loopback["redirect_uris"] == ["http://127.0.0.1:43123/callback"], loopback
        status, _ = register("javascript:alert(1)")
        assert status == 400, status
        status, headers, _ = request("POST", "/oauth/register", (("Content-Type", "text/plain"),), b"{}")
        assert status == 415, status
        watch(headers, "register", status, "invalid_request")
        status, headers, _ = request("POST", "/oauth/register", register_headers,
                                     b'{"redirect_uris":"fixture-private-bad-json"}')
        assert status == 400, status
        watch(headers, "register", status, "invalid_request")
        status, headers, _ = request("GET", "/oauth/authorize?state=" + state, host)
        assert status == 400, status
        watch(headers, "authorize", status, "invalid_request")
        status, headers, _ = request("POST", "/oauth/token", register_headers, b"{}")
        assert status == 415, status
        watch(headers, "token", status, "invalid_request")

        query = urllib.parse.urlencode({"client_id": client["client_id"],
                                        "redirect_uri": client["redirect_uris"][0],
                                        "response_type": "code", "code_challenge": code_challenge,
                                        "code_challenge_method": "S256", "resource": origin + "/mcp",
                                        "state": state, "scope": "agent-herder:owner"})
        status, headers, _ = request("GET", "/oauth/authorize?" + query, host)
        assert status == 303, status
        watch(headers, "authorize", status, "owner_sso_required", client["client_id"])
        status, headers, _ = request("GET", "/oauth/authorize?" + query,
                               (("Host", "agent.bezrabotnyi.com"), ("Cookie", "foreign=1")))
        assert status == 303, status
        watch(headers, "authorize", status, "owner_sso_identity_mismatch", client["client_id"])
        form = urllib.parse.urlencode({"transaction": "invalid", "client_id": client["client_id"],
                                       "redirect_uri": client["redirect_uris"][0],
                                       "state": state}).encode()
        form_headers = (("Content-Type", "application/x-www-form-urlencoded"),)
        status, headers, _ = request("POST", "/oauth/consent", form_headers, form)
        assert status == 401, status
        watch(headers, "consent", status, "owner_sso_required", client["client_id"])
        status, headers, _ = request("POST", "/oauth/consent", form_headers + (("Cookie", "foreign=1"),), form)
        assert status == 401, status
        watch(headers, "consent", status, "owner_sso_identity_mismatch", client["client_id"])
        token = {"grant_type": "authorization_code", "code": "fixture-private-invalid-code",
                 "redirect_uri": redirect, "code_verifier": verifier, "resource": origin + "/mcp"}
        sensitive.append(token["code"])
        unknown_client = "ahc_" + "u" * 43
        status, headers, _ = request("GET", "/oauth/authorize?" + query.replace(client["client_id"], unknown_client), host + owner_cookie)
        assert status == 400, status
        watch(headers, "authorize", status, "client_unknown", unknown_client)
        status, headers, _ = request("POST", "/oauth/token", form_headers,
                                     urllib.parse.urlencode({**token, "client_id": unknown_client}).encode())
        assert status == 400, status
        watch(headers, "token", status, "code_invalid", unknown_client)
        status, headers, _ = request("POST", "/oauth/token", form_headers,
                                     urllib.parse.urlencode({**token, "client_id": "fixture-private-client-name"}).encode())
        assert status == 400, status
        watch(headers, "token", status, "code_invalid")

        status, headers, body = request("GET", "/oauth/authorize?" + query, host + owner_cookie)
        assert status == 200, status
        watch(headers, "authorize", status, "authorization_started", client["client_id"])
        transaction = body.split(b'name="transaction" value="', 1)[1].split(b'"', 1)[0].decode()
        sensitive.append(transaction)
        form = urllib.parse.urlencode({"transaction": transaction, "client_id": client["client_id"],
                                       "redirect_uri": redirect, "state": state}).encode()
        status, headers, _ = request("POST", "/oauth/consent", form_headers + owner_cookie, form)
        assert status == 303, status
        watch(headers, "consent", status, "consent_granted", client["client_id"])
        location = next(value for key, value in headers.items() if key.lower() == "location")
        callback_query = urllib.parse.urlsplit(location).query
        callback = urllib.parse.parse_qs(callback_query)
        assert callback["iss"] == [discovery["issuer"]] and callback["state"] == [state]
        assert "fixture-private-redirect=%2f+original" in callback_query.split("&")
        assert len(callback["code"]) == 1 and callback["code"][0] != "fixture-stale-code"
        token["code"] = callback["code"][0]
        sensitive.append(token["code"])

        no_verifier = {key: value for key, value in token.items() if key != "code_verifier"}
        status, headers, _ = request("POST", "/oauth/token", form_headers,
                                     urllib.parse.urlencode({**no_verifier, "client_id": client["client_id"],
                                                             "client_secret": basic_secret}).encode())
        assert status == 400, status
        watch(headers, "token", status, "pkce_failed", client["client_id"])

        basic = base64.b64encode(f'{client["client_id"]}:{basic_secret}'.encode()).decode()
        sensitive.append(basic)
        status, headers, body = request("POST", "/oauth/token", form_headers + (("Authorization", "Basic " + basic),),
                                        urllib.parse.urlencode(token).encode())
        assert status == 200, status
        watch(headers, "token", status, "token_issued", client["client_id"])
        tokens = json.loads(body)
        sensitive.extend([tokens["access_token"], tokens["refresh_token"]])
        status, headers, _ = request("POST", "/mcp", init_headers + (("Authorization", "Bearer " + tokens["access_token"]),), initialize)
        assert status == 200, status
        watch(headers, "mcp_entry", status, "auth_accepted", client["client_id"], route="/mcp")

        refresh = urllib.parse.urlencode({"grant_type": "refresh_token", "client_id": client["client_id"],
                                          "refresh_token": tokens["refresh_token"], "client_secret": basic_secret}).encode()
        status, headers, body = request("POST", "/oauth/token", form_headers, refresh)
        assert status == 200, status
        watch(headers, "token", status, "token_issued", client["client_id"])
        rotated = json.loads(body)
        sensitive.extend([rotated["access_token"], rotated["refresh_token"]])
        revoke = urllib.parse.urlencode({"token": rotated["refresh_token"], "client_id": client["client_id"]}).encode()
        status, headers, _ = request("POST", "/oauth/revoke", form_headers, revoke)
        assert status == 200, status
        watch(headers, "revoke", status, "token_revoked", client["client_id"])

        with launcher(None) as unlocked:
            for path in ("/api/events", "/api/events/stream", "/api/sessions", "/api/fleet/chats", "/api/sessions/chatgpt/http-session/details", "/api/sessions/chatgpt/http-session/message-status?inputId=test"):
                assert request("GET", path, host)[0] == 401, path
            assert request("POST", "/api/sessions/chatgpt/http-session/message", host)[0] == 401
            for path in ("/api/models", "/api/fleet/hosts"):
                unlocked_status, _, unlocked_body = http_call(unlocked, "GET", path)
                locked_status, _, locked_body = request("GET", path, (("Host", "agent.bezrabotnyi.com"),))
                assert locked_status == unlocked_status and locked_status != 401, (path, locked_status, unlocked_status)
        stderr.wait(lambda events: len(events) >= len(expected))

        sensitive.extend(hashlib.sha256(secret.encode()).hexdigest() for secret in list(sensitive))

    events = stderr.events()
    ids = {event["request_id"] for event in expected}
    assert None not in ids and len(ids) == len(expected), "missing or reused server request ID"
    assert events == expected, "authorization events differ from observed HTTP responses"


def https_origin():
    # An HTTPS public origin turns the built-in OAuth door on only when no --auth-config is supplied.
    host=["Host: herder.example.test"]
    extra=["--public-origin","https://herder.example.test"]
    standard={"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}
    wire=[*host,"Accept: application/json, text/event-stream"]
    with launcher(None, extra) as base:
        curl(base,"/.well-known/oauth-protected-resource/mcp","https origin publishes oauth metadata",200,host)
        curl(base,"/mcp","https origin challenges a tokenless client",401,wire,standard)
    stderr = Lines()
    with launcher({"mode":"none"}, extra, stderr=stderr) as base:
        curl(base,"/.well-known/oauth-protected-resource/mcp","explicit mode none publishes no oauth metadata",404,host)
        status, headers, body = http_call(base, "POST", "/mcp", (
            ("Host", "herder.example.test"), ("Accept", "application/json, text/event-stream"),
            ("Content-Type", "application/json")), json.dumps(standard).encode())
        assert status == 200 and json.loads(body)["result"]["protocolVersion"] == "2025-06-18"
        request_id = next(value for key, value in headers.items() if key.lower() == "x-herder-request-id")
        assert tool(base,"discover_nodes",{},headers=host)["nodes"][0]["node_ref"]=="http-node"
        stderr.wait(lambda events: any(event["request_id"] == request_id for event in events))
    events = stderr.events()
    assert [event for event in events if event["request_id"] == request_id] == [{
        "request_id": request_id, "mode": "none", "step": "mcp_entry", "route": "/mcp",
        "status": 200, "reason": "auth_not_required",
    }]


def qdrant_readiness():
    requests = []
    class Qdrant(BaseHTTPRequestHandler):
        def log_message(self, *_): pass
        def do_GET(self):
            requests.append((self.path, self.headers.get("Authorization")))
            self.send_response(200 if requests[-1][1] == "Bearer synthetic-private-credential" else 401)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"result":{"config":{"params":{"vectors":{"size":1024,"distance":"Cosine"}}}},"status":"ok"}')
    server = ThreadingHTTPServer(("127.0.0.1",0), Qdrant)
    thread = threading.Thread(target=server.serve_forever,daemon=True); thread.start()
    token = root / "qdrant-token"; token.write_text("synthetic-private-credential")
    os.environ["AGENT_HERDER_QDRANT_URL"] = f"http://127.0.0.1:{server.server_port}"
    os.environ["AGENT_HERDER_QDRANT_TOKEN_FILE"] = str(token)
    try:
        with launcher(None, sso=True) as base:
            status, _, _ = http_call(base, "GET", "/api/rag/qdrant-ready")
            assert status == 401 and not requests
            owner = (("Cookie", "owner=fixture-private-sso"),)
            status, _, body = http_call(base, "GET", "/api/rag/qdrant-ready", owner)
            assert status == 200 and json.loads(body)["ready"] is True, (status,body)
            token.write_text("synthetic-wrong-credential")
            status, _, body = http_call(base, "GET", "/api/rag/qdrant-ready", owner)
            assert status == 503 and json.loads(body)["ready"] is False, (status,body)
            assert b"synthetic" not in body
        assert requests == [("/collections/agent_herder_sessions_v1_qwen1024_v1", "Bearer synthetic-private-credential"), ("/collections/agent_herder_sessions_v1_qwen1024_v1", "Bearer synthetic-wrong-credential")], requests
    finally:
        server.shutdown(); server.server_close(); thread.join()

def qdrant_real():
    with launcher(None, sso=True) as base:
        owner = (("Cookie", "owner=fixture-private-sso"),)
        status, _, body = http_call(base, "GET", "/api/rag/qdrant-ready", owner)
        assert status == 200 and json.loads(body)["ready"] is True, (status,body)

def plain_pages():
    # Exercise the deployed HTTP door, rather than just comparing route tables.
    web = root / "web"
    assets = web / "assets"
    assets.mkdir(parents=True)
    shell = b'<html><body>synthetic cabinet shell</body></html>'
    asset = b'console.log("synthetic asset")'
    (web / "index.html").write_bytes(shell)
    (assets / "fixture.js").write_bytes(asset)
    pages = (
        "/", "/unfinished", "/questions", "/workflows", "/jobs", "/search",
        "/machines", "/disks", "/statistics", "/limits", "/logs", "/projects",
        "/skills", "/settings", "/harnesses", "/hooks", "/autopilot",
        "/autocontinue", "/launch-policy", "/resources",
        "/?page=questions&session=fixture&question=fixture",
        "/harnesses?h=fixture",
    )
    with launcher(None, extra=("--web-root", str(web))) as base:
        for path in pages:
            status, _, body = http_call(base, "GET", path)
            assert (status, body) == (200, shell), (path, status, body)
        assert http_call(base, "GET", "/assets/fixture.js")[::2] == (200, asset)
        for path in ("/not-a-cabinet-page", "/api/not-a-cabinet-page"):
            status, _, body = http_call(base, "GET", path)
            assert status == 404 and body != shell, (path, status, body)
        status, _, body = http_call(base, "GET", "/api/sessions")
        assert status == 200 and isinstance(json.loads(body), dict), (status, body)
        assert tool(base, "discover_nodes", {})["nodes"][0]["node_ref"] == "http-node"


def stalled_stream():
    web = root / "web"
    web.mkdir()
    with (web / "index.html").open("wb") as f:
        f.truncate(64 * 1024 * 1024)  # sparse, larger than both TCP buffers
    args = [binary, "--listen", "127.0.0.1:0", "--trusted-owner-profile", str(profile), "--web-root", str(web)]
    with subprocess.Popen(args, stderr=subprocess.PIPE, text=True) as child:
        try:
            assert select.select([child.stderr], [], [], 20)[0], "startup timeout"
            addr = child.stderr.readline().strip().split("listening on ")[1]
            with socket.socket() as client:
                client.settimeout(5)
                client.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
                client.connect(("127.0.0.1", int(addr.split(":")[1])))
                client.sendall(f"GET /index.html HTTP/1.1\r\nHost: {addr}\r\n\r\n".encode())
                assert client.makefile("rb").readline().startswith(b"HTTP/1.1 200")
                child.send_signal(signal.SIGINT)
                _, log = child.communicate(timeout=28)
                assert child.returncode == 0 and "HTTP deadline" in log and "response_bodies=1" in log, log
                assert "hard deadline" not in log, log
                record(log)
        finally:
            if child.poll() is None:
                child.kill()

{"plain-pages":plain_pages,"drain":stalled_stream,"none":serving,"forward-auth":forward,"oidc":oidc,"oauth-lock":oauth_lock,"https-origin":https_origin,"qdrant-readiness":qdrant_readiness,"qdrant-real":qdrant_real}[mode]()

record("Checked response bodies and launcher stdout/stderr for fixture tokens and secret marker.")
if artifact:
    (Path(artifact)/(mode+".txt")).write_text("\n".join(filter(None,transcript))+"\n")
