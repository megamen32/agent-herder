#!/usr/bin/env python3
"""Stage an immutable Rust Agent Herder HTTP/MCP runtime candidate."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import shutil


def digest(path: Path) -> str:
    hasher = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def build_candidate(binary: Path, catalog: Path, source_sha: str, port: int) -> dict[str, object]:
    binary = binary.expanduser().resolve(strict=True)
    if not binary.is_file() or not binary.stat().st_mode & 0o111:
        raise ValueError("rust runtime binary must be executable")
    if len(source_sha) != 40 or any(c not in "0123456789abcdef" for c in source_sha):
        raise ValueError("source SHA must be a full lowercase git SHA")
    if not 1 <= port <= 65535:
        raise ValueError("invalid listener port")

    candidate = catalog.expanduser().resolve() / "releases" / source_sha
    candidate.mkdir(parents=True, exist_ok=True)
    staged = candidate / "herder-http"
    binary_sha256 = digest(binary)
    if staged.exists() and digest(staged) != binary_sha256:
        raise ValueError("candidate already contains different Rust runtime bytes")
    if not staged.exists():
        shutil.copyfile(binary, staged)
        staged.chmod(0o500)
    manifest = {
        "version": 1,
        "runtime": "rust-http",
        "catalog": "flat",
        "source_sha": source_sha,
        "binary": str(staged),
        "binary_sha256": binary_sha256,
        "port": port,
    }
    manifest_path = candidate / "rust-runtime.json"
    if manifest_path.exists() and json.loads(manifest_path.read_text()) != manifest:
        raise ValueError("candidate manifest already contains different identity")
    manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--catalog", type=Path, required=True)
    parser.add_argument("--source-sha", required=True)
    parser.add_argument("--port", type=int, default=18787)
    args = parser.parse_args()
    print(json.dumps(build_candidate(args.binary, args.catalog, args.source_sha, args.port), sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
