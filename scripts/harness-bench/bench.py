#!/usr/bin/env python3
"""Same real tasks through several agent harnesses.

A task is a merged commit: the agent gets the tree before it plus its tests, and
must make them pass. Judged afterwards by the original tests in a clean copy.
Usage: bench.py REPO OUT --harness fastagent,opencode --model astra-low --tasks a,b --repeat 2 --jobs 4
One line per run in OUT/results.jsonl; finished runs are skipped on a repeat call.
"""
import argparse, concurrent.futures as cf, json, os, re, shutil, signal, subprocess, time
from pathlib import Path

TASKS = {
    "ed3cd9012": ("Release reliability: count how the queue for a shared resource wakes the next in line", ["scripts/release_reliability.py"]),
    "e80d17fe0": ("After a merge, read the result of the quick build check of main and write one letter to the author if it broke", ["scripts/main_compiles_mail.py"]),
    "0949a4e81": ("Let a release be left and returned to after a chown: owner and times of links are no longer part of the comparison", ["deploy/fleet/build-rust-http.py", "deploy/fleet/http_process_pair.py"]),
    "9a9f277be": ("Hide keys in tool results of OpenCode 2", ["integrations/opencode/agent-herder-autopilot.js", "integrations/opencode/agent-herder-keys.js"]),
    "a68b3bb9c": ("Show truthful quota-recovery wait availability", ["src/web-ui/quota-recovery-controls.tsx"]),
    "757d50433": ("Add a daily Herder self-check workflow", ["crates/herder/workflows/daily-check.ts"]),
}
HOME = Path.home()
FA = HOME / "herder-artifacts/fast-agent"
MODELS = {  # name -> harness -> model id
    "astra-low": {"fastagent": "responses.gpt-6.3-astra?reasoning=low", "opencode": "opencodex/gpt-6.3-astra#low"},
    "astra-medium": {"fastagent": "responses.gpt-6.3-astra?reasoning=medium", "opencode": "opencodex/gpt-6.3-astra#medium"},
}


def clean_env(out):
    """OpenCode without the machine's MCP servers, plugins, skills and global rules: shows what the harness itself costs."""
    (out / "clean/home").mkdir(parents=True, exist_ok=True)
    conf = out / "clean/config/opencode"; conf.mkdir(parents=True, exist_ok=True)
    levels = {l: {"reasoningEffort": l} for l in ("low", "medium")}
    (conf / "opencode.json").write_text(json.dumps({"provider": {"opencodex": {"npm": "@ai-sdk/openai", "options": {
        "baseURL": "https://ocx.bezrabotnyi.com/v1", "apiKey": "{file:%s/.config/opencode/ocx-hub44.key}" % HOME},
        "models": {"gpt-6.3-astra": {"reasoning": True, "limit": {"context": 272000, "output": 32000}, "variants": levels}}}}}))
    return {"XDG_CONFIG_HOME": str(out / "clean/config"), "XDG_DATA_HOME": str(out / "clean/data"), "XDG_STATE_HOME": str(out / "clean/state"),
            "HOME": str(out / "clean/home"), "XDG_CACHE_HOME": str(HOME / ".cache"), "OPENCODE_DISABLE_CLAUDE_CODE": "1"}


def prompt(title, files, tests):
    return (f"Task: {title}.\nThe tests in {', '.join(tests)} describe the wanted behaviour and fail now. "
            f"Make them pass by changing or creating {', '.join(files)}. Do not change the tests.\n"
            "Work only inside the current folder. No git commit or push, no network, no package installs, "
            "no running of services or deploy scripts against this machine. Run the tests yourself and finish with a short summary.")


def test_files(changed, task):
    """A task without tests cannot be judged, so it is refused instead of passing unchecked."""
    tests = [f for f in changed if "test" in f.lower()]
    if not tests: raise ValueError(f"{task}: the commit changes no tests")
    return tests


