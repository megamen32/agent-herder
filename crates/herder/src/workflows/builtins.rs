use super::*;

/// Built-in definitions own this prefix; saved definitions never use it.
pub(super) const BUILTIN_PREFIX: &str = "example.";

const API_NOTES: &str = r#"// Workflow sandbox API: generated from the engine facade. `workflow_get` with name example.api returns this text.
// Workflow tools are served by any owner running a workflow engine. Pass instance_ref to select it.
//
// A workflow is TypeScript and its default export is the entry point:
//   export default async function main(args) { /* ... */ return result; }
// - args is the `args` object of `workflow_run`, or the webhook event of a triggered run.
// - The return value is the run result, read with `workflow_status`: run.result. A main without
//   return completes with null; a thrown error fails the run and lands in run.error.
// - Every call below is journaled by its position in the call order. After a restart the run replays
//   the journal and only missing calls execute, so keep the call order stable and branch on journaled
//   values rather than on anything external.
// - step(name, {deps}, fn) journals a named unit and gives fn a scoped facade `s`; use only s.* calls
//   inside the body. A changed dependency hash reruns that step. workflow_resume keeps completed work;
//   replay still requires the same call order, including Promise.all sibling positions.
// - For concurrent fan-out use Promise.all over task factories; there is no parallel() helper:
//     const tasks = [() => ask("inspect A"), () => ask("inspect B")];
//     const results = await Promise.all(tasks.map(task => task()));
//   Keep the factory order stable because replay identifies calls by their order.
// - log(), phase(), and report() entries are read from run.metadata.events; status exposes last_report.
// - artifact(id, content, options) attaches markdown or JSON to run.result.artifacts; large content
//   is kept in the run directory. workflow artifact returns the complete content.
// - The same name and args return the existing run instead of starting another.
// Limits: one mcp() call is 30 s and 64 KiB of output; an agent answer is dispatched at most five
//   times. CPU execution has no default limit; optionally set limits.cpuMs on workflow_run
//   or export const limits = { cpuMs: ... } from the workflow.
// Cancelling a run interrupts its synchronous script and requests a stop for each open child session.
//   The cancellation events record the outcome of each stop request.
// Reading outside the sandbox:
// - git({ op: "pull", url }) reads https://github.com/OWNER/REPO/pull/N through signed-in gh.
//   Returns url, state, draft, branch, mergeable and checks (passed count, failed names with detailsUrl, pending names).
// - git({ op: "branches", path, main }) lists the branches of a repository on this host. It only
//   reads, the host assembles every git argument, and one call is limited to 20 s.
// - git({ op: "diff", path, base, head, files, max_bytes }) returns bounded diff hunks and file statistics.
// - review({ path, base, head, focus, acceptance, mode }) performs a structured bounded or full review through gpt-6.2-sol.
// - ask(prompt, { effort, schema }) uses model-family effort defaults and validates structured answers.
//   Codex receives outputSchema; other harnesses receive the schema in the prompt. Invalid answers get
//   at most two same-session corrections before the route falls back.
// - herder(tool, args) reads herder's own data in the host process under the caller's rights, for
//   example herder("session_list", {}). Only operations that read are accepted,
//   plus goal_set, mailbox_join and mailbox_post with a nonce; 20 s.
// Native exec() uses the owner's existing local Rust process runtime, without GPTAdmin or AI sessions.
// It requires trusted owner policy and an unprivileged user. argv is passed literally; request a shell
// explicitly when needed. Nonzero exit codes resolve normally; configuration/launch failures reject
// with error.code. A restarted run observes the original execution or reports exec_reconcile_required.
// Defaults are 120 s, a 60 min maximum, 64 KiB combined output, 1 MiB stdin, 4 processes/run and 8/owner.
// Configuration may impose tighter limits. Keep concurrent invocation order stable; changed parameters
// at an existing journal position are rejected. Cancellation waits for the owned process tree to stop.
// Resource waits require an explicitly attached transport; resource triggers are not implemented.
// Built-in examples, source included in `workflow_get`: example.lead-branch-debt and
//   example.lead-sessions-stalled.
// Definitions named `example.*` are built into the binary and listed with builtin: true."#;

pub(super) fn builtin_workflows() -> Vec<WorkflowDefinition> {
    vec![
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}api"),
            source: format!(
                "{API_NOTES}\n{FACADE_DTS}\nexport default async function main() {{\n  return \"Workflow sandbox API: read the declarations and notes in this source.\";\n}}"
            ),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
            keep_days: Some(0),
            used_at_ms: None,
        },
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}lead-branch-debt"),
            source: include_str!("../../workflows/lead-branch-debt.ts").into(),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
            keep_days: Some(0),
            used_at_ms: None,
        },
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}lead-sessions-stalled"),
            source: include_str!("../../workflows/lead-sessions-stalled.ts").into(),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
            keep_days: Some(0),
            used_at_ms: None,
        },
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}bezbrowser-inbox"),
            source: include_str!("../../workflows/bezbrowser-inbox.ts").into(),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
            keep_days: Some(0),
            used_at_ms: None,
        },
        WorkflowDefinition {
            name: format!("{BUILTIN_PREFIX}hand-out"),
            source: include_str!("../../workflows/hand-out.ts").into(),
            triggers: None,
            revision: 1,
            updated_at_ms: 0,
            builtin: true,
            keep_days: Some(0),
            used_at_ms: None,
        },
    ]
}

