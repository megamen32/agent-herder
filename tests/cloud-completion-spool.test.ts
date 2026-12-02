import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test } from "vitest";
import { awaitCloudCompletionEnrollment, spoolCloudCompletion } from "../src/cloud-completion-spool.js";

const sender = { hostId: "claude-web", harness: "claude", nativeSessionId: "session_01abc" };

test("enrollment is spooled locally for the Rust owner and reported enrolled once ingested", async () => {
  const dir = await mkdtemp(join(tmpdir(), "spool-"));
  const path = await spoolCloudCompletion(
    { instance_ref: "codex-100", native_session_id: "019a", turn_id: "turn-1", sender, name: "w1" }, dir, 1_000,
  );
  expect((await stat(path)).mode & 0o777).toBe(0o600);
  expect(JSON.parse(await readFile(path, "utf8"))).toEqual({
    action: "register", instance_ref: "codex-100", native_session_id: "019a",
    request_key: "cloud-completion:019a:turn-1",
    cloud_completion: { sender, turn_id: "turn-1", name: "w1" }, created_at_ms: 1_000,
  });
  // No owner ingested it yet: the caller sees a durable queued enrollment.
  expect(await awaitCloudCompletionEnrollment(path, 50, 10)).toBe("queued");
  // The owner removes the entry only after confirmed enrollment.
  setTimeout(() => void rm(path), 30);
  expect(await awaitCloudCompletionEnrollment(path, 2_000, 10)).toBe("enrolled");
});
