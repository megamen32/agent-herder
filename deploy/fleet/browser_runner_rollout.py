"""Stage immutable sibling profiles; the HTTP drop-in selects all four at once."""
import hashlib
import json
import os
from pathlib import Path
import stat
import sys

import owner_list

KINDS = {'chatgpt-maha': 'chatgpt', 'chatgpt-pro100': 'chatgpt', 'chatgpt-maha-srv': 'chatgpt',
         'chatgpt-pro100-srv': 'chatgpt', 'deepseek-maha-srv': 'deepseek'}
NAMES = set(KINDS)
# The two runners that must always be launched; the aliases without -srv share their Chrome profiles
# and may be dropped from the launch (as may DeepSeek), after which a rollout covers only what is launched.
REQUIRED = {'chatgpt-maha-srv', 'chatgpt-pro100-srv'}


def select_profiles(explicit, active, paired, defaults):
    if explicit:
        return explicit
    return active if active is not None and not paired else defaults


def plan(docs, executable):
    seen, changes = set(), {}
    for path, data in docs.items():
        profile = json.loads(data)
        owner = profile['owner']
        name = owner['instance']
        if name not in NAMES:
            continue
        if name in seen or owner.get('kind') != KINDS[name]:
            raise ValueError(f'duplicate or invalid browser owner: {name}')
        seen.add(name)
        owner['executable'] = str(executable)
        changes[path] = json.dumps(profile, separators=(',', ':'), ensure_ascii=False).encode()
        if len(changes[path]) > 16384:
            raise ValueError(f'oversized profile: {name}')
    if not REQUIRED <= seen:
        raise ValueError(f'missing ChatGPT profiles: {sorted(REQUIRED - seen)}')
    return changes


def runner_options(parser):
    parser.add_argument('--chatgpt-runner', nargs=3, metavar=('PATH', 'OLD_SHA256', 'NEW_SHA256'))
    parser.add_argument('--expect-missing', action='append', choices=sorted(NAMES), default=[],
                        help='Allow this runner to be absent before promotion only (repeatable)')
    args = parser.parse_args()
    if args.expect_missing and not args.chatgpt_runner:
        parser.error('--expect-missing requires --chatgpt-runner')
    if args.chatgpt_runner and (args.same_revision_config or args.rollback or args.owner_profiles):
        parser.error('--chatgpt-runner derives profiles from the live HTTP release during promotion')
    return args


def verify(rows, expected, expect_missing=None):
    # None is strict post-start acceptance; staging passes an explicit allowance, possibly empty.
    allowed = set(expect_missing or ())
    if allowed - NAMES:
        raise ValueError(f'unknown ChatGPT runners: {sorted(allowed - NAMES)}')
    found = {}
    for name, pid, path, digest in rows:
        if name in found or expected.get(name) != (path, digest):
            raise ValueError(f'unexpected or duplicate runner: {name} pid={pid} {path} sha256={digest}')
        found[name] = {'pid': pid, 'sha256': digest, 'path': path}
    missing = sorted((REQUIRED | set(expected) & NAMES) - found.keys() - allowed)
    if missing:
        hint = '' if expect_missing is None else '; if expected, add ' + ' '.join(
            f'--expect-missing {name}' for name in missing)
        raise ValueError(f'missing ChatGPT children: {missing}{hint}')
    return found


def children(parent, digest):
    tasks = Path(f'/proc/{parent}/task')
    pids = set()
    for task in tasks.iterdir():
        try:
            pids.update((task / 'children').read_text().split())
        except FileNotFoundError:
            continue
    for pid in pids:
        proc = Path('/proc') / pid
        try:
            args = (proc / 'cmdline').read_bytes().split(b'\0')
            if b'--instance' not in args or args[1:2] != [b'--harness']:
                continue
            name = os.fsdecode(args[args.index(b'--instance') + 1])
            if KINDS.get(name) == os.fsdecode(args[2]):
                exe = proc / 'exe'
                observed = str(exe.readlink()), digest(exe)
                if (proc / 'stat').read_text().rsplit(')', 1)[1].split()[1] == str(parent):
                    yield name, int(pid), *observed
        except FileNotFoundError:
            continue


def trusted(path, private=False):
    if not path.is_absolute() or path.resolve(strict=True) != path:
        raise ValueError(f'noncanonical path: {path}')
    for component in (path, *path.parents):
        m = component.stat()
        if m.st_uid not in (0, os.geteuid()) or m.st_mode & 0o022:
            raise ValueError(f'untrusted owner or permissions: {component}')
    m = path.stat()
    if not stat.S_ISREG(m.st_mode):
        raise ValueError(f'not a regular file: {path}')
    if private:
        if (m.st_nlink != 1 or m.st_uid != os.geteuid() or m.st_mode & 0o077
                or path.parent.stat().st_mode & 0o077 or path.parent.stat().st_uid != os.geteuid()):
            raise ValueError(f'profile not private: {path}')
    elif path.name != 'herder_native_stdio' or not os.access(path, os.X_OK):
        raise ValueError(f'invalid runner: {path}')


