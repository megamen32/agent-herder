import json, os, shutil, signal, subprocess, sys, tempfile, time, unittest
from pathlib import Path

import build_lease as b
import build_lease_disk as disk

HERE = Path(__file__).parent


class Pure(unittest.TestCase):
    def test_only_heavy_commands_take_a_lease(self):
        for line, heavy in [
            ("cargo test --lib -- filter", True), ("cargo +stable --locked build", True), ("cargo -C dir check", True),
            ("cargo run -- --help", True), ("cargo fmt", False), ("cargo metadata --format-version 1", False), ("cargo test --help", False),
            ("cargo", False), ("cargo -C build tree", False), ("go test ./...", True), ("go -C x build", True), ("go mod tidy", False),
            ("go run .", False), ("npm test", True), ("npm run build:web", True), ("npm run typecheck", True), ("npm run dev", False),
            ("npm run builder", False), ("npm run", False), ("npm ci", False), ("npm --prefix build start", False), ("pnpm --filter ui build", True),
            ("npx vitest run", True), ("npx serve", False), ("pytest tests -q", True), ("pytest --version", False), ("pytest", True),
        ]:
            name, *args = line.split()
            self.assertEqual(b.heavy(b.TOOLS[name], args), heavy, line)

    def test_of_cargo_run_only_the_compiling_holds_the_lease(self):
        for line, build in [("run --bin a -- --port 1", "build --bin a"), ("+n r --release", "+n build --release"), ("test", None)]:
            self.assertEqual(b.build_of_run("cargo", b.TOOLS["cargo"], line.split()), build and build.split(), line)

    def test_worktrees_and_runs_of_one_project_learn_together(self):
        for folder, dot, name in [("/w/herder", None, "herder"), ("/tmp/x", "gitdir: /w/herder/.git/worktrees/x\n", "herder"),
                                  ("/tmp/vpn-test2git.vXlVFj0L", None, "vpn-test2git"), ("/w/pavel.github.io", None, "pavel.github.io"), ("/w/site.example", None, "site.example")]:
            self.assertEqual(b.project(folder, dot), name)
        for line, key in [("cargo --locked test a", "p cargo test"), ("npm run build:web", "p node build:web"), ("npm test", "p node test"), ("pytest -q x", "p python")]:
            name, *args = line.split()
            self.assertEqual(b.key(name, b.TOOLS[name], args, "p"), key)

    def test_the_need_is_learned_from_earlier_runs(self):
        cargo, learned = b.TOOLS["cargo"], {"p cargo test": [{"gb": 5, "cores": 3}, {"gb": 2, "cores": 4}], "q cargo test": [{"gb": 90, "cores": 9}]}
        for key, want in [("p cargo test", (6, 4)), ("p cargo build", (6, 4)), ("new cargo test", (8, 8))]:
            self.assertEqual(tuple(b.need(learned, key, cargo, 100).values()), want, key)
        self.assertEqual(b.need({}, "new cargo test", cargo, 5)["cores"], 4.4)
        runs = b.learn({"k": [{"gb": n} for n in range(b.RUNS)]}, "k", {"gb": 99})["k"]
        self.assertEqual((len(runs), runs[0], runs[-1]), (b.RUNS, {"gb": 1}, {"gb": 99}))

    def test_running_builds_keep_the_room_they_will_still_grow_into(self):
        running = [{"gb": 8, "used": 3, "cores": 8}, {"gb": 2, "used": 5, "cores": 4}, {"gb": 4, "cores": 1}]
        room = b.room(50, 100, 100, running)
        self.assertEqual((round(room["gb"]), round(room["cores"])), (50 - 12 - 5 - 4, 88 - 13))

    def test_small_ones_overtake_a_big_one_but_not_for_long(self):
        def one(pid, since, gb):
            return {"pid": pid, "since": since, "gb": gb, "cores": 1}
        big, small, room = one(1, 0, 20), one(2, 10, 2), {"gb": 5, "cores": 9}
        for me, waiting, space, now, move in [
            (small, [], room, 10, "run"), (small, [big], room, 20, "run"), (small, [big], room, 301, "run"),
            (big, [big, small], room, 301, "wait"), (big, [big], room, 600, "late"), (big, [big, small], {"gb": 25, "cores": 9}, 301, "run"),
            (small, [big], {"gb": 25, "cores": 9}, 20, "wait"), (small, [], {"gb": 5, "cores": 0}, 20, "wait"),
        ]:
            self.assertEqual(b.step(me, waiting, space, now, 600), move, (me["pid"], len(waiting), space, now))
        self.assertEqual(b.step(small, [big], room, 301, 600, running=1), "wait")

    def test_a_disk_held_build_does_not_block_an_unrelated_build(self):
        older = {"pid": 1, "since": 0, "gb": 1, "cores": 1, "disk_wait": True}
        newer = {"pid": 2, "since": 300, "gb": 1, "cores": 1}
        room = {"gb": 9, "cores": 9}
        self.assertEqual(b.step(newer, [older], room, 301, 600, running=1), "run")
        self.assertEqual(b.step(newer, [older], room, 301, 600), "wait")
        del older["disk_wait"]  # An installed-but-not-yet-exited old wrapper.
        self.assertEqual(b.step(newer, [older], room, 301, 600, legacy_disk=True), "run")
        self.assertEqual(b.step(newer, [older], room, 301, 600, legacy_disk=False), "wait")

    def test_unrelated_hdd_stall_does_not_hold_an_nvme_build(self):
        # server-100, 31 Dec 18:54 MSK: global I/O PSI full avg60 22.9%,
        # four waiting, none running. The HDD was 89% utilized at 59 ms;
        # the NVMe serving this build had only 1 ms latency.
        # NVMe utilization was not recorded; even 100% at 1 ms must not hold it.
        hdd, nvme = (89, 59), (100, 1)
        self.assertIsNone(b.hold([nvme], None))
        self.assertIsNone(b.hold([nvme], None, running=1))
        self.assertIn("overloaded", b.hold([nvme, hdd], None, running=1))

    def test_disk_load_cannot_hold_the_last_slot_but_an_operator_can(self):
        for readings in ([(89, 59)], [(89, None)], [None], [], [(0, None)]):
            with self.subTest(readings=readings):
                self.assertIsNone(b.hold(readings, None))
                self.assertEqual(b.hold(readings, "K3s heals"), "K3s heals")
        self.assertIn("unknown", b.hold([None], None, running=1))
        self.assertIn("unknown", b.hold([], None, running=1))
        self.assertIn("overloaded", b.hold([(89, None)], None, running=1))
        self.assertIsNone(b.hold([(0, None)], None, running=1))
        me, room = {"pid": 1, "since": 0, "gb": 1, "cores": 1}, {"gb": 9, "cores": 9}
        self.assertEqual([b.step(me, [], room, now, 600, "held") for now in (0, 599, 600)], ["wait", "wait", "late"])

    def test_device_load_uses_counter_deltas(self):
        before = disk.counters("20 0 0 1000 30 0 0 2000 0 1200 0")
        after = disk.counters("22 0 0 1100 38 0 0 2490 0 2090 0")
        self.assertEqual(disk.load((1, before), (2, after)), (89, 59))
        self.assertEqual(disk.load((1, before), (2, before)), (0, None))
        self.assertIsNone(disk.counters("invalid"))
        self.assertIsNone(disk.load((1, after), (2, before)))
        self.assertIsNone(disk.load(None, (2, after)))

    def test_cargo_output_probe_forwards_directory_overrides(self):
        argv, env = disk.cargo_probe(["+nightly", "-C", "rust", "--config=build.build-dir='scratch'",
                                     "check", "--manifest-path", "foo/Cargo.toml", "--target-dir=/nvme/target",
                                     "--", "--target-dir=ignored"])
        self.assertEqual(argv, ["+nightly", "-C", "rust", "metadata", "--format-version", "1",
                                "--no-deps", "--frozen", "--config", "build.build-dir='scratch'",
                                "--manifest-path", "foo/Cargo.toml"])
        self.assertEqual(env, {"CARGO_TARGET_DIR": "/nvme/target"})
        self.assertIsNone(disk.cargo_probe(["check", "--manifest-path"]))

    def test_only_a_short_server_costs_a_build_and_only_the_youngest(self):
        for free, stall, before, short in [(30, 0, False, False), (3, 0, False, True), (6, 0, False, False), (6, 0, True, True), (9, 0, True, False),
                                           (30, 25, False, True), (30, 15, True, True), (30, 5, True, False)]:
            self.assertEqual(b.short(free, 100, stall, before), short, (free, stall, before))
        for short, youngest, seconds, gb, move in [(False, True, 0, 90, "go"), (True, False, 99, 90, "go"), (True, True, 0, 9, "pause"),
                                                   (True, True, 31, 9, "end"), (True, True, 31, 0.2, "pause")]:
            self.assertEqual(b.relief(short, youngest, seconds, gb), move, (short, youngest, seconds, gb))

    def test_small_readings(self):
        self.assertEqual(b.place({1, 3}), 2)
        self.assertEqual(b.memory("MemTotal: 4194304 kB\nMemAvailable:   2097152 kB\n"), (2, 4))
        self.assertEqual(b.field("anon_thp 5\nanon 7\n", "anon"), 7)
        me, room = {"gb": 8, "cores": 8}, {"gb": -3, "cores": 5}
        self.assertEqual(b.reason(me, room, [{"what": "p cargo test"}]),
                         "needs about 8 GB and 8 cores, free for builds 0 GB and 5 cores; running: p cargo test")


