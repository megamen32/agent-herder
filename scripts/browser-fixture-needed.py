#!/usr/bin/env python3
"""Does a pull request need the heavy browser fixture job?

Pure core (`needed`) plus a thin edge (`main`). Usage:
  browser-fixture-needed.py <label,label,...> < changed-files   -> prints true | false
The job itself always exists on a pull request, so it can be a required check: when the
change cannot touch the browser path the job is skipped and a skipped job counts as passed.
"""
import sys

# Same set the workflow used as its `paths` filter before the filter moved here.
PATHS = ("crates/", "tests/native/", "integrations/chrome/", "deploy/fleet/owner-bootstrap/",
         "acceptance/native/")
FILES = (".github/workflows/fleet-session-browser.yml",)
FORCE_LABEL = "full-ci"


def needed(changed_files, labels) -> bool:
    if FORCE_LABEL in labels:
        return True
    return any(f.startswith(PATHS) or f in FILES for f in changed_files)


def main(argv) -> int:
    labels = [x for x in (argv[1].split(",") if len(argv) > 1 else []) if x]
    changed = [line.strip() for line in sys.stdin if line.strip()]
    print("true" if needed(changed, labels) else "false")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
