"""Reliability figures of a release: pure rules, then one pass over real file shapes with a fake `gh`."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/release_reliability.py"
sys.path.insert(0, str(ROOT / "scripts"))
import release_reliability as m  # noqa: E402

MIN = 60_000
DAY = 24 * 60 * MIN


def row(created=0, finished=True, outcome=None, kind=None, log=((0, 2000, "delivered", None),)):
    attempts = [{"attempt": n + 1, "started_at": created + a, "finished_at": None if b is None else created + b,
                 "outcome": c, "error": d} for n, (a, b, c, d) in enumerate(log)]
    return {"item": {"payload": {"kind": kind} if kind else {"title": "x"}}, "created_at": created,
            "attempts": len(attempts), "ready_at": 0, "finished": finished,
            "receipt": {"outcome": outcome} if outcome else {}, "attempt_log": attempts}


FAILED = ((0, 1500, "failed", "cloud_send_failed: Error: secret-session-name"),)


class Rules(unittest.TestCase):
    def test_callback_fact(self):
        now = 100 * MIN
        for name, record, expected in [
            ("delivered", row(), ("callback", "delivered", 2.0, 1, None)),
            ("second try", row(log=((0, 1000, "failed", "busy"), (9000, 10000, "delivered", None))),
             ("callback", "delivered", 10.0, 2, None)),
            ("message to a chat", row(kind="explicit_cloud_delivery"), ("message", "delivered", 2.0, 1, None)),
            ("closed undelivered", row(outcome="closed", log=FAILED),
             ("callback", "not delivered", None, 1, "cloud_send_failed")),
            ("session gone", row(outcome="cloud_session_not_found"),
             ("callback", "not delivered", None, 1, "cloud_session_not_found")),
            ("unconfirmed", row(finished=False, log=FAILED),
             ("callback", "not confirmed", None, 1, "cloud_send_failed")),
            ("refused for good", row(finished=False, log=(
                (0, 1500, "failed", "cloud_send_failed: Error: failed to send message to cloud session session_1: "
                 "elevated session requires a trusted device (HTTP 403)\n"),)),
             ("callback", "not delivered", None, 1, "claude.ai refused: trusted device required")),
            ("refused, row closed by herder", row(outcome="cloud_session_needs_trusted_device", log=(
                (0, 1500, "failed", "cloud_session_needs_trusted_device"),)),
             ("callback", "not delivered", None, 1, "claude.ai refused: trusted device required")),
            ("no attempt yet, long ago", row(finished=False, log=()), ("callback", "not confirmed", None, 0, "waiting")),
            ("still on its way", row(created=now - MIN, finished=False), None),
            ("a warning about a callback", row(kind="callback_delivery_failure"), None),
        ]:
            with self.subTest(name):
                fact = m.callback_fact(record, now)
                self.assertEqual(fact and (fact.what, fact.state, fact.seconds, fact.attempts, fact.reason), expected)

    def test_created_falls_back_to_the_first_attempt(self):
        old = row(created=5)
        del old["created_at"]
        self.assertEqual(m.callback_fact(old, DAY).at, 5)
        self.assertIsNone(m.callback_fact({"finished": True, "item": {"payload": {}}, "attempts": 0}, DAY))

    def test_wake_facts(self):
        post = {"from": "a", "text": "hi", "at": "1970-01-01T00:00:01.500Z", "seq": 0}
        wake = {"type": "wake", "from": "b", "upTo": 1, "atMs": 4000}
        for name, line, state, reason in [
            ("sure", wake, "delivered", None),
            ("no receipt", {**wake, "unconfirmed": True}, "not confirmed", "no receipt"),
            ("unknown", {**wake, "failed": "outcome_unknown"}, "not confirmed", "outcome_unknown"),
            ("refused", {**wake, "failed": "adapter_refused"}, "not delivered", "adapter_refused"),
        ]:
            with self.subTest(name):
                fact, = m.wake_facts([post, line])
                self.assertEqual((fact.what, fact.state, fact.reason), ("wake", state, reason))
        self.assertEqual(m.wake_facts([post, wake])[0].seconds, 3.0)

    def test_offer_facts(self):
        def offer(to="b", at="1970-01-01T00:00:01.500Z", name="phone"):
            return {"type": "post", "from": "herder-queue", "to": [to], "at": at, "seq": 0,
                    "text": f"Your turn: {name} is kept for you until 09:06."}
        def wake(seconds, given=(2,), who="b", **more):
            return {"type": "wake", "from": who, "upTo": 2, "atMs": seconds * 1000, "given": list(given), **more}
        other, now = {"from": "a", "text": "Your turn: not from the queue"}, 3600_000
        for name, wakes, state, seconds, reason in [
            ("in time", [wake(4)], "delivered", 3.0, None),
            ("only named", [wake(4, given=())], "delivered", 3.0, None),
            ("second try", [wake(4, failed="busy"), wake(64)], "delivered", 63.0, None),
            ("too late", [wake(3000)], "not delivered", None, "after the offer had passed"),
            ("nobody", [], "not delivered", None, "no wake recorded"),
            ("another member", [wake(4, who="c")], "not delivered", None, "no wake recorded"),
            ("another letter", [wake(4, given=(1,))], "not delivered", None, "no wake recorded"),
            ("refused", [wake(4, given=(), failed="adapter_refused")], "not delivered", None, "adapter_refused"),
            ("no receipt", [wake(4, unconfirmed=True)], "not confirmed", None, "no receipt"),
        ]:
            with self.subTest(name):
                fact, = m.offer_facts([other, offer(), *wakes], now)
                self.assertEqual((fact.what, fact.state, fact.seconds, fact.reason), ("offer", state, seconds, reason))
        self.assertEqual(m.offer_facts([other, offer()], 60_000), [], "the offer still stands")
        self.assertEqual(m.offer_facts([offer(name="lease-probe-x")], now)[0].what, "offer test")
        self.assertEqual(m.offer_facts([offer(at="yesterday")], now), [], "no time, no figure")

    def test_an_offer_ends_when_its_letter_says(self):
        at = m.parse_time("2026-12-25T06:00:00Z")
        said = lambda when: m.offer_end(f"Your turn: x is kept for you until {when}. Take it by then", at) - at
        self.assertEqual(said("09:10 МСК 25.12"), 11 * MIN, "the letter came late; its minute counts to the end")
        self.assertEqual(said("09:10 MSK 25.12"), 11 * MIN, "letters since 28.12.2026 are in English")
        self.assertEqual(said("09:15 МСК 25.12"), 16 * MIN)
        self.assertEqual(said("?"), 15 * MIN)
        self.assertEqual(said("09:99 МСК 25.12"), 15 * MIN)
        night = m.parse_time("2026-12-31T20:55:00Z")
        self.assertEqual(m.offer_end("until 00:10 МСК 01.01.", night) - night, 16 * MIN)
        offer = {"from": "herder-queue", "to": ["b"], "at": "2026-12-25T06:00:00Z",
                 "text": "Your turn: x is kept for you until 09:10 МСК 25.12. Take it"}
        late = {"type": "wake", "from": "b", "given": [1], "upTo": 1, "atMs": at + 12 * MIN}
        self.assertEqual(m.offer_facts([offer, late], at + 12 * MIN)[0].reason, "after the offer had passed")

    def test_the_queue_topic_is_counted_as_offers_only(self):
        with tempfile.TemporaryDirectory() as folder:
            topics = Path(folder)
            lines = [{"from": "herder-queue", "to": ["b"], "at": "1970-01-01T00:00:01Z",
                      "text": "Your turn: phone is kept for you until 09:06."},
                     {"type": "wake", "from": "b", "upTo": 1, "atMs": 4000, "given": [1]}]
            text = "\0\0\0\n" + "".join(json.dumps(line) + "\n" for line in lines)
            (topics / "resources.jsonl").write_text(text)
            self.assertEqual([(f.what, f.state) for f in m.topic_facts(topics, 9_000)], [("offer", "delivered")])

    def test_summary(self):
        facts = [m.Fact("callback", n, "delivered", float(n), 1 if n < 10 else 2, None) for n in range(1, 11)]
        facts += [m.Fact("callback", 11, "not confirmed", None, 1, "busy"), m.Fact("callback", 99, "delivered", 1.0, 1, None)]
        got = m.summary(facts, "callback", 1, 50)
        self.assertEqual((got["total"], got["delivered"], got["first try"], got["p50"], got["p95"]), (11, 10, 9, 5.0, 10.0))
        self.assertEqual(got["reasons"], [("busy", 1)])
        self.assertEqual(m.summary(facts, "wake", 1, 50)["total"], 0)

    def test_cell(self):
        empty = m.summary([], "callback", 0, 1)
        self.assertEqual(m.cell(empty), "not measured yet")
        facts = [m.Fact("callback", 0, "delivered", 2.0, 1, None)] * 2 + [m.Fact("callback", 0, "not confirmed", None, 1, "x")]
        self.assertEqual(m.cell(m.summary(facts, "callback", 0, 1)),
                         "2 of 3 (66.6%), half within 2 s, 95% within 2 s; not confirmed 1")

    def test_a_loss_is_never_rounded_up_to_100(self):
        self.assertEqual(m.percent(99_999, 100_000), "99.9%")
        self.assertEqual(m.percent(5, 5), "100%")

    def test_rollout_window(self):
        rolled = [(10, "a"), (20, "b"), (30, "c")]
        for sha, released, expected in [("b", 15, (20, 2)), ("x", 25, (30, 1)), ("x", 99, None)]:
            with self.subTest(sha=sha, released=released):
                self.assertEqual(m.rollout_window(rolled, sha, released), expected)

    def test_section_is_replaced_not_repeated(self):
        first = m.with_section("Notes.\n", m.wrap("one"))
        self.assertEqual(m.with_section(first, m.wrap("two")), m.with_section("Notes.\n", m.wrap("two")))
        self.assertTrue(first.startswith("Notes.\n"))

    def test_a_letter_with_a_handwritten_date_costs_only_its_delay(self):
        entries = [{"from": "a", "text": "x", "at": "this morning"}, {"type": "wake", "from": "b", "upTo": 1, "atMs": 5, "unconfirmed": True}]
        fact, = m.wake_facts(entries)
        self.assertEqual((fact.state, fact.seconds), ("not confirmed", None))
        fact, = m.wake_facts([entries[0], {**entries[1], "unconfirmed": False}])
        self.assertEqual((fact.state, fact.seconds), ("delivered", None))

    def test_a_new_build_is_news_and_a_new_count_time_is_not(self):
        line = "Counted 2026-12-25 04:17 UTC, live since 2026-12-25 04:16 UTC, builds since then: {}."
        self.assertEqual(m.without_stamp(line.format(1)), m.without_stamp(line.format(1).replace("04:17", "05:17")))
        self.assertNotEqual(m.without_stamp(line.format(1)), m.without_stamp(line.format(2)))

    def test_dev_is_dated_by_its_files(self):
        # The release `dev` keeps its first publication date for ever; only its files are new.
        release = {"published_at": "1970-01-01T00:00:01Z", "assets": [{"created_at": "1970-01-01T00:00:09Z"}]}
        self.assertEqual(m.published(release), 9000)
        self.assertEqual(m.published({**release, "assets": []}), 1000)

    def test_target_releases(self):
        def release(tag, draft=False):
            return {"tag_name": tag, "draft": draft}
        releases = [release("dev"), release("v0.3.0"), release("v0.4.0-rc.1"), release("v0.5.0", True), release("v0.2.0")]
        self.assertEqual([r["tag_name"] for r in m.targets(releases)], ["dev", "v0.4.0-rc.1", "v0.3.0"])


class Consumer(unittest.TestCase):
    def test_measures_and_updates_the_release_page(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            sha, now = "a" * 40, 20 * DAY
            db = sqlite3.connect(tmp / "state.db")
            db.execute("CREATE TABLE settings(scope TEXT, setting_key TEXT, value_json TEXT, updated_at)")
            for n, record in enumerate([row(now - 3 * DAY), row(now - 2 * 60 * MIN), row(now - 60 * MIN, False, log=FAILED)]):
                db.execute("INSERT INTO settings VALUES('completion-outbox-v1', ?, ?, 'x')", (str(n), json.dumps(record)))
            db.commit()
            db.close()
            for name in ("topics", "receipts", "bin"):
                (tmp / name).mkdir()
            (tmp / "topics/agents.jsonl").write_text("broken line\n" + json.dumps(
                {"type": "wake", "from": "b", "upTo": 1, "atMs": now - 30 * MIN}) + "\n")
            receipt = tmp / "receipts" / f"{sha}.rust.json"
            receipt.write_text("{}")
            os.utime(receipt, (now / 1000 - DAY / 1000, now / 1000 - DAY / 1000))
            releases = [{"id": 5, "tag_name": "dev", "name": f"dev {sha}", "target_commitish": "main", "draft": False,
                         "published_at": "1970-01-19T00:00:00Z", "body": "Latest build.\n", "assets": []}]
            (tmp / "releases.json").write_text(json.dumps(releases))
            gh = tmp / "bin/gh"
            gh.write_text(f'#!/bin/sh\ncase "$*" in *PATCH*) echo "$*" >> {tmp}/calls; cat > {tmp}/patch.json;; '
                          f'*) cat {tmp}/releases.json;; esac\n')
            gh.chmod(0o755)
            command = [sys.executable, str(SCRIPT), "publish", "--repo", "o/r", "--db", str(tmp / "state.db"),
                       "--topics", str(tmp / "topics"), "--rollouts", str(tmp / "receipts"), "--now", str(now)]
            env = {**os.environ, "PATH": f"{tmp}/bin:{os.environ['PATH']}"}
            subprocess.run(command, env=env, check=True, capture_output=True, text=True)
            body = json.loads((tmp / "patch.json").read_text())["body"]
            self.assertIn("releases/5", (tmp / "calls").read_text())
            self.assertTrue(body.startswith("Latest build.\n"), body)
            callback = next(line for line in body.splitlines() if line.startswith("| A child session finished"))
            self.assertIn("| 1 of 1 (100%)", callback)
            self.assertIn("| 1 of 2 (50%)", callback)
            self.assertIn("cloud_send_failed: 1", body)
            self.assertNotIn("secret-session-name", body)
            # The same figures again: the page is left alone.
            releases[0]["body"] = body
            (tmp / "releases.json").write_text(json.dumps(releases))
            subprocess.run(command, env=env, check=True, capture_output=True, text=True)
            self.assertEqual((tmp / "calls").read_text().count("PATCH"), 1)


if __name__ == "__main__":
    unittest.main()