@unittest.skipUnless(Path("/proc/meminfo").exists(), "the lease reads Linux memory figures and cgroups; it runs on Linux servers only")
class Live(unittest.TestCase):
    """The real program with a stand-in for cargo that writes when it starts and ends."""

    def setUp(self):
        self.folder = Path(tempfile.mkdtemp(prefix="build-lease-"))
        self.addCleanup(shutil.rmtree, self.folder, True)
        self.log, self.book = self.folder / "log", self.folder / "book.json"
        for folder in ("front", "real", "repo/.git", "repo/.github/workflows", "plain/.git"):
            (self.folder / folder).mkdir(parents=True)
        real = self.folder / "real/cargo"
        real.write_text(f'#!/bin/bash\necho "start $1" >> {self.log}\nsleep "${{NAP:-0}}"\necho "end $1" >> {self.log}\nexit "${{CODE:-0}}"\n')
        real.chmod(0o755)
        (self.folder / "front/cargo").symlink_to(HERE / "build_lease.py")
        self.env = {**os.environ, "PATH": f"{self.folder}/front:{self.folder}/real:{os.environ['PATH']}", "BUILD_LEASE_BOOK": str(self.book),
                    "BUILD_LEASE_HERDER": "/nowhere", "BUILD_LEASE_MEMORY": "1000", "BUILD_LEASE_IO": "0"}
        self.env.pop(b.HELD, None)
        # The first build takes every core, so that a second one has to wait on any machine.
        self.learn("repo cargo build", 0.9 * os.cpu_count() * (1 - b.RESERVE))
        self.learn("repo cargo test", 0.2 * os.cpu_count())

    def learn(self, key, cores):
        book = json.loads(self.book.read_text()) if self.book.exists() else {"learned": {}}
        book["learned"][key] = [{"gb": 1, "cores": cores}]
        self.book.write_text(json.dumps(book))

    def start(self, *args, cwd="repo", **env):
        child = subprocess.Popen(["cargo", *args], env={**self.env, **env}, stderr=subprocess.PIPE, text=True, cwd=self.folder / cwd,
                                 executable=self.folder / "front/cargo")
        self.addCleanup(child.stderr.close)
        self.addCleanup(child.wait)
        self.addCleanup(child.kill)
        return child

    def lines(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def until(self, wanted):
        end = time.monotonic() + 20
        while wanted not in self.lines():
            self.assertLess(time.monotonic(), end, self.lines())
            time.sleep(0.02)

    def test_no_room_waits_and_a_light_command_does_not(self):
        first = self.start("build", NAP="2")
        self.until("start build")
        second, light = self.start("test"), self.start("fmt")
        said = second.communicate(timeout=30)[1]
        for one in (first, light):
            one.communicate(timeout=30)
        lines = self.lines()
        self.assertLess(lines.index("end build"), lines.index("start test"))
        self.assertLess(lines.index("start fmt"), lines.index("end build"))
        self.assertIn("running: repo cargo build", said)

    def test_with_room_builds_run_side_by_side(self):
        self.learn("plain cargo check", 0.5 * os.cpu_count())
        first = self.start("check", NAP="3", cwd="plain")
        self.until("start check")
        small = self.start("test")
        small.communicate(timeout=30)
        self.assertNotIn("end check", self.lines())
        first.communicate(timeout=30)

    def test_without_room_in_time_ci_builds_it_where_there_is_ci(self):
        self.learn("plain cargo test", 0.2 * os.cpu_count())
        self.start("build", NAP="30")
        self.until("start build")
        for cwd, answer in (("repo", "push your branch"), ("plain", "has no CI")):
            late = self.start("test", cwd=cwd, BUILD_LEASE_WAIT="1")
            said = late.communicate(timeout=30)[1]
            self.assertEqual((late.returncode, answer in said), (75, True), said)
        self.assertNotIn("start test", self.lines())

    def test_an_operators_hold_sends_to_ci_at_once_and_lets_the_others_begin_when_it_ends(self):
        quiet = self.folder / "quiet"
        quiet.write_text("K3s heals")
        late, waits = self.start("test"), self.start("check", cwd="plain")
        said = late.communicate(timeout=10)[1]
        self.assertEqual((late.returncode, "K3s heals" in said, "push your branch" in said), (75, True, True), said)
        self.assertEqual((waits.poll(), self.lines()), (None, []))
        os.utime(quiet, (0, 0))  # forgotten by whoever held
        waits.communicate(timeout=30)
        self.assertEqual((waits.returncode, self.lines()), (0, ["start check", "end check"]))

    def test_a_killed_build_ends_and_blocks_nobody(self):
        first = self.start("build", NAP="4")
        self.until("start build")
        first.send_signal(signal.SIGKILL)
        first.wait()
        second = self.start("test")
        second.communicate(timeout=30)
        self.assertEqual((second.returncode, "end test" in self.lines(), "end build" in self.lines()), (0, True, False))

    @unittest.skipUnless(shutil.which("systemd-run") and subprocess.run(b.grouped(["true"]), capture_output=True).returncode == 0, "needs systemd user groups")
    def test_a_short_server_pauses_the_youngest_then_queues_it_again(self):
        script = f"""
import sys, time
sys.path.insert(0, {str(HERE)!r})
import build_lease as b
import build_lease_disk as disk
began, b.PATIENT = time.monotonic(), 3
b.server = lambda: (1 if 2 < time.monotonic() - began < 9 else 90, 100, 0)
b.measure = lambda folder: {{"gb": 5, "cpu": 1}}
sys.exit(b.main("cargo", ["check"]))
"""
        one = subprocess.run([sys.executable, "-c", script], env={**self.env, "NAP": "5", "PATH": f"{self.folder}/real:{os.environ['PATH']}"},
                             stderr=subprocess.PIPE, text=True, cwd=self.folder / "repo", timeout=50)
        self.assertEqual((one.returncode, self.lines()), (0, ["start check", "start check", "end check"]), one.stderr)
        self.assertLess(one.stderr.index("this build pauses"), one.stderr.index("in the queue again"))

    def test_the_exit_code_comes_back(self):
        one = self.start("test", CODE="3")
        one.communicate(timeout=30)
        self.assertEqual(one.returncode, 3)


if __name__ == "__main__":
    unittest.main()
