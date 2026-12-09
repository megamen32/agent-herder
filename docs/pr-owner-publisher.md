# Owner-only PR publisher

`herder-pr-publish` is a local Rust command for the owner-side integration of
the CodeRabbit repair workflow. It uses GitHub's HTTPS API directly, has no
HTTP/MCP handler, and is not invoked by the saved workflow. Keep automatic mode
disabled until the caller and isolated runner are integrated and verified.

Run the command as the owner in a process the worker cannot invoke or inspect.
Store the policy and token under an owner-controlled directory unavailable to
the worker (including its processes and filesystem identity). Private files
alone do not isolate processes that share the same Unix user. Use a separate
GitHub credential restricted to this repository, with Pull requests: read and
Contents: write, and no ruleset bypass. Never mount it in the worker or reuse
the webhook's read token.

The owner supplies a private absolute-path policy file. A policy authorizes one
repository, PR, branch, expected Git SHA, and an exact list of allowed files:

```json
{
  "repository": "owner/project",
  "repository_node_id": "GITHUB_REPOSITORY_NODE_ID",
  "pr": 17,
  "head_ref": "repair/topic",
  "expected_head_oid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "allowed_paths": ["src/parser.rs", "tests/parser.rs"],
  "token_file": "/owner/private/github-publish-token"
}
```

Only the bounded stdin document comes from the worker. Use ordinary base64 for
the entire desired regular file, or explicit `null` to delete an existing file.
There is no shell, unified-diff interpretation, rename command, or file input
path. Parent symlinks, submodules, directory replacements and non-regular file
modes are rejected against the immutable base tree. This publisher accepts only
ordinary `100644` files and fails closed if GitHub truncates the tree.

```sh
cargo build --locked --manifest-path crates/herder-http/Cargo.toml --bin herder-pr-publish
crates/herder-http/target/debug/herder-pr-publish /owner/private/pr-policy.json < changes.json
```

For example, `changes.json` can be
`[{"path":"src/parser.rs","contents_base64":"bmV3Cg=="}]`.

The command resolves the immutable repository and branch node IDs through
GitHub and checks that the PR points to that branch in the same repository.
Immediately before sending a mutation it rechecks the open, non-draft PR and
the exact branch tip. A single `createCommitOnBranch` carries
`expectedHeadOid`; GitHub compares and updates the **branch tip atomically**.
GitHub does not include PR open state in that transaction. A PR can close after
the last read while its branch SHA remains unchanged. This command does not
override GitHub rules or force-push.

An ambiguous mutation is never repeated in the same invocation. The command
reads back the tip and accepts a matching direct child of the original base
only if its operation marker, parent, exact file changes and blob contents
agree. Running again with the same inputs can return that receipt without a
second mutation. If the branch has advanced past that commit or readback is
unavailable, the command refuses to publish against a newer SHA. Reconcile the
original publication before authorizing a different base. Keep the receipt and
do not force-reset the branch to the authorized SHA to recover.
