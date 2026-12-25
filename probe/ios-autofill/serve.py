import http.server
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        host = self.headers.get("Host", "")
        b = f"""<!doctype html><meta name=viewport content="width=device-width"><title>{host}</title><h1>{host}</h1>
<form method=post><p><input name=username type=text autocomplete=username placeholder=user style="font-size:20px"><p><input name=password type=password autocomplete=current-password style="font-size:20px"><button>Sign in</button></form>""".encode()
        self.send_response(200); self.send_header("Content-Type", "text/html"); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
http.server.ThreadingHTTPServer(("127.0.0.1", 8099), H).serve_forever()