def snapshot(path, data, write):
    if not os.path.lexists(path):
        write(path, data)
    trusted(path, private=True)
    if path.read_bytes() != data:
        raise ValueError(f'conflicting snapshot: {path}')


def stage(paths, runner, previous_hash, new_hash, backup, pid, digest, write, expect_missing=()):
    trusted(runner)
    if digest(runner) != new_hash:
        raise ValueError('candidate runner hash mismatch')
    if len(set(paths)) != len(paths):
        raise ValueError('duplicate profile paths')
    docs = {path: path.read_bytes() for path in paths}
    changes = plan(docs, runner)
    old = {}
    for path in changes:
        trusted(path, private=True)
        owner = json.loads(docs[path])['owner']
        old[owner['instance']] = (owner['executable'], previous_hash)
        executable = Path(owner['executable'])
        trusted(executable)
        if digest(executable) != previous_hash:
            raise ValueError(f'rollback runner changed: {executable}')
    live = verify(children(pid, digest), old, expect_missing)
    for name in sorted(set(old) - live.keys()):
        print(f'{name}: expected missing before promotion; required after restart', file=sys.stderr)
    selected = dict.fromkeys(paths)
    for path, data in changes.items():
        name = json.loads(data)['owner']['instance']
        # Keep private owner data inside its trusted tree, outside the shared release catalog.
        directory = path.parent / f'runner-backup-{backup.name}'
        directory.mkdir(mode=0o700, exist_ok=True)
        if (directory.resolve() != directory or directory.stat().st_uid != os.geteuid()
                or directory.stat().st_mode & 0o077):
            raise ValueError(f'untrusted backup directory: {directory}')
        snapshot(directory / f'{name}.json', docs[path], write)
        target = path.with_name(f'profile-{name}-{hashlib.sha256(data).hexdigest()}.json')
        snapshot(target, data, write)
        selected[path] = target
    if any(path.read_bytes() != data for path, data in docs.items()):
        raise ValueError('profile changed during staging')
    return [selected[p] or p for p in paths], {json.loads(data)['owner']['instance']: (str(runner), new_hash) for data in changes.values()}


def live_tokens(pid):
    return [os.fsdecode(item) for item in Path(f'/proc/{pid}/cmdline').read_bytes().split(b'\0') if item]


def prepare(args, launch, backup, pid, digest, write, tokens=None):
    """Plan a ChatGPT runner promotion over the EFFECTIVE profiles (arguments merged with the owner list).

    Returns (command-line profiles, expected runners, list change). The list change is (path, old bytes or
    None when absent, new bytes); it drops the promoted instances, so the list cannot bring the old runner back.
    """
    runner, old, new = args.chatgpt_runner
    tokens = live_tokens(pid) if tokens is None else tokens
    live = [tokens[i + 1] for i, v in enumerate(tokens[:-1]) if v == '--trusted-owner-profile']
    requested, _ = owner_list.list_path_for(owner_list.flag_value(tokens), getattr(args, 'owner_profile_list', None))
    if (launch['profiles'] != live or launch['process_config'] or args.port != launch['port']
            or args.public_origin not in (None, launch['public_origin'])
            or (str(args.auth_config) if args.auth_config else None) != launch['auth_config']
            or owner_list.flag_value(tokens) != launch['owner_list']):
        raise ValueError('live profile selection or HTTP settings differ from requested launch')
    current = owner_list.read_optional(Path(requested)) if requested else None
    listed = owner_list.parse_list(current) if current is not None else []
    instance_of = {}
    for path in dict.fromkeys(live + listed):
        trusted(Path(path), private=True)
        instance_of[path] = json.loads(Path(path).read_bytes())['owner']['instance']
    effective = owner_list.merge(live, listed, instance_of)
    selected, expected = stage(list(map(Path, effective)), Path(runner), old, new, backup, pid, digest,
                               write, args.expect_missing)
    targets = {instance_of[p]: str(n) for p, n in zip(effective, selected) if str(n) != p}
    remaining = owner_list.without_instances(listed, instance_of, set(targets))
    change = None
    if requested and (current is None or remaining != listed):
        change = (Path(requested), current, owner_list.render_list(remaining))
    return owner_list.compose_args(live, instance_of, targets), expected, change
