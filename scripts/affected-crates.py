#!/usr/bin/env python3
"""Which crates a change affects: changed crates plus everything that depends on them.

Pure core (parse_path_deps, affected) + a thin edge (main) that reads git and Cargo.toml.
Usage: affected-crates.py <base-ref>   -> prints one crate dir name per line.
"""
import re
import subprocess
import sys
from pathlib import Path

CRATES = "crates"
# Files that affect every crate when they change.
GLOBAL = ("rust-toolchain.toml", ".cargo/", ".github/workflows/fleet-session.yml")


def parse_path_deps(cargo_toml: str) -> set:
    """Names of sibling crates referenced as `path = "../x"` in a Cargo.toml."""
    return set(re.findall(r'path\s*=\s*"\.\./([^/"]+)"', cargo_toml))


def affected(changed_files, deps):
    """deps: {crate: set(crates it depends on)}. Returns sorted affected crates."""
    if any(f == g or f.startswith(g) for f in changed_files for g in GLOBAL):
        return sorted(deps)
    hit = {c for c in deps if any(f.startswith(f"{CRATES}/{c}/") for f in changed_files)}
    grew = True
    while grew:
        grew = False
        for c, ds in deps.items():
            if c not in hit and ds & hit:
                hit.add(c)
                grew = True
    return sorted(hit)


def main(base: str) -> int:
    deps = {
        p.parent.name: parse_path_deps(p.read_text())
        for p in sorted(Path(CRATES).glob("*/Cargo.toml"))
    }
    out = subprocess.run(
        ["git", "diff", "--name-only", f"{base}...HEAD"],
        check=True, capture_output=True, text=True,
    ).stdout.split()
    print("\n".join(affected(out, deps)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
