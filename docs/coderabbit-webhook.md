# Enable the CodeRabbit PR finding webhook

Agent Herder's existing `POST /hooks/github` can start the saved `coderabbit-fix`
workflow. Its `triggers` stay `null`. The admission path accepts only signed
`pull_request_review_comment.created` deliveries from `coderabbitai[bot]`
(GitHub user ID `136622811`). It looks up the open, non-draft, same-repository
PR and checks the top-level finding and any disposition replies through GitHub.
Only the repository, PR number, verified head ref, finding ID, and locally
configured worktree and gate are passed to the workflow.
Signed review-comment events outside this path keep their existing generic
webhook dispatch.

## Enable on server-100

1. Pass `code-review-ci` and merge through the normal protected PR path. Export
   the configured primary owner's `workflow_get` result for `coderabbit-fix` to
   a private file. Keep its exact `name`, `source`, and `triggers` for
   `workflow_save` on rollback. Confirm the same owner is the HTTP ingress's
   primary owner; the webhook does not select an owner from the payload.
2. With the primary owner's `workflow_save`, save the reviewed
   [`deploy/workflows/coderabbit-fix.ts`](../deploy/workflows/coderabbit-fix.ts)
   as `name: "coderabbit-fix"` with `triggers: null`. Read back those exact
   fields with `workflow_get` before opening ingress. The webhook path refuses
   the old unscoped source. Automatic runs recheck and handle only their
   verified comment ID; manual runs still handle the whole PR. Both keep the
   existing fix, gate, review and reply phases. The workflow does not merge.
3. Give the service user a dedicated repair worktree and create three private
   files (mode `0600`, under an owner-controlled directory): a random webhook
   secret with no trailing newline, a separate fine-grained GitHub credential
   with **Pull requests: Read** for this one repository, and the configuration
   below. The lookup credential is not the workflow agent's GitHub credential.

   ```json
   {
     "repo": "megamen32/agent-herder",
     "repository_id": 1298752097,
     "reply_author_id": 123456789,
     "worktree": "/absolute/path/to/dedicated-repair-worktree",
     "gate": "the reviewed Agent Herder branch validation commands",
     "token_file": "/absolute/path/to/github-pull-requests-read-token"
   }
   ```

   Replace `reply_author_id` with the numeric GitHub ID of the account the
   workflow uses to post replies (`gh api user --jq .id` as that account).
   Only that author or the verified CodeRabbit bot can close a finding by reply.

4. In the existing `agent-herder.service` user unit, set
   `AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE` to the webhook secret file and
   `AGENT_HERDER_CODERABBIT_CONFIG_FILE` to the config file. Set `gate` to the
   actual commands approved for this repository. Deploy the reviewed binary
   and both environment settings together with the existing
   [server-100 service cutover and rollback procedure](handoff-20261206/RUNBOOK-1.md).
   Record the active binary and previous service drop-in before the cutover;
   use the existing single `agent-herder.service` restart. Before cutover,
   drain older manual repair workers on the configured worktree. Preserve the owner
   profiles, loopback listener and MCP OAuth settings. Skip the optional
   `fixture_api` setting: it is only available to debug builds.
5. In managed HTTPS ingress, route only `POST /hooks/github` on
   `https://agent.bezrabotnyi.com` to the existing Herder HTTP listener. Check an
   unsigned POST returns `401`. Then in **megamen32/agent-herder → Settings →
   Webhooks**, configure that URL, content type `application/json`, the same
   webhook secret, SSL verification on, and **Pull request review comments** as
   the only subscription. Enable the webhook last. The next naturally occurring
   eligible finding is the live acceptance: match its delivery to the `202`
   response and the durable `workflow_status` receipt, then check the normal
   gate, review verdict and reply. Do not post a live test comment.

An active repair holds both the PR and configured worktree identity against competing
`coderabbit-fix` runs. A distinct eligible delivery returns `202` with a
persistent queued run; it starts after the active repair without redelivery,
including after a service restart. The workflow rechecks the exact finding
when it starts and skips it if it is no longer outstanding. A replay returns
the existing run without repeating its effects. Stopping an activated repair
cancels automatic runs already queued behind it. A write step is dispatched
once to one local Codex worker. Stop or workflow failure does not release its
PR or worktree until the native reader confirms completion or a terminal
turn for that exact delivery; future findings
remain queued while that effect is uncertain. Check the worker and delivery
evidence when completion cannot be confirmed.

## Roll back

1. Disable the GitHub webhook first and remove the public `/hooks/github`
   forwarding rule added for it. Inspect already-admitted runs and native child
   sessions separately; use `workflow_cancel` on queued automatic runs you do
   not want to start. Before rolling back the binary, use `workflow_status` to
   verify each requested cancellation is terminal `cancelled`, and verify any
   already-started write worker has stopped. Removing ingress alone does not
   cancel work. Never let a previous binary open a store with pending `cancelling`.
2. Remove `AGENT_HERDER_CODERABBIT_CONFIG_FILE` from the service settings and
   restore the previous secret-file settings. Apply this through the same single
   service cutover; if reverting the binary, restore the previous release and
   drop-in in that operation. Preserve the workflow job store.
3. Restore the exact exported `coderabbit-fix` source and triggers via
   `workflow_save`. Read it back, verify the manual workflow is available and
   verify GitHub shows the webhook inactive. Revoke the dedicated read credential
   and webhook secret if the integration is being removed permanently.
