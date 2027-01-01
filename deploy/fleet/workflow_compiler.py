# Stage and verify the compiler shipped beside a Rust owner executable.
from __future__ import annotations
import hashlib
from pathlib import Path
import shutil
import sys
import tempfile


def inventory(directory: Path) -> dict[str, str]:
    if not directory.is_dir() or directory.is_symlink():
        raise ValueError("invalid workflow compiler directory")
    result = {}
    for entry in sorted(directory.rglob("*")):
        relative = entry.relative_to(directory).as_posix()
        if relative == "lib" and entry.is_dir() and not entry.is_symlink():
            continue
        if entry.is_symlink() or not entry.is_file():
            raise ValueError(f"invalid workflow compiler entry: {relative}")
        result[relative] = hashlib.sha256(entry.read_bytes()).hexdigest()
    required = {"lib/typescript.js", "lib/lib.es2020.d.ts", "LICENSE.txt", "ThirdPartyNoticeText.txt"}
    if not required <= result.keys():
        raise ValueError("incomplete workflow compiler")
    return result


def pack_compiler(source: Path, target: Path) -> None:
    """Copies what herder needs from an installed npm `typescript` into the release."""
    (target / "lib").mkdir(parents=True)
    for file in [source / "lib/typescript.js", *sorted((source / "lib").glob("lib.*.d.ts")),
                 source / "LICENSE.txt", source / "ThirdPartyNoticeText.txt"]:
        shutil.copyfile(file, target / file.relative_to(source))
    # Without its own package.json a parent folder's "type": "module" makes Node load the compiler as
    # an ES module that exports nothing, and no workflow compiles (01.01.2027: all schedules stopped).
    (target / "package.json").write_text('{"type":"commonjs"}\n')


def stage_compiler(source: Path, release: Path, expected: dict[str, str]) -> None:
    target = release / "typescript"
    if not target.exists():
        with tempfile.TemporaryDirectory(dir=release) as scratch:
            temporary = Path(scratch) / "typescript"
            shutil.copytree(source, temporary, symlinks=True)
            if inventory(temporary) != expected:
                raise ValueError("workflow compiler changed while staging")
            temporary.rename(target)
    check_compiler(release, expected)


def check_compiler(release: Path, expected: dict[str, str] | None) -> None:
    # Old candidates (including rollback targets) predate compiler packaging.
    if expected is not None and inventory(release / "typescript") != expected:
        raise ValueError("workflow compiler digest mismatch")


if __name__ == "__main__":
    pack_compiler(Path(sys.argv[1]), Path(sys.argv[2]))
