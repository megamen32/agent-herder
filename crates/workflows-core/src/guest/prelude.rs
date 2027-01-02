/// Guest-side facade. `__TOOL_OWNERS__` is replaced with the host list from [`super::ReplayInput`].
pub const PRELUDE: &str = r#"
const __sequence = { value: 0 };
const __orderedResolutions = [];
globalThis.__resolveNextSettlement = () => {
  if (!__orderedResolutions.length) return false;
  __orderedResolutions.sort((left, right) => left.order - right.order);
  __orderedResolutions.shift().settle();
  return true;
};
const __c = (kind, args, key = `${__sequence.value++}:${kind}`) => {
  const raw = JSON.parse(__call(key, kind, JSON.stringify(args)));
  if (raw.done) {
    if (raw.ordered || kind === "exec") return new Promise((resolve, reject) => {
      __orderedResolutions.push({ order: raw.resolutionOrder, settle: () => {
        if (raw.ok !== false) { resolve(raw.value); return; }
        if (kind !== "exec") { reject(raw.error); return; }
        const details = typeof raw.error === "object" && raw.error !== null ? raw.error : { code: "exec_reconcile_required", message: String(raw.error) };
        reject(Object.assign(new Error(details.message), details));
      }});
    });
    return raw.ok === false ? Promise.reject(raw.error) : Promise.resolve(raw.value);
  }
  return new Promise(() => {});
};
__c.__key = kind => `${__sequence.value++}:${kind}`;
const __canonical = value => {
  if (Array.isArray(value)) return `[${value.map(__canonical).join(",")}]`;
  if (value && typeof value === "object") return `{${Object.keys(value).sort().map(key => `${JSON.stringify(key)}:${__canonical(value[key])}`).join(",")}}`;
  return JSON.stringify(value);
};
const __stepOccurrences = new Map();
const __encodeStepName = name => !__encodedStepNames ? String(name) : encodeURIComponent(name).replace(/%20/g, " ").replace(/[!'()*~]/g, character => "%" + character.charCodeAt(0).toString(16).toUpperCase());
globalThis.REVIEW_SCHEMA = {
  type: "object",
  additionalProperties: false,
  required: ["verdict", "findings"],
  properties: {
    verdict: { enum: ["approve", "request_changes"] },
    findings: {
      type: "array",
      items: {
        type: "object",
        additionalProperties: false,
        required: ["file", "line", "severity", "message", "fix"],
        properties: {
          file: { type: "string" },
          line: { type: "integer", minimum: 1 },
          severity: { enum: ["blocker", "major", "minor"] },
          message: { type: "string" },
          fix: { type: "string" }
        }
      }
    }
  }
};
const retry = async (count, fn) => {
  let last;
  for (let attempt = 0; attempt < count; attempt++) {
    try { return await fn(attempt); } catch (error) { last = error; }
  }
  throw last;
};
const fallback = async (...fns) => {
  let last;
  for (const fn of fns) {
    try { return await fn(); } catch (error) { last = error; }
  }
  throw last;
};
const __ask = async (call, prompt, options = {}, schemaConstraint) => {
  const askKey = __stableAskKeys ? call.__key("agent.ask") : null;
  const steps = options.route && options.route.length ? options.route : [options];
  const mutating = options.mutating === true;
  const route = mutating ? steps.slice(0, 1) : steps;
  let previous = null;
  let lastError;
  let resetsAt;
  // A deadline belongs to the exact place that reported it, not to the last error.
  const quotaResets = [];
  let routeUnavailable = true;
  const guarded = options.onlyUnsent === true;
  // Every failure so far proven not sent (the engine says so): the caller may start it again.
  // `busy`: and the last place was given up because its node stayed busy.
  let everyUnsent = true;
  let lastBusy = false;
  const failed = () => Object.assign(new Error(lastError), guarded || everyUnsent ? {unsent:true} : {},
    everyUnsent && lastBusy ? {busy:true} : {}, resetsAt === undefined ? {} : {resetsAt}, {tried, quotaResets, routeUnavailable});
  // What each place answered last, for whoever reports the failure.
  const tried = [];
  const legacyErrors = [];
  for (const [index, step] of route.entries()) {
    for (let attempt = 1; ; attempt++) {
      const key = askKey === null
        ? call.__key("agent.ask")
        : index === 0 && attempt === 1 ? askKey : `${askKey}:${index}:${attempt}`;
      try {
        const value = await call("agent.ask", {
          harness: step.harness ?? null, model: step.model ?? null, instance: step.instance ?? null,
          cwd: step.cwd ?? null, prompt, timeout_ms: mutating ? null : step.timeoutMs ?? options.timeoutMs ?? null,
          max_ms: mutating ? null : step.maxMs ?? options.maxMs ?? null, effort: step.effort ?? options.effort ?? null,
          options_effort: options.effort ?? null, schema: options.schema ?? null, schema_constraint: schemaConstraint,
          questions: options.questions ?? null,
          ...(options.coordinatorTopic ? { coordinator_topic: options.coordinatorTopic } : {}),
          schema_retries: step.schemaRetries ?? options.schemaRetries ?? 2,
          retries: step.retries ?? options.retries ?? null, backoff_ms: step.backoffMs ?? options.backoffMs ?? null,
          attempt, has_fallback: index + 1 < route.length, continue_key: previous,
          release_long_quota: options.releaseLongQuota === true,
          ...(options.routeQuota === true ? {route_quota: true} : {}),
          ...(mutating ? { mutating: true } : {}),
          ...(options.session ? { session: options.session } : {})
        }, key);
        if (legacyErrors.length) await call("log", { value: { ask: "recovered", instance: step.instance ?? null, model: step.model ?? null, attempt, after: legacyErrors } });
        return value;
      } catch (error) {
        previous = key;
        lastError = String(error);
        if (!lastError.startsWith("workflow_ask:")) everyUnsent = lastBusy = routeUnavailable = false;
        if (lastError.startsWith("workflow_ask:")) {
          const failure = JSON.parse(lastError.slice("workflow_ask:".length));
          lastError = failure.error;
          resetsAt = failure.resetsAt;
          everyUnsent = everyUnsent && failure.unsent === true;
          lastBusy = failure.busy === true;
          if (failure.action !== "retry") tried.push(`${[step.instance, step.model].filter(Boolean).join("/") || "default"}: ${lastError}`);
          if (mutating) throw new Error(lastError);
          if (guarded && failure.unsent !== true) throw new Error(lastError);
          const quota = failure.quota === true || (failure.action === "fallback" && Number.isSafeInteger(failure.resetsAt));
          routeUnavailable = routeUnavailable && (quota || failure.unsent === true);
          if (failure.action === "retry") continue;
          if (failure.action === "fallback" && quota && Number.isSafeInteger(failure.resetsAt)) {
            quotaResets.push({place: {instance: step.instance, model: step.model}, until: failure.resetsAt});
          }
          if (failure.action === "fail") throw failed();
          if (failure.action === "model_fallback" && !/^gpt-/i.test(route[index + 1]?.model ?? "")) throw failed();
        } else if (guarded) {
          throw new Error(lastError);
        } else if (askKey === null) {
          // Raw errors predate stable keys and consumed sleep/log journal entries.
          previous = null;
          legacyErrors.push(`${step.instance ? step.instance + "/" : ""}${step.model ?? "default"}#${attempt}: ${lastError}`);
          if (!mutating && attempt <= (step.retries ?? options.retries ?? 0)) {
            const backoffMs = step.backoffMs ?? options.backoffMs ?? 0;
            if (backoffMs > 0) await call("sleep", { value: backoffMs * attempt });
            continue;
          }
        } else if (mutating || !lastError.startsWith("schema")) {
          throw new Error(lastError);
        }
        break;
      }
    }
  }
  if (guarded && lastError !== undefined) throw failed();
  throw legacyErrors.length ? new Error(`ask failed on every route step: ${legacyErrors.join("; ")}`) : failed();
};
const __onCut = options => options && options.onCut ? { onCut: options.onCut } : {};
const makeFacade = call => {
  const facade = {};
  facade.ask = (prompt, options = {}, schemaConstraint) => __ask(call, prompt, options, schemaConstraint);
  facade.agent = (harness, model) => ({ ask: (prompt, options = {}) => __TOOL_OWNERS__.includes(harness) && (options.tools || options.finalSchema) ? call("agent.ask", { harness, model, prompt, options }) : facade.ask(prompt, { ...options, harness, model }) });
  facade.sleep = value => call("sleep", { value });
  facade.wait = condition => call("wait", condition);
  facade.mcp = (target, tool, args, options) => call("mcp", { target, tool, args, ...__onCut(options) });
  facade.exec = options => {
    try { return call("exec", options === undefined ? null : options); }
    catch (_) { return Promise.reject(Object.assign(new Error("exec options must be JSON values"), { code: "exec_invalid_arguments" })); }
  };
  facade.git = operation => call("git", operation);
  facade.herder = (tool, args, options) => call("herder", {
    tool, args, ...__onCut(options), ...(options?.select === undefined ? {} : { select: options.select }),
  });
  facade.http = request => call("http", request);
  facade.browser = (target, tool, args) => call("browser", { target, tool, args });
  facade.state = {
    get: key => call("state.get", { key }),
    list: () => call("state.list", {}),
    set: (key, value, options = {}) => call("state.set", { key, value, ...options }),
    delete: (key, revision) => call("state.delete", { key, revision }),
  };
  facade.deliver = value => call("deliver", value);
  facade.callback = (sessionId, text, options) => call("callback", { sessionId, text, ...__onCut(options) });
  facade.now = () => call("now", {});
  facade.decide = (name, args) => call("decide", { name, args });
  facade.autopilot = () => call("autopilot.tick", {});
  facade.autopilotRun = args => call("autopilot.run", args);
  facade.log = value => call("log", { value });
  facade.report = value => call("report", { value });
  facade.phase = value => call("phase", { value });
  facade.artifact = (id, content, options) => call("artifact", { id, content, options });
  facade.step = (name, options, fn) => __step(call, name, options, fn);
  return facade;
};
const __step = async (parentCall, name, options, fn) => {
  if (typeof options === "function") { fn = options; options = {}; }
  const encodedName = __encodeStepName(name);
  const occurrenceScope = `${parentCall.__stepKey ?? ""}/${encodedName}`;
  const occurrence = (__stepOccurrences.get(occurrenceScope) ?? 0) + 1;
  __stepOccurrences.set(occurrenceScope, occurrence);
  const hash = options && Object.prototype.hasOwnProperty.call(options, "deps") ? __hash(__canonical(options.deps)) : "-";
  const stepKey = `${parentCall.__stepKey ? parentCall.__stepKey + "/" : ""}step:${encodedName}#${occurrence}@${hash}`;
  let sequence = 0;
  const scopedCall = (kind, args, key = `${stepKey}/${sequence++}:${kind}`) => parentCall(kind, args, key);
  scopedCall.__key = kind => `${stepKey}/${sequence++}:${kind}`;
  scopedCall.__stepKey = stepKey;
  const replay = JSON.parse(__lookup(stepKey));
  if (replay.done) {
    if (replay.ordered) return parentCall("step", {}, stepKey);
    return replay.ok === false ? Promise.reject(replay.error) : replay.undefined === true ? undefined : replay.value;
  }
  const value = await fn(makeFacade(scopedCall));
  return scopedCall("step", value === undefined ? { undefined: true } : { value }, stepKey).then(() => value);
};
const __global = makeFacade(__c);
const { agent, sleep, wait, mcp, exec, git, herder, http, browser, state, deliver, callback, now, decide, log, report, phase, artifact, ask, autopilot, autopilotRun } = __global;
const step = (name, options, fn) => __step(__c, name, options, fn);
const mergeReviews = reviews => {
  const findings = reviews.flatMap(review => review.findings || []);
  const requestsChanges = reviews.some(review => review.verdict === "request_changes");
  return { verdict: findings.length || requestsChanges ? "request_changes" : "approve", findings };
};
const REVIEW_SCHEMA = {
  type: "object",
  additionalProperties: false,
  required: ["verdict", "findings"],
  properties: {
    verdict: { enum: ["approve", "request_changes"] },
    findings: {
      type: "array",
      items: {
        type: "object",
        additionalProperties: false,
        required: ["file", "line", "severity", "message", "fix"],
        properties: {
          file: { type: "string" },
          line: { type: "integer" },
          severity: { enum: ["blocker", "major", "minor"] },
          message: { type: "string" },
          fix: { type: "string" }
        }
      }
    }
  }
};
const review = async ({ path, base, head, files, focus, acceptance, route, schema, mode = "bounded" }) => {
  if (mode !== "bounded" && mode !== "full") throw new Error(`unsupported review mode: ${mode}`);
  const selected = files && files.length ? files : undefined;
  const diff = await git({ op: "diff", path, base, head, files: selected, max_bytes: 120000, full: mode === "full" });
  const reviewRoute = (route ?? [{ model: "gpt-6.2-sol" }]).map(step =>
    mode === "full" && step.effort == null ? { ...step, effort: "high" } : step
  );
  const additionalConstraints = schema == null ? "" : ` Also satisfy these constraints: ${JSON.stringify(schema)}`;
  const askOne = async part => {
    if (part.truncated) {
      throw new Error(`${mode} review input is truncated for ${part.files.map(file => file.path).join(", ")}`);
    }
    const result = await ask(
      `Worktree: ${path}\nReview ONLY these ${mode === "full" ? "touched files" : "diff hunks"}: ${part.files.map(file => file.path).join(", ")}\n\n${part.diff}\n\nFocus: ${focus}\nAcceptance: ${acceptance}\nDo not change anything or explore other files. You may open only the listed files for context. Return the review schema object.${additionalConstraints}`,
      { schema: globalThis.REVIEW_SCHEMA, route: reviewRoute.map(step =>
        step.cwd == null && step.instance == null ? { ...step, cwd: path } : step
      ) },
      schema ?? undefined
    );
    const allowed = new Set(part.files.map(file => file.path));
    const dropped = result.findings.filter(finding => !allowed.has(finding.file));
    if (dropped.length) await log({ review: "dropped_out_of_scope_findings", files: dropped.map(finding => finding.file) });
    const findings = result.findings.filter(finding => allowed.has(finding.file));
    return {
      verdict: result.verdict === "request_changes" || findings.length ? "request_changes" : "approve",
      findings,
    };
  };
  if (!diff.truncated) return askOne(diff);
  const parts = [];
  for (const file of diff.files) {
    const part = await git({ op: "diff", path, base: diff.base_commit, head: diff.head_commit, files: [file.path], max_bytes: 120000, full: mode === "full" });
    parts.push({ files: [file], diff: part.diff, truncated: part.truncated });
  }
  return mergeReviews(await Promise.all(parts.map(askOne)));
};
globalThis.Date = undefined;
globalThis.fetch = undefined;
globalThis.setTimeout = undefined;
globalThis.setInterval = undefined;
globalThis.clearTimeout = undefined;
globalThis.clearInterval = undefined;
Math.random = undefined;
"#;

