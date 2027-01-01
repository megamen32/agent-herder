"""Run only PR 2290's regression against an isolated herder-http."""
import datetime
import json
import shlex
import sys
import time
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests/native"))
from mcp_external_blackbox import Client, Harness, Owner, OWNER_SCOPE, sha256_hex


class SyntheticOwner(Owner):
    def _seed_oauth_store(self):
        super()._seed_oauth_store()
        store = json.loads(self.oauth_store.read_text())
        store["grants"].append({
            "id": "test-grant", "client_id": "ahc_preregistered",
            "subject": self.principal, "issuer": self.public_origin,
            "audience": self.origin + "/mcp", "scopes": [OWNER_SCOPE], "revoked": False,
        })
        store["access"].append({
            "hash": sha256_hex("synthetic-fixture-token"), "grant_id": "test-grant",
            "expires_at": int(time.time()) + 3600, "revoked": False,
        })
        self.oauth_store.write_text(json.dumps(store))


def main(mode, binary, bootstrap):
    args = SimpleNamespace(bootstrap=Path(bootstrap).resolve(), keep=False,
                           protected_parent=str(Path.home() / ".cache/pr-2290"))
    harness = Harness(args)
    try:
        # The existing harness uses an allowlisted subprocess environment.
        args.binary = harness.run / "herder-with-test-mail"
        args.binary.write_text(
            '#!/bin/sh\nexport AGENT_HERDER_CHANNEL_DIR="$HOME/mail"\n'
            'exec ' + shlex.quote(str(Path(binary).resolve())) + ' "$@"\n'
        )
        args.binary.chmod(0o700)
        owner = SyntheticOwner(harness, "pr2290", "synthetic-owner", "synthetic-session", "synthetic-cookie")
        harness.owners.append(owner)
        mail = owner.home / "mail"
        mail.mkdir(mode=0o700)
        projects = {x: owner.scratch / x for x in ("agent-herder", "universal-userio", "restricted")}
        for path in projects.values():
            path.mkdir()
        (mail / "worker-models.json").write_text(json.dumps({
            "accountPlaces": {"gpt/pro100": ["pro100-dot"], "claude/synthetic": ["coordinator", "assignee-dot"]},
            "places": {"GPT Astra": {"members": ["pro100-dot"]},
                       "Claude Sonnet": {"members": ["coordinator", "assignee-dot"]}},
            "projects": {name: {"folder": str(path), "handOut": False,
                                **({"without": ["Claude"]} if name == "restricted" else {})}
                         for name, path in projects.items()},
        }))
        owner.start()
        client = Client(owner)

        def call(tool, **kw):
            return client.structured("synthetic-fixture-token", tool, kw)

        for topic, member in [("agent-herder", "coordinator"), ("agent-herder", "pro100-dot"),
                              ("universal-userio", "coordinator"), ("universal-userio", "assignee-dot")]:
            result = call("mailbox_join", topic=topic, me=member)
            assert not result.get("code"), result

        for me in ("pro100-dot", "coordinator"):
            seeded = call("goal_set", topic="restricted", me=me, id="seed-" + me,
                          text="Synthetic existing work", check="Fixture exists", state="open")
            assert seeded.get("task", {}).get("id") == "seed-" + me, seeded

        due = (datetime.date.today() + datetime.timedelta(days=30)).isoformat()

        def create(item):
            seeded = call("goal_set", topic="universal-userio", me="coordinator", id=item,
                          cwd=str(projects["universal-userio"]), state="open",
                          text="Hide chats per connection", check="Fixture exists", due=due)
            assert seeded.get("task", {}).get("due") == due, seeded

        def shown(item):
            return next(t for t in call("goal_list", topic="universal-userio",
                                        me="coordinator")["tasks"] if t["id"] == item)

        def seen(text):
            return [p for p in call("mailbox_read", topic="agent-herder", me="coordinator",
                                    all=True)["posts"] if text in p["text"]]

        def report(label, value):
            print(mode, label, json.dumps(value, ensure_ascii=False, sort_keys=True), flush=True)

        def held(label, reply):
            report(label, {"code": reply.get("code"), "refused": reply.get("refused")})
            assert reply.get("code") == "owner_consent_needed", reply
            assert "restricted" in reply["refused"][0]["reason"], reply

        text = "Independent synthetic cross-project letter"
        letter = dict(topic="agent-herder", me="pro100-dot", to=["coordinator"], text=text)
        post = call("mailbox_post", cwd=str(projects["agent-herder"]), **letter)
        if mode == "main":
            held("mailbox_post false refusal", post)
            assert not seen(text), post
        else:
            report("mailbox_post accepted", post.get("post", post))
            assert post.get("post", {}).get("to") == ["coordinator"] and len(seen(text)) == 1, post

        item = "hide-chats-per-connection"
        create(item)
        before = shown(item)
        edit = dict(topic="universal-userio", me="coordinator", id=item, due="", assignee="assignee-dot")
        result = call("goal_set", cwd=str(projects["universal-userio"]), **edit)
        after = shown(item)
        fields = lambda obj: {key: obj.get(key) for key in ("id", "assignee", "due")}
        report("goal_set persisted fields", fields(after))
        if mode == "main":
            held("goal_set false refusal", result)
            assert fields(after) == fields(before), after
        else:
            report("goal_set accepted", fields(result.get("task", result)))
            assert result.get("changed") and after.get("assignee") == "assignee-dot" and not after.get("due"), result

        marker = "Independent synthetic restricted letter"
        letter.update(text=marker, cwd=str(projects["restricted"]))
        blocked = call("mailbox_post", **letter)
        held("mailbox_post actual ban", blocked)
        assert not seen(marker), blocked
        allowed = call("mailbox_post", ownerSaid="Synthetic owner confirms", **letter)
        report("mailbox_post ownerSaid accepted", allowed.get("post", allowed))
        assert allowed.get("post", {}).get("to") == ["coordinator"] and len(seen(marker)) == 1, allowed

        item = "restricted-scope-control"
        create(item)
        before = shown(item)
        edit.update(id=item, cwd=str(projects["restricted"]))
        blocked = call("goal_set", **edit)
        held("goal_set actual ban", blocked)
        after = shown(item)
        assert fields(after) == fields(before), after
        allowed = call("goal_set", ownerSaid="Synthetic owner confirms", **edit)
        after = shown(item)
        report("goal_set ownerSaid accepted", fields(after))
        assert allowed.get("changed") and after.get("assignee") == "assignee-dot" and not after.get("due"), allowed
    finally:
        harness.stop()


if __name__ == "__main__":
    main(*sys.argv[1:])
