#!/usr/bin/env python3
"""Create or remove an inactive, isolated fake-provider QA profile kit."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import uuid


CODEX = '''#!/usr/bin/python3
import json, os, sys
home = os.environ['CODEX_HOME']
for line in sys.stdin:
 r = json.loads(line)
 if 'id' not in r: continue
 m, p = r['method'], r.get('params', {})
 if m == 'initialize': v = {'codexHome': os.path.realpath(home)}
 elif m == 'model/list': v = {'data':[{'model':'fixture','supportedReasoningEfforts':[{'reasoningEffort':'low'}]}],'nextCursor':None}
 elif m == 'thread/start': v = {'thread':{'id':'fake-thread'}}
 elif m == 'thread/read': v = {'thread':{'id':'fake-thread','status':{'type':'idle'},'path':os.path.join(home,'sessions','fixture.jsonl'),'turns':[]}}
 elif m == 'turn/start': v = {'turn':{'id':'fake-turn'}}
 elif m == 'thread/items/list': v = {'data':[],'nextCursor':None,'backwardsCursor':None}
 else: v = {}
 print(json.dumps({'id':r['id'],'result':v}), flush=True)
'''

OPENCODE = '''import json, os, sys
harness = os.environ.get('AHAP_HARNESS', 'opencode')
for line in sys.stdin:
 r = json.loads(line); m = r['method']; p = r.get('params', {})
 if m == 'initialize': v = {'harness':harness,'capabilities':{'methods':['init','createSession','sendMessage','getSession','getSessionMessages','listSessions'],'deliveryModes':['start']}}
 elif m == 'init': v = None
 elif m == 'createSession': v = {'id':'sesABC','harness':harness}
 elif m == 'getSession': v = {'id':'sesABC','harness':harness,'status':'idle','cwd':os.getcwd()}
 elif m == 'listSessions': v = []
 elif m == 'sendMessage': v = {'ok':True,'admitted':True,'nativeInputMessageId':'msg_ABC','inputId':p.get('options',{}).get('inputId')}
 elif m == 'getSessionMessages': v = []
 else: raise ValueError(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
'''


def protected(path):
    path = Path(path)
    if not path.is_absolute() or '..' in path.parts or str(path).startswith('/tmp/') or path == Path('/tmp'):
        raise ValueError('path must be absolute and outside /tmp')
    for component in reversed((path, *path.parents)):
        s = component.lstat()
        if not stat.S_ISDIR(s.st_mode) or s.st_uid not in (0, os.getuid()) or s.st_mode & 0o022:
            raise ValueError('untrusted directory: ' + str(component))
    if path.resolve() != path:
        raise ValueError('noncanonical directory')
    return path


def write(path, data, mode=0o600):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    with os.fdopen(fd, 'w') as f:
        f.write(data)


def create(args):
    parent = protected(args.parent)
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.@-]{0,127}', args.principal):
        raise ValueError('invalid principal')
    root = Path(tempfile.mkdtemp(prefix='herder-qa-', dir=parent))
    home = root / 'herder-owner-home'
    workspace = root / 'workspace'
    codex_home = root / 'codex-home'
    for p in (home, workspace, codex_home):
        p.mkdir(mode=0o700)
    seed = json.loads(subprocess.run([args.bootstrap, str(home)], check=True, capture_output=True, text=True).stdout)
    for key in ('database', 'gate', 'profile_seed'):
        if Path(seed[key]).parent != home / 'authority':
            raise ValueError('bootstrap returned an unexpected path')
    fake = root / 'fake-codex'
    script = root / 'fake-opencode.py'
    write(fake, CODEX, 0o700)
    write(script, OPENCODE, 0o700)
    write(codex_home / 'config.toml', f'model = "fixture"\nmodel_provider = "fixture"\n[model_providers.fixture]\nname = "fixture"\nbase_url = "http://127.0.0.1:{args.codex_port}/v1"\nwire_api = "responses"\n')
    profiles = []
    for kind in ('codex', 'opencode'):
        owner = {'kind':kind, 'principal':args.principal, 'node':'local', 'instance':f'qa-{kind}-{uuid.uuid4().hex}', 'restrict_cwd':True, 'code_home':str(workspace), 'cwd':str(workspace)}
        if kind == 'codex':
            owner.update(executable=str(fake), ahap_script=str(fake), ahap_env={'AHAP_CODEX_BIN':str(fake), 'CODEX_HOME':str(codex_home), 'AHAP_CODEX_CWD':str(workspace), 'AGENT_HERDER_WORKLOAD_ISOLATION':'off'})
        else:
            owner.update(executable=os.path.realpath('/usr/bin/python3'), ahap_script=str(script), ahap_base_url=f'http://127.0.0.1:{args.opencode_port}')
        profile = home / 'authority' / f'{kind}.json'
        write(profile, json.dumps({'database':seed['database'], 'gate':seed['gate'], 'generation':seed['generation'], 'owner':owner}) + '\n')
        profiles.append(str(profile))
    manifest = root / 'cleanup.json'
    result = {'root':str(root), 'profiles':profiles, 'manifest':str(manifest)}
    write(manifest, json.dumps(result) + '\n')
    return result


def cleanup(args):
    if args.detached_proof != 'detached':
        raise ValueError('explicit detached proof must be detached')
    manifest = Path(args.manifest)
    root = protected(manifest.parent)
    if root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o777 != 0o700 or not root.name.startswith('herder-qa-') or manifest != root / 'cleanup.json' or manifest.is_symlink():
        raise ValueError('invalid manifest path')
    data = json.loads(manifest.read_text())
    profiles = [str(root / 'herder-owner-home' / 'authority' / name) for name in ('codex.json', 'opencode.json')]
    if data != {'root':str(root), 'profiles':profiles, 'manifest':str(manifest)}:
        raise ValueError('invalid cleanup manifest')
    for directory, dirs, files in os.walk(root, followlinks=False):
        for name in dirs + files:
            if (Path(directory) / name).is_symlink():
                raise ValueError('symlink in generated root')
    config = Path(args.active_config)
    if config.is_symlink() or not config.is_file():
        raise ValueError('active config must be an existing regular file')
    contents = config.read_text()
    try:
        contents += json.dumps(json.loads(contents), ensure_ascii=False)
    except json.JSONDecodeError:
        pass
    if str(root) in contents or root.name in contents or any(Path(p).name in contents for p in profiles):
        raise ValueError('kit appears in active node config')
    shutil.rmtree(root)
    return {'removed':str(root)}


def port(value):
    n = int(value)
    if not 1 <= n <= 65535:
        raise argparse.ArgumentTypeError('port out of range')
    return n


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    c = sub.add_parser('create')
    c.add_argument('--bootstrap', required=True)
    c.add_argument('--principal', required=True)
    c.add_argument('--parent', required=True)
    c.add_argument('--opencode-port', type=port, default=4095)
    c.add_argument('--codex-port', type=port, default=4096)
    d = sub.add_parser('cleanup')
    d.add_argument('--manifest', required=True)
    d.add_argument('--detached-proof', required=True)
    d.add_argument('--active-config', required=True)
    args = parser.parse_args()
    try:
        print(json.dumps(create(args) if args.command == 'create' else cleanup(args)))
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as e:
        print(str(e), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
