import unittest
from build_keeper import builds, cores, decide, stalled

BOX = "0::/system.slice/docker-" + "a" * 64 + ".scope"


def proc(ppid, comm, start=0, exe="", state="S", cgroup="0::/user.slice"):
    return {"ppid": ppid, "comm": comm, "exe": exe, "state": state, "start": start, "cgroup": cgroup}


class Builds(unittest.TestCase):
    def test_one_build_is_the_outermost_cargo_with_all_under_it(self):
        found = builds({1: proc(0, "bash"), 2: proc(1, "cargo", 5), 3: proc(2, "cargo", 6), 4: proc(3, "rustc", 7),
                        5: proc(1, "vim")})
        self.assertEqual(sorted(found), [("host", 2)])
        self.assertEqual((sorted(found["host", 2]["pids"]), found["host", 2]["working"]), ([2, 3, 4], True))

    def test_a_container_is_one_build_and_pods_and_other_containers_are_none(self):
        found = builds({1: proc(0, "sh", cgroup=BOX), 2: proc(1, "cargo", cgroup=BOX), 3: proc(0, "cargo", cgroup="0::/kubepods.slice/x"),
                        4: proc(0, "postgres", cgroup="0::/system.slice/docker-" + "b" * 64 + ".scope")})
        self.assertEqual(list(found), [("docker", "a" * 64)])

    def test_what_counts_as_work(self):
        for child, working in [(proc(2, "ld"), True), (proc(2, "herder-1", exe="/x/target/debug/deps/herder-0123456789abcdef"), True),
                               (proc(2, "server", exe="/x/target/debug/server"), False)]:
            self.assertEqual(builds({2: proc(1, "cargo"), 3: child})["host", 2]["working"], working)


class Decide(unittest.TestCase):
    def found(self, *rows):
        return {k: {"start": s, "working": w, "pids": []} for k, s, w in rows}

    def test_table(self):
        two = self.found(("a", 100, True), ("b", 90, True))
        for name, found, number, stall, now, held, expected in [
            ("the oldest goes first", two, 1, False, 200, {}, {"b": "run", "a": "freeze"}),
            ("two may run", two, 2, False, 200, {}, {"b": "run", "a": "run"}),
            ("a stalled disk stops all", two, 2, True, 200, {}, {"b": "freeze", "a": "freeze"}),
            ("a served app is no build", self.found(("a", 1, True), ("s", 0, False)), 1, False, 9, {}, {"a": "run"}),
            ("a held one is looked at again", self.found(("a", 1, False)), 1, False, 9, {"a": []}, {"a": "run"}),
            ("a very long one lets others go first", two, 1, False, 90 + 2701, {}, {"a": "run", "b": "freeze"}),
        ]:
            self.assertEqual(decide(found, number, stall, now, held), expected, name)

    def test_the_disk_has_to_calm_down_first(self):
        self.assertEqual([stalled(io, before, 25, 10) for io, before in [(24, False), (25, False), (15, True), (9, True)]],
                         [False, True, True, False])

    def test_cores(self):
        self.assertEqual(cores(0, 4, 88), {84, 85, 86, 87})
        self.assertEqual(cores(1, 4, 88), {80, 81, 82, 83})
        self.assertEqual(cores(5, 4, 4), {0, 1, 2, 3})


if __name__ == "__main__":
    unittest.main()
