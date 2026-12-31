import fcntl
import importlib.util
import json
import os
import subprocess
import sys
import time
from pathlib import Path

import pytest

spec = importlib.util.spec_from_file_location(
    "cargo_target_sweep", Path(__file__).with_name("cargo-target-sweep.py"))
sweep = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = sweep
spec.loader.exec_module(sweep)

OLD = time.time() - 10 * sweep.DAY


def make_target(path, age=OLD):
    (path / "debug/deps").mkdir(parents=True)
    (path / "CACHEDIR.TAG").write_bytes(sweep.TAG + b"\n# This file is a cache directory tag created by cargo.\n")
    (path / "debug/.cargo-lock").touch()
    (path / "debug/deps/app").write_bytes(b"x" * 5000)
    for folder, _, files in os.walk(path):
        for item in [folder, *(os.path.join(folder, f) for f in files)]:
            os.utime(item, (age, age))
    return path


def run(root, *extra):
    lines = subprocess.run(
        [sys.executable, sweep.__file__, "apply", "--root", str(root), "--max-io-pressure", "101",
         *extra], capture_output=True, text=True, check=True).stdout.splitlines()
    return {row["path"]: row["reason"] for row in map(json.loads, lines) if "path" in row}


# --- pure -------------------------------------------------------------------

def test_only_cargos_own_tag_counts():
    assert sweep.is_cargo_target(sweep.TAG + b"\n# created by cargo.")
    assert not sweep.is_cargo_target(sweep.TAG + b"\n# created by another tool.")
    assert not sweep.is_cargo_target(b"")


def test_a_profile_is_known_by_its_content():
    assert sweep.is_profile(["app", "deps"])
    assert not sweep.is_profile(["canary.py", "canary.log"])


def test_use_is_found_inside_the_folder_only():
    assert sweep.in_use("/a/target", {"/a/target/release/app"})
    assert not sweep.in_use("/a/target", {"/a/target-2/app", "/a"})


def test_a_folder_is_named_whole():
    assert sweep.names_folder(b"--dir=/a/target\0x", b"/a/target")
    assert sweep.names_folder(b"/a/target/release/app", b"/a/target")
    assert not sweep.names_folder(b"/a/target-2/app", b"/a/target")


def test_paths_are_read_out_of_a_unit():
    assert "/a/target/release/app" in sweep.mentioned("ExecStart=/a/target/release/app --dir=/b/")


def test_a_problem_wins_over_age():
    facts = sweep.Facts("/t", newest=0, problems=frozenset({"tracked"}))
    assert sweep.decide(sweep.Facts("/t"), 0, OLD) == ("keep", "no-build-output")
    assert sweep.decide(facts, 7 * sweep.DAY, OLD) == ("keep", "tracked")
    assert sweep.decide(sweep.Facts("/t", newest=OLD, parts=("debug",)), 7 * sweep.DAY, time.time())[0] == "delete"
    assert sweep.decide(sweep.Facts("/t", newest=OLD, parts=("debug",)), 11 * sweep.DAY, time.time())[0] == "keep"


def test_io_pressure_reads_the_full_line():
    assert sweep.io_pressure("some avg10=9 avg60=8.0 total=1\nfull avg10=1 avg60=2.5 total=1") == 2.5
    assert sweep.io_pressure("") == 0


# --- through the command line -----------------------------------------------

@pytest.mark.skipif(os.geteuid() == 0, reason="the script refuses to run as root")
def test_only_idle_unused_untracked_builds_go(tmp_path):
    idle = make_target(tmp_path / "idle/target")
    fresh = make_target(tmp_path / "fresh/target", time.time())
    plain = tmp_path / "plain/target"
    plain.mkdir(parents=True)
    (plain / "notes.txt").write_text("not a build")
    forbidden = make_target(tmp_path / "forbidden/target")
    (tmp_path / "forbidden/project-files.toml").write_text(
        'version = 1\n[clean]\nnever = ["target"]\n')
    tracked = make_target(tmp_path / "tracked/target")
    git = ["git", "-C", str(tmp_path / "tracked")]
    subprocess.run([*git, "init", "-q"], check=True)
    subprocess.run([*git, "add", "-f", "target/debug/deps/app"], check=True)
    shared = make_target(tmp_path / "shared/target")
    make_target(shared / "x86_64-unknown-linux-gnu")
    make_target(shared / "nested")
    (shared / "own").mkdir()
    for note in (shared / "canary.py", shared / "own/run.log"):
        note.write_text("an agent wrote this")
        os.utime(note, (OLD, OLD))
    os.utime(shared / "own", (OLD, OLD))
    scripted = make_target(tmp_path / "scripted/target")
    (scripted / "debug/probe.py").write_text("in the wrong place")
    building = make_target(tmp_path / "building/target")
    running = make_target(tmp_path / "running/target")
    process = subprocess.Popen(["sleep", "60"], cwd=running / "debug")
    try:
        with open(building / "debug/.cargo-lock") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            # With restricted /proc, the flock itself still keeps this target.
            reasons = run(tmp_path)
    finally:
        process.kill()
        process.wait()
    assert reasons.pop(str(building)) in {"in-use", "building"}
    assert reasons == {str(idle): "idle", str(shared): "idle", str(scripted): "hand-written-file",
                       str(fresh): "recent", str(forbidden): "project-says-never",
                       str(tracked): "tracked", str(running): "in-use"}
    assert not idle.exists()
    assert idle.parent.exists()
    assert sorted(p.name for p in shared.iterdir()) == ["CACHEDIR.TAG", "canary.py", "own"]
    assert (shared / "own/run.log").exists()
    assert all(p.exists() for p in (fresh, plain, forbidden, tracked, building, running,
                                    scripted / "debug/deps/app"))


def test_a_locked_profile_is_busy(tmp_path):
    target = make_target(tmp_path / "target")
    with open(target / "debug/.cargo-lock") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        with pytest.raises(sweep.Busy):
            sweep.hold_locks(target)
    sweep.release(sweep.hold_locks(target))
