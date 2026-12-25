import http.server, ssl, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        host = self.headers.get("Host", "")
        b = f"""<!doctype html><meta name=viewport content="width=device-width"><title>{host}</title><h1>{host}</h1>
<form method=post action=/login><p><input name=username type=text autocomplete=username placeholder=user style="font-size:20px"><p><input name=password type=password autocomplete=current-password style="font-size:20px"><button>Sign in</button></form>""".encode()
        self.send_response(200); self.send_header("Content-Type", "text/html"); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
srv = http.server.ThreadingHTTPServer(("0.0.0.0", 443), H)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); ctx.load_cert_chain(sys.argv[1], sys.argv[2])
srv.socket = ctx.wrap_socket(srv.socket, server_side=True); srv.serve_forever()
