#!/usr/bin/env python3
"""Start a new private, single-user native cabinet from the installed bundle."""
import fcntl
import json
import os
from pathlib import Path
import shutil
import shlex
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
import urllib.request
import uuid


def fail(message):
    raise RuntimeError(message)


def _resolved_executable(value):
    if not value:
        return None
    try:
        candidate = Path(value).resolve(strict=True)
    except (OSError, RuntimeError):
        return None
    if candidate.is_file() and os.access(candidate, os.X_OK):
        return candidate
    return None


def select_harness(environ, lookup, resolve):
    """Purely choose the requested provider; absence never blocks Herder core.

    ``AGENT_HERDER_HARNESS`` is an optional command name.  An explicit
    executable is useful for providers whose command is not on PATH.  The
    legacy Codex variable remains supported for existing local profiles.
    """
    requested = environ.get('AGENT_HERDER_HARNESS', '').strip()
    if requested == 'none':
        return 'none', None
    if not requested:
        explicit = environ.get('AGENT_HERDER_CODEX_EXECUTABLE')
        executable = resolve(explicit) if explicit else resolve(lookup('codex'))
        return ('codex', executable) if executable else ('none', None)
    explicit = environ.get('AGENT_HERDER_HARNESS_EXECUTABLE')
    if not explicit and requested == 'codex':
        explicit = environ.get('AGENT_HERDER_CODEX_EXECUTABLE')
    executable = resolve(explicit) if explicit else resolve(lookup(requested))
    return requested, executable


def harness_status(kind, executable):
    if kind == 'none':
        return 'No harness installed; Herder core, coordination, workflows and pages are ready.'
    if executable is None:
        return f'Harness {kind} is not installed; Herder core, coordination, workflows and pages are ready.'
    return f'Harness {kind} selected; Herder core, coordination, workflows and pages are ready.'


def local_profile_path(authority, kind, provider_profile_exists):
    """Keep configured profiles; add a provider profile beside a core profile."""
    if provider_profile_exists or kind != 'none':
        return authority / 'profile.json'
    return authority / 'core-profile.json'


def trusted_dir(path):
    if path.resolve() != path or not path.is_dir():
        fail(f"Not a canonical directory: {path}")
    for directory in (path, *path.parents):
        info = directory.stat()
        if info.st_uid not in (0, os.geteuid()):
            fail(f"Owner directory has an untrusted ancestor: {directory}")
        mode = stat.S_IMODE(info.st_mode)
        if not mode & 0o022:
            continue
        if info.st_uid == os.geteuid() and not mode & 0o002:
            # A user-private-group umask (Ubuntu default 0002) leaves the
            # user's own directories 775; tighten ours instead of refusing.
            os.chmod(directory, mode & ~0o020)
            print(f"Removed group write from {directory}.", flush=True)
            continue
        bits = ('g' if mode & 0o020 else '') + ('o' if mode & 0o002 else '')
        fail(f"Owner directory has an untrusted ancestor: {directory}; fix with: chmod {bits}-w {shlex.quote(str(directory))}")


def private_dir(path):
    path.mkdir(mode=0o700, exist_ok=True)
    trusted_dir(path)
    if path.stat().st_uid != os.geteuid() or stat.S_IMODE(path.stat().st_mode) != 0o700:
        fail(f"Expected owner-only directory (0700): {path}")
    return path


def private_json(path):
    if path.is_symlink() or not path.is_file() or path.stat().st_uid != os.geteuid() or path.stat().st_mode & 0o077:
        fail(f"Expected private owner file: {path}")
    return json.loads(path.read_text())


def write_profile(path, value, *, replace=False):
    fd, pending = tempfile.mkstemp(prefix='.profile-', dir=path.parent)
    try:
        with os.fdopen(fd, 'w') as stream:
            json.dump(value, stream)
            stream.flush()
            os.fsync(stream.fileno())
        if not replace and os.path.lexists(path):
            raise FileExistsError(path)
        os.replace(pending, path)
    finally:
        Path(pending).unlink(missing_ok=True)


