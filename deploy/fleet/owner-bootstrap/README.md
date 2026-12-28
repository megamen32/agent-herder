# Fresh owner authority bootstrap

This CLI preserves the existing `ahap-owner-bootstrap` contract and provisions
one **new, isolated** owner authority with search schema v5. It does not install
Herder, launch a harness, send prompts, migrate a live database, or grant access
to existing sessions. Source was carried forward from the reviewed bootstrap;
the initializer and SQL migrations belong to the same checkout's Herder core.

The seed is not a synthetic QA profile or an authorization grant. Do not copy an
authority database to make one: its authority is bound to its original files.
Also, an owner profile's `restrict_cwd` restricts Herder's accepted working
directory selection; it is not an operating-system sandbox for the provider.
An isolated QA setup must use trusted fake providers and separately ensure they
cannot access or send real data.

Build from the repository root with the pinned Rust toolchain:

```sh
cargo build --locked --manifest-path deploy/fleet/owner-bootstrap/Cargo.toml --target-dir crates/herder/target
cargo build --locked --manifest-path crates/herder/Cargo.toml --bin herder_state_migrate --target-dir crates/herder/target
python3 deploy/fleet/owner-bootstrap/test_bootstrap.py crates/herder/target/debug/ahap-owner-bootstrap --migration-binary crates/herder/target/debug/herder_state_migrate
sha256sum crates/herder/target/debug/ahap-owner-bootstrap
```

The test script creates a private, disposable parent under the caller's home
directory by default. The parent is created with mode `0700`; this is required
because the bootstrap rejects any group/other-writable ancestor. A custom
`--temp-parent` is supported when that parent and all of its ancestors satisfy
the same trust policy. The test checks schema v5, initialized authority, empty
search tables, file modes and duplicate refusal with unchanged file bytes,
inodes and modification times. It also checks pre-existing authority, symlinks,
unsafe permissions and invalid paths. With `--migration-binary`, it also creates
an exact disposable v4 authority and exercises the real upgrade command,
verifies retained legacy search, repeats the command without changing file
bytes/inodes/mtimes, and verifies rejection of a wrong authority generation.
It does not use a runtime owner home.

For provisioning, the caller supplies an existing absolute canonical directory
named `herder-owner-home`, owned by the caller with mode `0700`. All ancestors
must be directories owned by the caller or root and not group/other writable.
Symlink components are rejected. In particular, `/tmp` is not a protected
ancestor. Run only against a newly prepared isolated home:

```text
ahap-owner-bootstrap /protected/path/herder-owner-home
```

Success prints one JSON object with the unchanged keys:

```json
{"database":"/protected/path/herder-owner-home/authority/state.db","gate":"/protected/path/herder-owner-home/authority/gate","generation":"ahap-owner-...","profile_seed":"/protected/path/herder-owner-home/authority/seed.json"}
```

The same JSON is saved as private `authority/seed.json`; it is a seed for the
integrator's owner profile, not a complete harness profile.

The CLI exclusively creates `authority/` before any database write and pins its
fresh gate. It uses `Writer::create_file`, the existing v1→v2 and v2→v3 SQL,
`Writer::initialize_fresh_stop_authority`, then
`Writer::migrate_search_v4(&pin)` and `Writer::migrate_search_v5(&pin)` before
releasing the pin. Each migration consumes the previous-version writer; the
bootstrap reopens between upgrades to obtain the current writer fence. The v5
corpus stores messages once and uses Unicode and trigram FTS views over those
same rows.

An existing `authority/` causes refusal before opening its files; a duplicate
invocation never overwrites state. Failures after initial directory creation
leave the partial authority for inspection and do not print a successful seed.
Do not retry or remove an existing authority automatically. This tool is for
fresh provisioning only, not recovery or adoption of existing state.

## Explicit upgrade of an existing search authority

Session reads never change the schema. After separately authorizing maintenance
of an existing v4 owner authority, use the matching candidate's command:

```text
herder_state_migrate upgrade-search --trusted-owner-profile /protected/path/profile.json
```

The command acquires the existing authority gate, validates the profile's
generation and pinned file identities, and atomically upgrades the exact v4
schema to v5. It preserves cached v4 documents as legacy rows so global search
continues working before normalized messages are observed. Legacy rows are
excluded from message search and last-assistant reads. Already-v5 invocations
return `changed:false`; unsupported versions and mismatched authorities fail.
No database is migrated by building or running the fresh bootstrap tests.
