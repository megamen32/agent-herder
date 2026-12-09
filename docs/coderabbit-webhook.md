# CodeRabbit signed repair jobs

Automatic repair is off by default. Keep the GitHub webhook and public ingress
disabled for a candidate deployment. Without an owner-provisioned
`AGENT_HERDER_CODERABBIT_ISOLATED_CONFIG_FILE`, eligible signed jobs return 503
and no native worker starts. Existing generic webhook routing and manual
`coderabbit-fix` runs continue to use their existing paths. Keep the manual
workflow's `triggers` set to `null`.

The signed route accepts a top-level `pull_request_review_comment.created` by
the verified CodeRabbit bot. It reads the finding and the open, non-draft,
same-repository PR from GitHub using a read-only token, and pins the repository
node ID, PR, branch, and exact head SHA. Webhook comment text is never used.
The existing webhook configuration names the numeric repository and trusted
reply author, an owner-managed local Git worktree with the pinned object
already present, and the private read-token file. The legacy `gate` field is
retained for compatibility; the automatic gate comes from the isolated config.

## Owner configuration contract

Provision the following separately from the worker, in an owner-controlled
directory. This is a configuration contract, not an activation procedure.

```json
{
  "launcher": ["/absolute/owner-controlled/isolated-launcher"],
  "publisher": "/absolute/owner-controlled/herder-pr-publish",
  "policy_file": "/absolute/owner-private/pr-policy.json",
  "gate": ["/usr/bin/make", "focused-check"]
}
```

The private config file is mode `0600`. The launcher starts `herder-pr-worker
CODEX_ELF MODEL` in a distinct loopback-only network namespace with a private
model relay (`HERDER_PR_WORKER_MODEL_URL=http://127.0.0.1:PORT/v1`). Its stdin
is the bounded Git object snapshot and task; its stdout is patch JSON only.
The launcher is trusted owner code. The native worker refuses the owner's
network namespace and a credential-reading Codex wrapper. Use the existing
native fixture launcher for acceptance; its model is synthetic and it is not
a production relay. Keep owner policy, tokens, Git metadata, sockets and
publisher invocation authority outside the worker's mounts and process scope.

The independently provisioned [publisher policy](pr-owner-publisher.md) binds
one repository, PR, branch, head SHA and exact file allowlist. It must match
the admitted event and remain unchanged through the write permit. The draft
and configured gate run in the disposable native sandbox; place test artifacts
in `/scratch`. The owner checks the patch size, modes and paths before invoking
the publisher; the publisher independently verifies GitHub's immutable tree
and target. It is the only GitHub writer. Automatic repair does not post review
replies, merge, or rewrite branches.

## Queue and STOP

The durable signed queue serializes repairs for the same PR or worktree. A
redelivery returns the original job. A stopped active repair cancels the
automatic jobs already queued behind it. The publisher asks the owner for a
private one-shot permit after its read-only checks, immediately before the
mutation. STOP and the permit are serialized under the job registry lock.
After the permit is sent, an in-flight CAS can still land; the job keeps its
scope fenced until confirmed. An unconfirmed write is never replayed by the
queue. The private attempt directory from the job record retains the exact
policy and patch for reconciliation. The owner must reconcile the original
authorization and branch state before lifting the fence. GitHub's CAS binds the branch head, not PR open
state; the publisher checks the latter independently immediately beforehand.

See [native tests](../tests/native/README.md) for the signed HTTP fixture.
