// Agent Herder workflow claude-daily-analysis.
// Save with workflow_save (name claude-daily-analysis, keep_days 0).
// The existing scheduler admits a durable run once per cron occurrence.
export const on = { cron: "0 6 * * *" };

const operations = {
  input: "claude-daily-analysis.v1.input",
  prepare: "claude-daily-analysis.v1.prepare",
  roleResult: "claude-daily-analysis.v1.role-result",
  assessmentPrompt: "claude-daily-analysis.v1.assessment-prompt",
  report: "claude-daily-analysis.v1.report",
  logLine: "claude-daily-analysis.v1.log-line",
  logFailed: "claude-daily-analysis.v1.log-failed",
};

async function publish(report: any) {
  try {
    await log(await rust(operations.logLine, { report }));
    return report;
  } catch {
    return rust(operations.logFailed, { report });
  }
}

async function askRole(role: "gpt" | "claude", request: any) {
  let answer: unknown;
  let ok = false;
  try {
    answer = await ask(request.prompt, request.options);
    ok = true;
  } catch {
    // The Rust report helper records only a fixed failure, never provider text.
  }
  return rust(operations.roleResult, { role, ok, answer });
}

export default async function main(args: any = {}) {
  const input: any = await rust(operations.input, { args });
  if (!input.needs_config) return publish(input.report);

  let config: unknown;
  let configFailed = false;
  try {
    config = await state.get("config");
  } catch {
    configFailed = true;
  }
  const prepared: any = await rust(operations.prepare, { input, config, config_failed: configFailed });
  if (!prepared.ready) return publish(prepared.report);

  const worker: any = await askRole("gpt", prepared.worker);
  const assessmentPrompt: any = await rust(operations.assessmentPrompt, { worker: worker.text });
  const assessment: any = await askRole("claude", {
    prompt: assessmentPrompt.prompt,
    options: prepared.assessor_options,
  });
  const report: any = await rust(operations.report, {
    focus: prepared.focus,
    worker,
    assessment,
  });
  return publish(report);
}
