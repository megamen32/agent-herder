# Isolated QA profile kit

Build `ahap-owner-bootstrap` using `owner-bootstrap/README.md`. Create a new kit
under an existing absolute, canonical, protected directory (never `/tmp`):

```sh
python3 deploy/fleet/qa_profile_kit.py create \
  --bootstrap /absolute/path/to/ahap-owner-bootstrap \
  --parent /protected/qa-parent --principal qa-owner
```

The JSON output identifies the new root, two inactive profiles and cleanup
manifest. The principal must be a non-secret identifier. Optional `--codex-port`
and `--opencode-port` configure loopback URLs only; no model server is started.
Both providers are fake fixtures, not production accounts. The Codex fixture
implements the minimal app-server protocol; the OpenCode fixture is an AHAP
script. `restrict_cwd` limits Herder's accepted working directory, not OS access.
Creation failures retain the new root for inspection; never retry in that root.

After independently verifying that the profiles are detached and all consumers
are stopped, provide the current node configuration and explicit proof:

```sh
python3 deploy/fleet/qa_profile_kit.py cleanup --manifest /protected/qa-parent/herder-qa-.../cleanup.json \
  --detached-proof detached --active-config /path/to/current-node-config
```

The proof is the caller's assertion, not automatic process discovery. Cleanup
refuses a referenced root or profile, an altered manifest, or symlinks in the
root; it removes only that root. The supplied configuration must include every
active profile reference; checking a partial or stale config is unsafe.

Run tests with `python3 -m unittest deploy/fleet/test_qa_profile_kit.py`. The
default private test parent is below `~/.local/state`; if an ancestor is not
protected, set `QA_TEST_PARENT` to an existing protected directory instead.
