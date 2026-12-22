#!/usr/bin/env python3
"""Return archived workflow jobs to the one store a release before #930 reads.

Run it with the owner stopped, at any time after a rollback: a job in the live
store is newer than its archived line, so jobs the old release added or changed
are kept and no job is listed twice. The history file is renamed, not deleted.
"""
import json
import os
import sys


def merge(live, archived):
    """Archived jobs, then live ones. The live record wins, then the last line."""
    jobs = {}
    for job in [*archived, *live]:
        jobs.pop(job["id"], None)
        jobs[job["id"]] = job
    return list(jobs.values())


def records(lines):
    """Complete records; a line torn by a crash was never dropped from the live store."""
    for line in lines:
        try:
            yield json.loads(line)
        except ValueError:
            continue


def main(store):
    history = os.path.splitext(store)[0] + ".history.jsonl"
    with open(history, "rb") as lines:
        archived = list(records(lines))
    with open(store, "rb") as source:
        live = json.load(source)["jobs"]
    jobs = merge(live, archived)
    os.umask(0o077)
    temporary = store + ".merged"
    with open(temporary, "w", encoding="utf-8") as out:
        json.dump({"jobs": jobs}, out, ensure_ascii=False, separators=(",", ":"))
        out.flush()
        os.fsync(out.fileno())
    os.replace(temporary, store)
    done, number = history + ".merged", 1
    while os.path.exists(done):
        done, number = f"{history}.merged.{number}", number + 1
    os.rename(history, done)
    print(f"jobs: live {len(live)}, archived {len(archived)}, together {len(jobs)}")


if __name__ == "__main__":
    main(sys.argv[1])