def preserve_existing_core_profile(provider_profile, core_profile, expected, generation):
    if not os.path.lexists(provider_profile):
        return
    value = private_json(provider_profile)
    if not isinstance(value, dict):
        return
    owner = value.get('owner')
    if (
        value.get('local_cabinet') is not True
        or not isinstance(owner, dict)
        or owner.get('kind') != 'none'
        or any(value.get(key) != expected_value for key, expected_value in expected.items())
        or value.get('generation') != generation
    ):
        return
    if os.path.lexists(core_profile):
        if private_json(core_profile) != value:
            fail('Conflicting local core profiles exist; neither profile was changed.')
        provider_profile.unlink()
    else:
        os.replace(provider_profile, core_profile)


def setup(bundle, local):
    owner_home = private_dir(local / 'herder-owner-home')
    authority = owner_home / 'authority'
    provider_profile = authority / 'profile.json'
    core_profile = authority / 'core-profile.json'
    code_home = Path.home() / '.codex'
    workspace = private_dir(local / 'workspace')
    if not os.path.lexists(authority):
        # The authority belongs to Herder, not to a provider. Bootstrap it even
        # when no harness is installed; a provider is selected below only when
        # its executable is actually present.
        subprocess.run([str(bundle/'bin/ahap-owner-bootstrap'),str(owner_home)], check=True,
                       stdout=subprocess.DEVNULL)
    trusted_dir(authority)
    seed = private_json(authority / 'seed.json')
    expected = {'database':str(authority/'state.db'),'gate':str(authority/'gate')}
    if any(seed.get(key)!=value or not Path(value).is_file() or Path(value).is_symlink()
           for key,value in expected.items()) or not isinstance(seed.get('generation'),str) or not seed['generation']:
        fail("Incomplete owner authority. Its files were preserved; inspect before retrying.")
    selected = select_harness(os.environ, shutil.which, _resolved_executable)
    kind, executable = selected
    if kind != 'none':
        preserve_existing_core_profile(provider_profile, core_profile, expected, seed['generation'])
    profile = local_profile_path(authority, kind, os.path.lexists(provider_profile))
    # "none" is a core-only owner: it has the authority, coordination,
    # workflow store and web cabinet, but no provider adapter. /bin/false
    # is only a schema placeholder and is never launched as a harness. A
    # requested but broken provider gets the same non-fatal placeholder and is
    # reported as unavailable by the running cabinet.
    executable = executable or Path('/bin/false')
    if not os.path.lexists(profile):
        value = {**expected,'generation':seed['generation'],'local_cabinet':True,
                 'owner':{'kind':kind,'principal':f'local-{os.geteuid()}',
                          'node':socket.gethostname(),'instance':f'local-{uuid.uuid4().hex}',
                          'executable':str(executable),'code_home':str(code_home),
                           'cwd':str(workspace),'restrict_cwd':False,
                           'codex_metadata_inventory':True}}
        # One writer holds the install-start lock; create once, never replace.
        write_profile(profile, value)
    value = private_json(profile)
    if any(value.get(key)!=expected_value for key,expected_value in expected.items()) or value.get('generation')!=seed['generation']:
        fail("Existing local profile refers to a different authority; it was not changed.")
    owner = value.get('owner', {})
    old_code_home = str(local / 'codex-home')
    if (owner.get('code_home') == old_code_home and owner.get('restrict_cwd') is True
            and owner.get('codex_metadata_inventory') is not True):
        owner.update(code_home=str(code_home), restrict_cwd=False, codex_metadata_inventory=True)
        write_profile(profile, {**value, 'owner': owner}, replace=True)
    return profile, code_home


