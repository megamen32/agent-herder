"""Runs on the machine with OpenCodex: prints the limit figures of the wanted accounts and their mail (for the owner page of herder), no keys."""
import base64, json, os, sys, time
def reading(cache, wanted, now_ms):
    rows = []
    for key, (name, plan) in wanted.items():
        q = cache.get("quotas", {}).get(key) or {}
        if q.get("weeklyPercent") is None or not q.get("weeklyResetAt"):
            continue
        rows.append({"id": name, "plan_type": plan, "windows": [{"window": "weekly", "limit_window_seconds": 604800,
            "used_percent": q["weeklyPercent"], "reset_at": q["weeklyResetAt"], "observed_ms": q.get("updatedAt", now_ms)}]})
    return {"observed_ms": now_ms, "provider": "codex", "accounts": rows} if rows else None
def mail(accounts, key):
    """The mail in an account's sign-in token, or None."""
    def walk(node):
        if isinstance(node, dict):
            if key in node and isinstance(node[key], dict): yield node[key]
            if key in (node.get("id"), node.get("accountKey"), node.get("key")): yield node
            for value in node.values(): yield from walk(value)
        elif isinstance(node, list):
            for value in node: yield from walk(value)
    def strings(node):
        if isinstance(node, str): yield node
        elif isinstance(node, dict):
            for value in node.values(): yield from strings(value)
        elif isinstance(node, list):
            for value in node: yield from strings(value)
    for account in walk(accounts):
        if isinstance(account.get("email"), str) and "@" in account["email"]: return account["email"]
        for text in strings(account):
            parts = text.split(".")
            if len(parts) != 3: continue
            try:
                claims = json.loads(base64.urlsafe_b64decode(parts[1] + "=" * (-len(parts[1]) % 4)))
                found = claims.get("email") or claims.get("https://api.openai.com/profile", {}).get("email")
            except Exception: continue
            if found: return found
path = os.path.expanduser("~/.opencodex/codex-quota-cache.json")
# The file time is the time of the reading: a dead OpenCodex must not look fresh.
wanted = json.loads(base64.urlsafe_b64decode(sys.argv[1]))
out = reading(json.load(open(path)), wanted, int(os.stat(path).st_mtime * 1000))
if not out:
    sys.exit("no figures")
try:
    local_accounts = json.load(open(os.path.expanduser("~/.opencodex/codex-accounts.json")))
except (OSError, ValueError):
    local_accounts = {}
by_name = {name: key for key, (name, _) in wanted.items()}
for row in out["accounts"]:
    found = mail(local_accounts, by_name[row["id"]])
    if found:
        row["email"] = found
print(json.dumps(out))
