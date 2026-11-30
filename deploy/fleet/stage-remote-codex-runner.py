"""Stage content-addressed runner bytes next to the pinned predecessor over SSH."""
import hashlib
import os
from pathlib import Path
import sys
import tempfile


def stage(previous, old_digest, new_digest, payload):
    if hashlib.sha256(payload).hexdigest() != new_digest:
        raise ValueError("new remote runner digest mismatch")
    previous = Path(previous)
    if (previous.resolve(strict=True) != previous or previous.name != "runner.mjs"
            or previous.parent.name != "codex-" + old_digest
            or hashlib.sha256(previous.read_bytes()).hexdigest() != old_digest):
        raise ValueError("remote predecessor changed")
    parent = previous.parent.parent
    if parent.stat().st_uid != os.getuid() or parent.stat().st_mode & 0o022:
        raise ValueError("remote adapter directory is not protected")
    directory = parent / ("codex-" + new_digest)
    directory.mkdir(mode=0o700, exist_ok=True)
    if directory.resolve(strict=True) != directory or directory.stat().st_uid != os.getuid() or directory.stat().st_mode & 0o077:
        raise ValueError("untrusted remote runner directory")
    target = directory / "runner.mjs"
    if not target.exists():
        with tempfile.NamedTemporaryFile(dir=directory) as staged:
            staged.write(payload)
            staged.flush()
            os.fchmod(staged.fileno(), 0o400)
            os.fsync(staged.fileno())
            try:
                os.link(staged.name, target)
            except FileExistsError:
                pass
    if (target.resolve(strict=True) != target or target.stat().st_uid != os.getuid()
            or target.stat().st_mode & 0o222 or hashlib.sha256(target.read_bytes()).hexdigest() != new_digest):
        raise ValueError("installed remote runner differs from its pin")
    for path in (directory, parent):
        fd = os.open(path, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


if __name__ == "__main__":
    stage(*sys.argv[1:], sys.stdin.buffer.read())
