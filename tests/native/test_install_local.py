"""One-command native startup over fake release and local HTTP, never a real harness."""
import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import tempfile
import time
import unittest

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/'scripts'))
import release_channel as release


@unittest.skipUnless(sys.platform=='linux' and os.uname().machine=='x86_64','Linux package')
class LocalInstall(unittest.TestCase):
    def test_install_start_health_and_preserve_profile(self):
        # Put the disposable authority below the caller's real private HOME,
        # since actual bootstrap correctly rejects /tmp ancestors.
        with tempfile.TemporaryDirectory(prefix='herder-install-fixture-',dir=Path.home()) as tmp:
            root=Path(tmp)
            home=root/'install'; binary=root/'bin'; web=root/'web'; out=root/'out'
            for folder in (binary,web,out):folder.mkdir()
            (web/'index.html').write_text('fixture')
            (binary/'ahap-owner-bootstrap').write_text("""#!/usr/bin/env python3
import json,pathlib,sys
authority=pathlib.Path(sys.argv[1])/'authority';authority.mkdir()
for name in ('state.db','gate'): (authority/name).write_text('retained fixture')
seed={'database':str(authority/'state.db'),'gate':str(authority/'gate'),'generation':'fixture-generation','profile_seed':str(authority/'seed.json')}
(authority/'seed.json').write_text(json.dumps(seed))
print(json.dumps(seed))
""")
            (binary/'herder-http').write_text("""#!/usr/bin/env python3
import http.server,sys
args=sys.argv; addr=args[args.index('--listen')+1]
assert addr.startswith('127.0.0.1:')
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  if self.path!='/health':self.send_error(404);return
  self.send_response(200);self.end_headers();self.wfile.write(b'{"ok":true}')
server=http.server.HTTPServer(('127.0.0.1',int(addr.split(':')[1])),Handler)
print('herder-http: listening on '+addr,flush=True)
server.serve_forever()
""")
            fixture=root/'fixture-codex';fixture.write_text('#!/bin/sh\nexit 0\n');fixture.chmod(0o700)
            release.pack(binary,web,'dev-fixture','a'*40,out)
            target=root/'releases/download/dev';target.parent.mkdir(parents=True);target.symlink_to(out)
            sock=socket.socket();sock.bind(('127.0.0.1',0));port=sock.getsockname()[1];sock.close()
            env={**os.environ,'AGENT_HERDER_HOME':str(home),'AGENT_HERDER_RELEASES_URL':f'file://{root}/releases',
                 'AGENT_HERDER_LOCAL_PORT':str(port),'AGENT_HERDER_CODEX_EXECUTABLE':str(fixture)}
            cmd=['sh',str(ROOT/'scripts/install.sh'),'--channel','dev','--start-local']
            snapshots=[]
            for _ in range(2):
                proc=subprocess.Popen(cmd,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True)
                lines=[];deadline=time.monotonic()+15
                try:
                    while time.monotonic()<deadline:
                        if select.select([proc.stdout],[],[],.2)[0]:
                            line=proc.stdout.readline()
                            if not line:break
                            lines.append(line)
                            if 'Healthy local cabinet:' in line:break
                        if proc.poll() is not None:break
                    self.assertIn('Healthy local cabinet:', ''.join(lines))
                    auth=home/'local/herder-owner-home/authority'
                    snapshots.append({p.name:p.read_bytes() for p in auth.iterdir() if p.is_file()})
                    self.assertIn('profile.json',snapshots[-1])
                finally:
                    # Terminate only the command's owned process group.
                    proc.terminate()
                    try:proc.communicate(timeout=5)
                    except subprocess.TimeoutExpired:proc.kill();proc.communicate()
            self.assertEqual(snapshots[0],snapshots[1])
