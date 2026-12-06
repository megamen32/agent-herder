// Agent Herder workflow code-review-ci: acceptance of a branch before it merges.
// Save on the herder: MCP tool workflow, action save, name code-review-ci, source = this file.
// Run:  workflow run code-review-ci with args branch, worktree, check (the text of the live check, or skip), notes (optional facts for the workers).
// Wake: wait register of kind workflow_run for the run id wakes the lead's session when the run ends.
// Proven live 06.12.2026 11:45-12:08 on a comment-only branch: gate PASS, review APPROVE, verdict APPROVE.

// code-review-ci: gate, code review and (unless check = skip) one live check on an isolated dev instance, all on codex workers.
// args: { branch, worktree, check, notes } — every ask() starts a fresh session; the run returns a verdict the lead acts on.
export default async function main(args: any) {
  const branch = String(args.branch);
  const worktree = String(args.worktree);
  const check = String(args.check || "skip");
  const notes = String(args.notes || "").trim();
  const lead = notes ? " Notes from the lead, authoritative facts about this branch: " + notes : "";
  const common = "Repository Agent Herder (Rust). Branch " + branch + " in the worktree " + worktree + "; base origin/main. Every git and cargo command runs inside that worktree (cd there first); the checkout /home/roomhacker/agents-projects/agent-herder itself is not touched. Merge origin/main into the branch first (a merge, not a rebase); if the merge conflicts, stop and report the conflict. Run cargo with PATH containing ~/.cargo/bin, CARGO_BUILD_JOBS=4 and ulimit -v 16000000. Answer in English." + lead;
  const terra = [{ model: "gpt-6.1-terra", harness: "codex", retries: 2, backoffMs: 15000, timeoutMs: 2400000 }];
  const gateText = " Gate: cargo check --locked --manifest-path crates/herder/Cargo.toml --bins; cargo clippy --locked --manifest-path crates/herder/Cargo.toml --all-targets -- -D warnings (zero findings); cargo test --locked --manifest-path crates/herder/Cargo.toml --lib per the recipe in AGENTS.md of the repository. A test that fails in the full run and passes alone is load-flaky: rerun it alone and name it; it is not a failure. A test that fails alone is a failure unless the notes name it as a defect of main. Then the integration test targets under crates/herder/tests that the changed files are covered by (name them), each with cargo test --locked --manifest-path crates/herder/Cargo.toml --test <target>: when one fails, rerun its failed cases alone; a case that still fails alone counts against this branch only when it passes alone on origin/main (run it in a throwaway worktree of origin/main and remove that worktree); otherwise list it under 'red on main too'. Push the merged branch. Answer in under 14 lines: first line VERDICT: PASS or FAIL; then the result lines and anything that failed.";
  await phase("gate");
  let gate = String(await ask(common + gateText, { route: terra }));
  if (gate.indexOf("VERDICT:") < 0) {
    gate = String(await ask(common + " A previous gate worker ended its turn without a verdict. Its last words: " + gate.slice(0, 3000) + " Finish the gate yourself with the same commands, then answer in under 14 lines: first line VERDICT: PASS or FAIL; then the result lines and anything that failed.", { route: terra }));
  }
  await log(gate.slice(0, 1500));
  if (gate.indexOf("VERDICT: PASS") < 0) return { branch: branch, verdict: "REJECT", step: "gate", gate: gate.slice(0, 2000) };
  await phase("code review");
  const review = await ask(common + " Code review of this branch against origin/main: read git diff origin/main...HEAD and the files around it; look for real defects: wrong logic, lost validations, data loss, security, behaviour changes the branch did not set out to make, missing tests for new logic. Do not change code. A test that is red on origin/main too is not a finding against this branch. Answer in under 10 lines: first line VERDICT: APPROVE or REQUEST_CHANGES; then findings ordered by severity with file:line, or the word none.", { route: [{ model: "gpt-6.2-sol", harness: "codex", retries: 12, backoffMs: 90000, timeoutMs: 1500000 }] });
  await log(String(review).slice(0, 1500));
  if (String(review).indexOf("VERDICT: APPROVE") < 0) return { branch: branch, verdict: "REJECT", step: "review", gate: gate.slice(0, 1500), review: String(review).slice(0, 2500) };
  await phase("live check");
  if (check === "skip") return { branch: branch, verdict: "APPROVE", gate: gate.slice(0, 1500), review: String(review).slice(0, 1500), probe: "skipped" };
  const probe = await ask(common + " Live check on an isolated dev instance built from this branch, per docs/dev-instance.md: own CODEX_HOME and codex socket, own HERDER_LEASE_DIR, a profile without codex_recovery and codex_autopilot, a port outside the ephemeral range and not 18787, the target directory outside the tree; stop the instance afterwards and leave no processes. The check: " + check + " Answer in under 12 lines: first line VERDICT: PASS or FAIL; then what was observed with codes and timings.", { route: [{ model: "gpt-6.1-terra", harness: "codex", retries: 1, timeoutMs: 3000000 }] });
  await log(String(probe).slice(0, 1500));
  if (String(probe).indexOf("VERDICT: PASS") < 0) return { branch: branch, verdict: "REJECT", step: "probe", gate: gate.slice(0, 1200), review: String(review).slice(0, 1200), probe: String(probe).slice(0, 2500) };
  return { branch: branch, verdict: "APPROVE", gate: gate.slice(0, 1500), review: String(review).slice(0, 1500), probe: String(probe).slice(0, 1500) };
}
