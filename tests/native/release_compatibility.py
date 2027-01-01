#!/usr/bin/env python3
"""Exercise released/current binaries in both directions inside disposable fixtures."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace

from mcp_external_blackbox import Client, Harness, OAuth, OWNER_SCOPE, consent_and_exchange


def contract(bridge):
    return json.loads(subprocess.check_output([bridge, "--contract"], timeout=20))


def resolves(schema, root):
    if not isinstance(schema, dict) or "$ref" not in schema:
        return schema
    ref = schema["$ref"]
    assert ref.startswith("#/"), ref
    for part in ref[2:].split("/"):
        root = root[part.replace("~1", "/").replace("~0", "~")]
    return root


def retains(old, new, old_root, new_root, path):
    old, new = resolves(old, old_root), resolves(new, new_root)
    if not isinstance(old, dict):
        return
    assert isinstance(new, dict), f"{path}: previous schema removed"
    # The current contract may wrap an existing shape in a union (for example
    # an explicitly requested compact result). Every old variant must survive.
    if variants := old.get("oneOf", old.get("anyOf")):
        for index, item in enumerate(variants):
            retains(item, new, old_root, new_root, f"{path}[{index}]")
        return
    if variants := new.get("oneOf", new.get("anyOf")):
        errors = []
        for item in variants:
            try:
                retains(old, item, old_root, new_root, path)
                return
            except AssertionError as error:
                errors.append(str(error))
        raise AssertionError(f"{path}: previous schema has no compatible variant ({'; '.join(errors)})")
    if "type" in old:
        old_types = old["type"] if isinstance(old["type"], list) else [old["type"]]
        new_types = new.get("type", [])
        new_types = new_types if isinstance(new_types, list) else [new_types]
        assert set(old_types) <= set(new_types), f"{path}: previous type removed"
    if "enum" in old and "enum" in new:
        assert all(value in new["enum"] for value in old["enum"]), f"{path}: previous enum value removed"
    for field, schema in old.get("properties", {}).items():
        assert field in new.get("properties", {}), f"{path}.{field}: previous field removed without a major bump"
        retains(schema, new["properties"][field], old_root, new_root, f"{path}.{field}")
    assert set(new.get("required", [])) <= set(old.get("required", [])), f"{path}: new required field"
    if "items" in old:
        retains(old["items"], new.get("items"), old_root, new_root, f"{path}[]")


def ahap_schema_check(old, new):
    # AHAP has its own lifecycle, independent of the product SemVer.
    same_major = old["ahapVersion"].split(".")[0] == new["ahapVersion"].split(".")[0]
    if not same_major:
        return False

    def compare(before, after, key):
        for direction in ("params", "result"):
            old_schema, new_schema = before[direction], after[direction]
            retains(old_schema, new_schema, old_schema, new_schema, f"{key}.{direction}")

    for lifecycle in ("initialize", "shutdown"):
        compare(old[lifecycle], new[lifecycle], lifecycle)
    for name in ("event", "error"):
        retains(old[name], new[name], old[name], new[name], name)
    for method, shape in old["methods"].items():
        assert method in new["methods"], f"{method}: previous method removed without a major bump"
        compare(shape, new["methods"][method], method)
    return True


def adapter_check(bridge, adapter, root):
    root.mkdir()
    config = root / "bridge.json"
    config.write_text(json.dumps({"adapters": [{
        "instance_id": "zcode-compat", "harness": "zcode", "executable": str(adapter),
        "cwd": str(root), "env": {
            "HOME": str(root), "AHAP_ZCODE_CWD": str(root), "AHAP_ZCODE_TRANSPORT": "official-server",
        },
    }]}))
    requests = [
        {"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}}},
        {"id": 2, "method": "tools/call", "params": {"name": "ahap_list_adapters"}},
        {"id": 3, "method": "tools/list", "params": {}},
    ]
    text = "".join(json.dumps({"jsonrpc": "2.0", **r}) + "\n" for r in requests)
    run = subprocess.run([bridge, "--config", config], input=text, text=True,
                         capture_output=True, check=True, timeout=60, env={**os.environ, "HOME": str(root)})
    answers = {row["id"]: row["result"] for row in map(json.loads, run.stdout.splitlines()) if "id" in row}
    row, = json.loads(answers[2]["content"][0]["text"])
    assert "listSessions" in row["capabilities"]["methods"], row
    assert len(answers[3]["tools"]) > 1, answers[3]


def peer_check(client, server, bootstrap, expect_version):
    args = SimpleNamespace(binary=server, bootstrap=bootstrap, keep=False,
                           protected_parent=str(Path.home() / ".cache"))
    harness = Harness(args)
    try:
        owner = harness.owner("compat", "compat-owner", "compat-session", "sso=compat").start()
        tokens, _ = consent_and_exchange(OAuth(Client(owner)), "ahc_preregistered",
                                         owner.redirect_uri, "compat", OWNER_SCOPE, owner.cookie)
        reply = subprocess.check_output([client, owner.origin + "/mcp"], text=True, timeout=40,
                                        env={**os.environ, "HERDER_COMPAT_TOKEN": tokens["access_token"]})
        if expect_version:
            report = json.loads(reply)["instances"][0]["herderPeer"]
            assert report["version"], report
            assert isinstance(report["protocolVersion"], str), report
            assert "discoverInstances" in report["capabilities"], report
    finally:
        harness.stop()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("released", "old-bridge", "old-peer", "new", "new-peer"):
        parser.add_argument("--" + name, type=lambda s: Path(s).resolve(), required=True)
    opt = parser.parse_args()
    new_bridge = opt.new / "herder_ahap_mcp"
    with tempfile.TemporaryDirectory(prefix="herder-release-compat-") as directory:
        root = Path(directory)
        if ahap_schema_check(contract(opt.old_bridge), contract(new_bridge)):
            adapter_check(new_bridge, opt.released / "herder_zcode_ahap", root / "released-adapter")
            adapter_check(opt.old_bridge, opt.new / "herder_zcode_ahap", root / "new-adapter")
            print("AHAP: same-major schemas retained; both cross-version directions passed", flush=True)
        else:
            print("AHAP: explicit major change; cross-major calls not required", flush=True)
        peer_check(opt.new_peer, opt.released / "herder-http", opt.released / "ahap-owner-bootstrap", False)
        peer_check(opt.old_peer, opt.new / "herder-http", opt.new / "ahap-owner-bootstrap", True)
        print("Peer discovery: both cross-version directions passed", flush=True)


if __name__ == "__main__":
    main()
