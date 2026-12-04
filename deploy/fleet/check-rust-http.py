#!/usr/bin/env python3
"""Validate the immutable Rust runtime candidate before promote."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path


def digest(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def check_candidate(release: Path) -> dict[str, object]:
    manifest_path = release / "rust-runtime.json"
    manifest = json.loads(manifest_path.read_text())
    binary = Path(manifest["binary"])
    if binary != (release / "herder-http").resolve():
        raise ValueError("rust candidate binary path mismatch")
    if digest(binary) != manifest["binary_sha256"]:
        raise ValueError("rust candidate binary digest mismatch")
    if manifest["runtime"] != "rust-http":
        raise ValueError("unexpected candidate runtime")
    if not isinstance(manifest["source_sha"], str) or len(manifest["source_sha"]) != 40:
        raise ValueError("invalid candidate source SHA")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("release", type=Path)
    args = parser.parse_args()
    print(json.dumps(check_candidate(args.release.resolve(strict=True)), sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
