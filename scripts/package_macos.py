#!/usr/bin/env python3
"""Build a tested native release bundle on one selected macOS runner.

Run after the shared routing checks and one pinned web build. No publication,
credentials, provider sessions or commands outside this checkout.
"""
import argparse
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tempfile

import release_channel

BINS = (
    ("crates/herder-http/Cargo.toml", ("herder-http",)),
    ("deploy/fleet/owner-bootstrap/Cargo.toml", ("ahap-owner-bootstrap",)),
    ("crates/herder-rollout/Cargo.toml", ("herder-rollout",)),
    ("crates/herder/Cargo.toml",
     ("herder_native_stdio", "herder_process_worker", "herder_state_migrate", "herder_zcode_ahap")),
)


def native_target(system, machine):
    return {"arm64": "aarch64-apple-darwin",
            "x86_64": "x86_64-apple-darwin"}.get(machine) if system == "Darwin" else None


def version_for(repo, sha, explicit=None):
    if explicit is not None:
        if release_channel.parse_version(explicit) is None:
            raise ValueError("stable/trial version must be vX.Y.Z[-rc.N]")
        return explicit
    stamp = subprocess.check_output(
        ["git","-C",str(repo),"show","-s","--format=%cd","--date=format-local:%Y%m%d.%H%M",sha],
        text=True,env={**os.environ,"TZ":"UTC"}).strip()
    if not re.fullmatch(r"\d{8}\.\d{4}",stamp):
        raise ValueError("invalid source commit timestamp")
    return f"dev-{stamp}-{sha[:8]}"


def cargo_commands(target, check=False):
    """Pure: how cargo makes the binaries of the archive, or only checks on a pull request that they compile here."""
    kind=["check"] if check else ["build","--release"]
    return [["cargo",*kind,"--locked","--target",target,"--manifest-path",manifest,
             *(flag for name in binaries for flag in ("--bin",name))] for manifest,binaries in BINS]


def package(repo, sha, target, web, output, version=None, check=False):
    if not re.fullmatch(r"[0-9a-f]{40}",sha):
        raise ValueError("exact commit required")
    if target != native_target(platform.system(),platform.machine()):
        raise ValueError("selected target does not match the native macOS runner")
    head=subprocess.check_output(["git","-C",str(repo),"rev-parse","HEAD"],text=True).strip()
    if head!=sha:
        raise ValueError("checkout does not match release source")
    if not (web/"index.html").is_file():
        raise ValueError("run the pinned web build once before native packaging")
    version=version_for(repo,sha,version)
    target_dir=repo/"target-rust-core"
    env={**os.environ,"CARGO_TARGET_DIR":str(target_dir),
         "HERDER_RELEASE_VERSION":version if release_channel.parse_version(version) else f"dev-{sha}"}
    for args in cargo_commands(target,check):
        subprocess.run(args,cwd=repo,env=env,check=True)
    if check:
        return
    output.mkdir(parents=True,exist_ok=True)
    paths=[target_dir/target/"release"/name for _,names in BINS for name in names]
    with tempfile.TemporaryDirectory(prefix="herder-macos-bins-") as directory:
        stage=Path(directory)
        for binary in paths:
            arches=subprocess.check_output(["lipo","-archs",str(binary)],text=True).split()
            if arches != [platform.machine()]:
                raise ValueError(f"{binary.name}: wrong native architecture")
            shutil.copy2(binary,stage/binary.name)
        release_channel.pack(stage,web,version,sha,output,target=target)
    print(f"Native {target} release bundle for {sha}: {release_channel.bundle_name(target,sha)}")


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check-only",action="store_true",help="only check that the binaries compile, no archive")
    parser.add_argument("--source-sha",required=True)
    parser.add_argument("--target",required=True,choices=release_channel.MAC_TARGETS)
    parser.add_argument("--web-dir",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True)
    parser.add_argument("--version")
    a=parser.parse_args()
    package(Path(__file__).resolve().parents[1],a.source_sha,a.target,
            a.web_dir.resolve(),a.output.resolve(),a.version,a.check_only)


if __name__=="__main__":
    main()