def test_command(path):
    if path.endswith(".py"): return ["python3", path]
    if path.endswith(".mjs"): return ["node", "--test", path]
    return ["npx", "vitest", "run", "--root", ".", "--config", "vitest.config.ts", path]


def command(harness, model, work, text, log):
    if harness == "fastagent":
        return [str(FA / "venv-0.11.8/bin/fast-agent"), "go", "--home", str(FA / "home"), "--workspace", str(work), "-x",
                "--quiet", "--model", model, "--trajectory-output", str(log) + ".atif.json", "--message", text]
    if harness in ("opencode", "opencode-clean"):
        return ["opencode", "run", "--standalone", "--auto", "--archived", "--format", "json", "-m", model, text]
    raise ValueError(harness)


def opencode_usage(lines):
    """Sum of all steps; `input` excludes cached tokens there, so they are added."""
    total = dict(prompt=0, cached=0, output=0, calls=0)
    for line in lines:
        try: event = json.loads(line)
        except ValueError: continue
        tokens = (event.get("part") or {}).get("tokens") if isinstance(event, dict) else None
        if not tokens: continue
        cache = tokens.get("cache") or {}
        total["prompt"] += tokens.get("input", 0) + cache.get("read", 0) + cache.get("write", 0)
        total["cached"] += cache.get("read", 0)
        total["output"] += tokens.get("output", 0) + tokens.get("reasoning", 0)
        total["calls"] += 1
    return total


def fastagent_usage(atif):
    m = atif.get("final_metrics") or {}
    return dict(prompt=m.get("total_prompt_tokens"), cached=m.get("total_cached_tokens"), output=m.get("total_completion_tokens"),
                calls=(m.get("extra") or {}).get("llm_usage_observed_call_count"))


def sh(args, cwd, **kw): return subprocess.run(args, cwd=cwd, capture_output=True, text=True, **kw)


def export(repo, rev, dest, paths=()):
    dest.mkdir(parents=True, exist_ok=True)
    tar = subprocess.run(["git", "archive", rev, *paths], cwd=repo, capture_output=True, check=True).stdout
    subprocess.run(["tar", "x", "-C", str(dest)], input=tar, check=True)


def judge(work, tests):
    for t in tests:
        try: r = sh(test_command(t), work, timeout=180)
        except subprocess.TimeoutExpired: return False
        if r.returncode: return False
    return True


def one(repo, out, harness, model, task, n, limit):
    title, files = TASKS[task]
    tests = test_files(sh(["git", "diff", "--name-only", task + "^", task], repo).stdout.split(), task)
    log = out / f"{harness}-{model}-{task}-{n}"
    work = Path(str(log) + ".work")
    shutil.rmtree(work, ignore_errors=True)
    export(repo, task + "^", work); export(repo, task, work, tests)
    (work / "node_modules").symlink_to(Path(repo) / "node_modules")
    sh(["git", "init", "-q"], work); sh(["git", "add", "-A"], work)
    sh(["git", "-c", "user.name=bench", "-c", "user.email=bench@localhost", "commit", "-qm", "start"], work)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("OPENCODE", "HERDER", "AGENT_HERDER"))}
    if harness == "fastagent": env["OPENAI_API_KEY"] = (HOME / ".config/opencode/ocx-hub44.key").read_text().strip()
    if harness == "opencode-clean": env.update(clean_env(out))
    start = time.time(); ended = "exit"
    with open(str(log) + ".out", "w") as so, open(str(log) + ".err", "w") as se:
        p = subprocess.Popen(command(harness, MODELS[model][harness.split("-")[0]], work, prompt(title, files, tests), log), cwd=work, env=env,
                             stdin=subprocess.DEVNULL, stdout=so, stderr=se, start_new_session=True)
        try: code = p.wait(limit)
        except subprocess.TimeoutExpired: ended, code = "timeout", None
        try: os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError: pass
    seconds = round(time.time() - start, 1)
    try:
        usage = fastagent_usage(json.loads(Path(str(log) + ".atif.json").read_text())) if harness == "fastagent" \
            else opencode_usage(Path(str(log) + ".out").read_text().splitlines())
    except (OSError, ValueError): usage = {}
    changed = [l[3:] for l in sh(["git", "status", "--porcelain", "-uall"], work).stdout.splitlines()]
    export(repo, task, work, tests)
    row = dict(harness=harness, model=model, task=task, n=n, passed=judge(work, tests), seconds=seconds, ended=ended, code=code,
               tests_touched=[c for c in changed if c in tests], changed=len(changed), **usage)
    with open(out / "results.jsonl", "a") as f: f.write(json.dumps(row) + "\n")
    return row