def run(home):
    if os.geteuid()==0:
        fail("Run --start-local as your normal user, not root.")
    os.umask(0o077)
    home=Path(home).absolute()
    trusted_dir(home)
    bundle=(home/'current').resolve(strict=True)
    if bundle.parent != home/'releases':
        fail("Installed release does not belong to this installation.")
    # The executed binaries: an older install left releases/ 775 as well.
    trusted_dir(bundle)
    local=private_dir(home/'local')
    with os.fdopen(os.open(local/'start.lock',os.O_WRONLY|os.O_CREAT|os.O_NOFOLLOW,0o600),'a') as lock:
        try:
            fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError:
            fail("The local cabinet is already running. No restart was attempted.")
        port=int(os.environ.get('AGENT_HERDER_LOCAL_PORT','18787'))
        if not 1024<=port<=65535:
            fail("Choose a local port between 1024 and 65535.")
        with socket.socket() as test:
            test.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
            test.bind(('127.0.0.1',port))
        workspace=private_dir(local/'workspace')
        configured=os.environ.get('AGENT_HERDER_LOCAL_OWNER_PROFILE')
        if configured:
            profile=Path(configured).absolute()
            private_json(profile)
            code_home=None  # The declared owner profile supplies its own settings.
        else:
            profile,code_home=setup(bundle,local)
        runtime={name:private_dir(local/name) for name in ('home','tmp','leases','autopilot')}
        env={key:os.environ[key] for key in ('PATH','LANG','LC_ALL','TERM') if key in os.environ}
        env.update(HOME=str(runtime['home']),TMPDIR=str(runtime['tmp']),
                   HERDER_LEASE_DIR=str(runtime['leases']),AGENT_HERDER_AUTOPILOT_STATE_DIR=str(runtime['autopilot']),
                   AGENT_HERDER_COORDINATION_DB=str(local/'coordination.db'),
                   AGENT_HERDER_OAUTH_STATE=str(local/'oauth.json'))
        if code_home is not None:
            env['CODEX_HOME']=str(code_home)
        for key in ('AGENT_HERDER_MESHD_SOCKET', 'AGENT_HERDER_MESHD_SERVICE_SOCKET',
                    'AGENT_HERDER_MESHD_ALLOWED_PEERS', 'AGENT_HERDER_MAIL_HOME',
                    'AGENT_HERDER_TYPESCRIPT_MODULE'):
            if key in os.environ:
                env[key] = os.environ[key]
        address=f'127.0.0.1:{port}'
        env['AGENT_HERDER_PUBLIC_URL'] = f'http://{address}'
        print("Single-user local mode only: local processes can act as the owner. Never expose this port.",flush=True)
        log=local/'herder-http.log'
        # Fresh private log: require this child's actual listening line as
        # well as the native health response; never trust an unrelated HTTP port.
        flags=os.O_WRONLY|os.O_CREAT|os.O_TRUNC|os.O_NOFOLLOW
        with os.fdopen(os.open(log,flags,0o600),'w') as stream:
            process=subprocess.Popen([str(bundle/'bin/herder-http'),'--trusted-owner-profile',str(profile),
                '--listen',address,'--web-root',str(bundle/'web-static')],env=env,stdout=stream,
                stderr=subprocess.STDOUT,start_new_session=True,cwd=workspace)
            def stop(signum,_frame):
                if process.poll() is None:
                    process.send_signal(signum)
            for signum in (signal.SIGINT,signal.SIGTERM):
                signal.signal(signum,stop)
            try:
                opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
                with log.open() as reader:
                    deadline=time.monotonic()+30
                    listening=False
                    tail=''
                    while time.monotonic()<deadline and process.poll() is None:
                        # Bound each read even if a failed startup is noisy.
                        chunk=tail+reader.read(65536)
                        listening |= f'herder-http: listening on {address}' in chunk
                        tail=chunk[-128:]
                        if listening:
                            try:
                                with opener.open(f'http://{address}/health',timeout=1) as response:
                                    if response.status==200 and json.load(response)=={'ok':True} and process.poll() is None:
                                        break
                            except (OSError,ValueError):
                                pass
                        time.sleep(.2)
                    else:
                        fail(f"Cabinet did not become healthy. See {log}; the authority was preserved.")
                print(f'Healthy local cabinet: http://{address}/',flush=True)
                owner = private_json(profile).get('owner', {})
                selected = None if owner.get('executable') == '/bin/false' else Path(owner.get('executable', ''))
                if code_home is not None and owner.get('kind') == 'codex' and selected is not None:
                    print(f'For first Codex sign-in: CODEX_HOME={shlex.quote(str(code_home))} codex login',flush=True)
                print(harness_status(owner.get('kind', 'none'), selected),flush=True)
                print('Keep this terminal open; Ctrl-C stops this cabinet. Updates never stop active sessions.',flush=True)
                return process.wait()
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill();process.wait()


if __name__=='__main__':
    try:
        sys.exit(run(sys.argv[1]))
    except (OSError,ValueError,RuntimeError,subprocess.CalledProcessError) as error:
        print(f'start-local: {error}',file=sys.stderr)
        sys.exit(1)
