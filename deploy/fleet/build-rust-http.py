#!/usr/bin/env python3
"""Stage an immutable Rust Agent Herder HTTP/MCP runtime candidate."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import os
import runpy
import shutil
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import http_process_pair as pair
import workflow_compiler
CHECK = runpy.run_path(str(Path(__file__).with_name("check-rust-http.py")))


def digest(path: Path) -> str:
    hasher = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def build_candidate(binary: Path, catalog: Path, source_sha: str, port: int, *,
                    process_worker: Path | None = None, process_config: Path | None = None,
                    process_source_sha: str | None = None,
                    owner_profiles: list[Path] | None = None) -> dict[str, object]:
    binary = binary.expanduser().resolve(strict=True)
    if not binary.is_file() or not binary.stat().st_mode & 0o111:
        raise ValueError("rust runtime binary must be executable")
    if len(source_sha) != 40 or any(c not in "0123456789abcdef" for c in source_sha):
        raise ValueError("source SHA must be a full lowercase git SHA")
    if not 1 <= port <= 65535:
        raise ValueError("invalid listener port")

    candidate = catalog.expanduser().resolve() / "releases" / source_sha
    pair.require(candidate.resolve() == candidate, "noncanonical_release")
    staged = candidate / "herder-http"
    binary_sha256 = digest(binary)
    manifest = {
        "version": 1,
        "runtime": "rust-http",
        "catalog": "flat",
        "source_sha": source_sha,
        "binary": str(staged),
        "binary_sha256": binary_sha256,
        "port": port,
    }
    compiler = binary.parent / "typescript"
    if compiler.exists():
        manifest["workflow_compiler"] = workflow_compiler.inventory(compiler)
    optional = (process_worker, process_config, process_source_sha)
    prepared = None
    if any(value is not None for value in optional) or owner_profiles:
        pair.require(all(value is not None for value in optional) and bool(owner_profiles), "complete_pair_required")
        pair.require(process_source_sha == source_sha, "source_revision_mismatch")
        worker = process_worker.expanduser().resolve(strict=True)
        config_path = str(process_config.expanduser().resolve(strict=True))
        config_observed = CHECK["observe_path"](config_path, document=True)
        pair.private_object(config_path, {config_path: config_observed}, os.geteuid(), "file")
        config = config_observed["json"]
        profiles, observations = CHECK["observe_config"](config, [str(p.expanduser().absolute()) for p in owner_profiles])
        pair.require(config["worker"] == str(worker), "input_worker_mismatch")
        worker_observed = CHECK["observe_path"](str(worker))
        observations[str(worker)] = worker_observed
        pair.pinned_file(str(worker), worker_observed.get("sha256"), observations, os.geteuid(), executable=True)
        pair.validate_config(config, profiles, observations, os.geteuid(), str(candidate))
        selected = dict(config, worker=str(candidate / "herder_process_worker"))
        config_bytes = (json.dumps(selected, indent=2, sort_keys=True) + "\n").encode()
        runtime = {"version": 1, "source_sha": process_source_sha, "worker": selected["worker"],
                   "worker_sha256": worker_observed["sha256"], "config": str(candidate / "process-config.json"),
                   "config_sha256": hashlib.sha256(config_bytes).hexdigest(),
                   "owner_profiles": [p["binding"] for p in profiles],
                   "root_identities": pair.captured_roots(config, observations, os.geteuid())}
        manifest["process_runtime"] = runtime
        prepared = worker, config_bytes
    manifest_path = candidate / "rust-runtime.json"
    if manifest_path.exists():
        there = json.loads(manifest_path.read_text())
        if not pair.same_manifest(there, manifest):
            raise ValueError("candidate manifest already contains different identity")
        manifest = there
    candidate.mkdir(parents=True, exist_ok=True, mode=0o700)
    def stage(path, expected, *, source=None, content=None, mode=0o500):
        if not path.exists():
            with path.open("xb") as output:
                if source is not None:
                    with source.open("rb") as input_file:
                        shutil.copyfileobj(input_file, output, 1024 * 1024)
                else:
                    output.write(content)
                os.fchmod(output.fileno(), mode)
        observed = CHECK["observe_path"](str(path))
        pair.pinned_file(str(path), expected, {str(path): observed}, os.geteuid(), executable=bool(mode & 0o111))
    stage(staged, binary_sha256, source=binary)
    if "workflow_compiler" in manifest:
        workflow_compiler.stage_compiler(compiler, candidate, manifest["workflow_compiler"])
        workflow_compiler.check_loads(candidate)
    if prepared is not None:
        runtime = manifest["process_runtime"]
        stage(Path(runtime["worker"]), runtime["worker_sha256"], source=prepared[0])
        stage(Path(runtime["config"]), runtime["config_sha256"], content=prepared[1], mode=0o400)
        CHECK["check_process_runtime"](manifest, candidate)
    if not manifest_path.exists():
        with manifest_path.open("x") as output:
            output.write(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--catalog", type=Path, required=True)
    parser.add_argument("--source-sha", required=True)
    parser.add_argument("--port", type=int, default=18787)
    parser.add_argument("--process-worker", type=Path)
    parser.add_argument("--process-config", type=Path)
    parser.add_argument("--process-source-sha", help="actual committed source of both staged native binaries")
    parser.add_argument("--trusted-owner-profile", type=Path, action="append", default=[])
    args = parser.parse_args()
    print(json.dumps(build_candidate(args.binary, args.catalog, args.source_sha, args.port,
                                    process_worker=args.process_worker, process_config=args.process_config,
                                    process_source_sha=args.process_source_sha,
                                    owner_profiles=args.trusted_owner_profile), sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
