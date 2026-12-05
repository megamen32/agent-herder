"""Exercise the built HTTP launcher. Set HX_HTTP_EVIDENCE to retain sanitized curl output."""
import base64
import contextlib
import hashlib
import json
import os
from pathlib import Path
import select
import sqlite3
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

binary, mode, directory = sys.argv[1:]
root = Path(directory)
os.umask(0o077)
profile = root / "owner.json"
profile.write_text(json.dumps({"database": str(root/"state.db"), "gate": str(root/"gate"),
    "generation": "generation", "owner": {"kind": "chatgpt", "principal": "test-owner",
    "node": "http-node", "instance": "fixture", "code_home": directory, "cwd": directory,
    "executable": str(Path("/usr/bin/python3").resolve()), "ahap_script": str(root/"adapter.py"),
    "ahap_env": {"AHAP_BROWSER_PAGE_ID": "fixture"}}}))
sensitive = ["private-fixture-cookie-marker"]
transcript = []
artifact = os.getenv("HX_HTTP_EVIDENCE")


def record(text):
    assert all(secret not in text for secret in sensitive), "secret in response or logs"
    transcript.append(text)


@contextlib.contextmanager
def launcher(config, extra=()):
    args = [binary, "--listen", "127.0.0.1:0", "--trusted-owner-profile", str(profile), *extra]
    if config:
        path = root/"auth.json"
        path.write_text(json.dumps(config))
        args += ["--auth-config", str(path)]
    if os.getenv("HX_HTTP_WEB_ROOT"):
        args += ["--web-root", os.environ["HX_HTTP_WEB_ROOT"]]
    with subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
        try:
            assert select.select([child.stderr], [], [], 20)[0], "startup timeout"
            line = child.stderr.readline().strip()
            assert "listening on " in line, line
            yield "http://" + line.split("listening on ")[1]
        finally:
            child.terminate()
            out, err = child.communicate(timeout=10)
            record(out + err)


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


create = {"action": "create", "instance_ref": "fixture", "prompt": "first", "request_key": "http-create"}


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
        assert tool(base,"discover",{"action":"nodes"})["nodes"][0]["node_ref"]=="http-node"
        assert tool(base,"sessions",{"action":"list"})["sessions"] == []
        ref = tool(base, "create", create)["create"]["session_ref"]
        ctx = tool(base,"session",{"action":"context","session_ref":ref})
        assert ctx["address"]["native_session_id"]=="http-session"
        tool(base, "deliver", {"action":"session","session_ref":ref,"mode":"queue","message":"second","request_key":"http-send"})
        rows = curl(base,"/api/sessions?quick=1&status=idle&limit=1","panel list",200)
        assert rows["total"] == 1 and rows["sessions"][0]["title"]=="HTTP fixture session"
        prefix = "/api/sessions/chatgpt/http-session/"
        sent = curl(base,prefix+"message","panel send",200,data={"message":"third","inputId":"panel-3","mode":"queue","humanRequested":True})
        assert sent["admitted"]
        assert curl(base,prefix+"message-status?inputId=panel-3","panel receipt",200)["admitted"]
        details = curl(base,prefix+"details?limit=2","panel readback",200)
        assert [m["text"] for m in details["messages"]]==["third","Fixture reply to third"]
        assert details["session"]["id"]=="http-session"
        if os.getenv("HX_HTTP_SCREENSHOT"):
            subprocess.run(["node",str(Path(__file__).with_name("panel.cjs")),base,os.environ["HX_HTTP_SCREENSHOT"]],check=True)
        for action in ["resume","stop"]:
            tool(base,action,{"action":action,"session_ref":ref,"request_key":"http-"+action})

        native_before=(root/"messages.json").read_bytes()
        tool(base,"resume",{"action":"resume","session_ref":ref,"request_key":"held-resume"},"resume while held",tool_error=True)
        assert native_before==(root/"messages.json").read_bytes()


def forward():
    cfg={"mode":"forward-auth","header":"X-Owner-Email","identity":"owner@example.invalid","trusted_proxies":["127.0.0.1","::1/128"]}
    good=["X-Owner-Email: owner@example.invalid"]
    with launcher(cfg) as base:
        for label,code,headers,source in [
            ("trusted",200,good,None),("missing header",401,[],None),("foreign owner",403,["X-Owner-Email: other"],None),
            ("untrusted TCP peer",403,good+["X-Forwarded-For: 127.0.0.1"],"127.0.0.2")]:
            tool(base,"discover" if code==200 else "create",{"action":"nodes"} if code==200 else create,label,code,headers,source)
        curl(base,"/api/sessions","forward panel",200,good)
        curl(base,"/api/sessions","forward panel denied",401)
        tool(base,"create",create,"forward create",headers=good)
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
                tool(base,"discover" if status==200 else "create",{"action":"nodes"} if status==200 else create,label,status,headers)
                if status==401:assert 'resource_metadata="https://fixture.invalid/.well-known/oauth-protected-resource/mcp"' in (root/"headers").read_text()
            ref=tool(base,"create",create,"owner A creates",headers=token())["create"]["session_ref"]
            tool(base,"session",{"action":"context","session_ref":ref},"owner B reads A",403,token(sub="owner-b"))
            assert Idp.reads==1
            keys.append({"alg":"ES256","kty":"EC","crv":"P-256","kid":"second","x":number(ec_pub.x,32),"y":number(ec_pub.y,32)})
            tool(base,"discover",{"action":"nodes"},"rotated ES256",headers=token("second","ES256"))
            assert Idp.reads==2
            time.sleep(2.05)
            tool(base,"create",create,"unknown kid",401,token("missing"))
            assert Idp.reads==3
        with launcher(dict(cfg,jwks_ttl_seconds=1)) as base:
            tool(base,"discover",{"action":"nodes"},"warm TTL",headers=token())
            keys.pop(0)
            time.sleep(1.05)
            tool(base,"create",create,"removed key after TTL",401,token())
        with launcher(dict(cfg,issuer=issuer+"/unavailable")) as base:
            tool(base,"create",create,"discovery unavailable",401,token())
    finally:
        http.shutdown();http.server_close()


def https_origin():
    # An HTTPS public origin turns the built-in OAuth door on only when no --auth-config is supplied.
    host=["Host: herder.example.test"]
    extra=["--public-origin","https://herder.example.test"]
    standard={"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}
    wire=[*host,"Accept: application/json, text/event-stream"]
    with launcher(None, extra) as base:
        curl(base,"/.well-known/oauth-protected-resource/mcp","https origin publishes oauth metadata",200,host)
        curl(base,"/mcp","https origin challenges a tokenless client",401,wire,standard)
    with launcher({"mode":"none"}, extra) as base:
        curl(base,"/.well-known/oauth-protected-resource/mcp","explicit mode none publishes no oauth metadata",404,host)
        assert curl(base,"/mcp","explicit mode none answers a standard initialize",200,wire,standard)["result"]["protocolVersion"]=="2025-06-18"
        assert tool(base,"discover",{"action":"nodes"},headers=host)["nodes"][0]["node_ref"]=="http-node"


{"none":serving,"forward-auth":forward,"oidc":oidc,"https-origin":https_origin}[mode]()
record("Checked response bodies and launcher stdout/stderr for fixture tokens and secret marker.")
if artifact:
    (Path(artifact)/(mode+".txt")).write_text("\n".join(filter(None,transcript))+"\n")