def completion_kind(row):
    """Use explicit termination evidence; do not infer a cap from nonzero exit."""
    ended, code = row.get("ended"), row.get("code")
    if ended in ("timeout", "cap"):
        return ended
    if ended == "exit" and type(code) is int:
        return "exit" if code == 0 else "nonzero"
    return "unknown"


def summary(rows):
    """Separate passing judges from clean successful turns and explicit endings."""
    groups = {}
    for r in rows: groups.setdefault((r["harness"], r["model"]), []).append(r)
    lines = [f"{'harness':16}{'model':14}{'passed':>8}{'sec':>7}{'prompt':>9}{'uncached':>10}{'output':>8}{'calls':>7} {'clean':>9} {'timeout':>7} {'cap':>5} {'nonzero':>7} {'unknown':>7}"]
    for (harness, model), g in sorted(groups.items()):
        kinds = [completion_kind(r) for r in g]
        clean = sum(bool(r["passed"]) and kind == "exit" for r, kind in zip(g, kinds))
        known = [r for r in g if r.get("prompt")]
        mean = lambda f: sum(map(f, known)) / len(known) if known else 0
        lines.append(f"{harness:16}{model:14}{str(sum(r['passed'] for r in g)) + '/' + str(len(g)):>8}{sum(r['seconds'] for r in g) / len(g):7.0f}"
                     f"{mean(lambda r: r['prompt']):9.0f}{mean(lambda r: r['prompt'] - (r['cached'] or 0)):10.0f}"
                     f"{mean(lambda r: r['output'] or 0):8.0f}{mean(lambda r: r['calls'] or 0):7.1f}"
                     f" {str(clean) + '/' + str(len(g)):>9} {kinds.count('timeout'):7} {kinds.count('cap'):5}"
                     f" {kinds.count('nonzero'):7} {kinds.count('unknown'):7}")
    return "\n".join(lines)


def main():
    a = argparse.ArgumentParser()
    a.add_argument("repo"); a.add_argument("out"); a.add_argument("--harness", default="fastagent,opencode")
    a.add_argument("--model", default="astra-low"); a.add_argument("--tasks", default=",".join(TASKS))
    a.add_argument("--repeat", type=int, default=1); a.add_argument("--jobs", type=int, default=4); a.add_argument("--limit", type=int, default=1200)
    o = a.parse_args(); out = Path(o.out).resolve(); out.mkdir(parents=True, exist_ok=True)
    done = {(r["harness"], r["model"], r["task"], r["n"]) for r in map(json.loads, open(out / "results.jsonl"))} if (out / "results.jsonl").exists() else set()
    runs = [(h, o.model, t, n) for n in range(o.repeat) for t in o.tasks.split(",") for h in o.harness.split(",") if (h, o.model, t, n) not in done]
    with cf.ThreadPoolExecutor(o.jobs) as pool:
        for f in cf.as_completed([pool.submit(one, o.repo, out, *r, o.limit) for r in runs]): print(json.dumps(f.result()), flush=True)
    print(summary(map(json.loads, open(out / "results.jsonl"))))


if __name__ == "__main__": main()
