#!/usr/bin/env python3
"""Compare the running browser-chat runners with a built herder_native_stdio.

The ChatGPT adapter and its page scripts run in `herder_native_stdio` children of herder-http,
started from the executable the owner profiles name. A herder-http rollout does not replace
that executable, so a change under crates/herder/src/adapters/** reaches production only with
a runner rollout (`rollout-rust-http.py --chatgpt-runner PATH OLD_SHA256 NEW_SHA256`).

    python3 deploy/fleet/check-runners.py crates/herder/target/release/herder_native_stdio

Exit status 0: every running runner is that binary. 1: some run something else. 2: none found.
"""
import hashlib
import os
from pathlib import Path
import sys


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for block in iter(lambda: f.read(1 << 20), b''):
            h.update(block)
    return h.hexdigest()


def mismatches(running, wanted):
    """`running` maps an instance name to the sha256 of its executable."""
    return sorted(name for name, digest in running.items() if digest != wanted)


def runners():
    for proc in Path('/proc').iterdir():
        if not proc.name.isdigit():
            continue
        try:
            args = (proc / 'cmdline').read_bytes().split(b'\0')
            if b'--instance' not in args or args[1:3] != [b'--harness', b'chatgpt']:
                continue
            name = os.fsdecode(args[args.index(b'--instance') + 1])
            exe = proc / 'exe'
            yield name, str(exe.readlink()), sha256(exe)
        except (FileNotFoundError, PermissionError):
            continue


def main(argv):
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    wanted = sha256(argv[1])
    rows = list(runners())
    for name, path, digest in sorted(rows):
        print(f'{name}: {"current" if digest == wanted else "OLD"} {digest[:12]} {path}')
    if not rows:
        print('no running ChatGPT runner found', file=sys.stderr)
        return 2
    return 1 if mismatches({name: digest for name, _, digest in rows}, wanted) else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv))
