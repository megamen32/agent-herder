#!/usr/bin/env python3
"""extension_list and extension_set of ChatGPT: herder itself goes through the "custom MCP server" form.

The real runner attaches three servers in the fake chatgpt.com of chatgpt_stand: one without a login, one with a
login page (herder stops there and names the tab; the password never passes through it), one the site refuses.
`enable` reuses what the account already keeps: the link of a saved app, found by the name the account shows.
"""
import json
import sys

from chatgpt_draft_smoke import CHATGPT, World, base_env, bridge_config, exact, main, owner_profiles, wait_for
from ahap_opencode_stand import RpcProcess, rpc_tool  # noqa: E402

OPEN = "https://open.fixture/mcp"
LOGIN = "https://login.fixture/mcp"
SAVED = "Документы команды"  # the name of an app saved before, as the account shows it
SUBMIT = """(() => { document.querySelector("[type=password]").value = "fixture-password"; document.forms[0].submit(); })()"""


def run(stack, bins, root):
    world = World(root)
    stack.callback(world.close)
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    rpc = RpcProcess(bins["herder_native_stdio"], owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"], env)
    stack.callback(rpc.close)
    rpc.preflight()

    def listed():
        answer = call("extension_list", {})
        exact(answer.get("code"), None, "the list is read")
        exact(answer["support"]["skill"]["supported"], False, "skills are not declared")
        return {row["name"]: row["status"] for row in answer["extensions"]}

    def call(tool, args):
        return rpc_tool(rpc, tool, {"instance_ref": CHATGPT, **args}, timeout=100)["structuredContent"]

    def change(name, action="add", url=None, **more):
        server = {"server": {"url": url}} if url else {}
        answer = call("extension_set", {"change": action, "kind": "mcp", "name": name, **server, **more})
        if "results" in answer:  # a switch answers as a batch, even for one name
            exact(len(answer["results"]), 1, "one name gives one row")
            answer = answer["results"][0]
        return answer.get("code") or answer["outcome"], answer.get("changed"), answer

    exact(listed(), {"gptadmin": "installed", SAVED: "installed"}, "the list before")
    exact(change(SAVED, "enable")[:2], ("working", False), "a saved app by the name the account shows")
    exact(change("nobody", "enable")[0], "not_found_in_scope", "enable never creates an app")
    exact(change("Docs v2", url=OPEN)[0], "invalid_name", "a new app still takes an id for its name")
    exact(change("docs", url=OPEN)[:2], ("working", True), "a server without a login")
    exact(change("docs", "enable")[:2], ("working", False), "enable keeps the link made a moment ago")
    exact(change("docs", url=OPEN)[:2], ("working", False), "the same call again")
    exact(change("docs", url=LOGIN)[0], "name_taken", "another address under the same name")
    exact(change("bad", url="https://bad.fixture/mcp")[2]["error"], "The server is not safe", "the words of the site")

    outcome, changed, answer = change("private", url=LOGIN)
    exact((outcome, changed, answer["login"]["url"]), ("needs_login", True, "https://login.fixture/oauth/authorize"), "a server with a login")
    if "state" in json.dumps(answer):
        raise AssertionError("the answer carries the query of the login page")
    exact(change("private", url=LOGIN)[:2], ("needs_login", False), "the same call continues the login")
    exact(len(world.rows("connect")), 3, "enable asked nothing again for an app whose link the account keeps")
    continued = change("private", "enable")
    exact(continued[:2], ("needs_login", False), "enable continues the link that still needs the login")
    if "state" in json.dumps(continued[2]):
        raise AssertionError("the answer of enable carries the query of the login page")
    world.page(continued[2]["login"]["tabId"], SUBMIT)
    wait_for(lambda: world.rows("linked"))
    exact([row["right"] for row in world.rows("login")], [True], "the password was typed by the agent")
    exact(change("private", url=LOGIN)[:2], ("working", False), "after the login")

    exact(listed(), {"gptadmin": "installed", SAVED: "installed", "docs": "installed", "private": "installed"}, "the list after")
    exact(change("private", url=OPEN, force=True)[:2], ("working", True), "replaced by force")
    exact(len(world.rows("connect")), 5, "every question to connect is answered once")
    refused = change("docs", url="https://bad.fixture/mcp", force=True)
    exact(refused[:2], ("not_connected", True), "a refused replacement: the former app is gone")
    exact(change("docs", url=OPEN)[:2], ("working", True), "attached again")
    for name in ("docs", "private"):
        exact(change(name, "remove")[:2], ("removed", True), f"{name} removed")
    exact(change("docs", "remove")[:2], ("removed", False), "removed before")
    exact(change("local", url=None, server={"command": ["npx", "x"]})[0], "only_url_servers_supported", "a local program")
    exact(change("docs", url=OPEN, project="/srv/x")[0], "only_global_scope_supported", "a project")
    exact(listed(), {"gptadmin": "installed", SAVED: "installed"}, "nobody else's app was touched")
    exact([row["name"] for row in world.rows("create")], ["docs", "bad", "private", "private", "docs", "docs"], "one request for every app")
    return {"created": len(world.rows("create")), "deleted": len(world.rows("delete"))}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
