import { createHash, randomBytes } from "node:crypto";
import { access, mkdir, rename, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";

/**
 * Local hand-off of Claude Web completion enrollments to the Rust owner on
 * this host. The owner's callback scanner ingests the spool every two seconds
 * and enrolls through its own trusted identity, so registration never depends
 * on a network hop (GPTAdmin) and survives the owner being down.
 */
export interface CloudCompletionEnrollment {
  instance_ref: string;
  native_session_id: string;
  turn_id: string;
  sender: unknown;
  name?: string;
}

export type CallbackEnrollmentStatus = "enrolled" | "queued" | "failed";

export function cloudCompletionSpoolDir(home = homedir()): string {
  return join(home, ".local/state/agent-herder/cloud-completion-spool");
}

export async function spoolCloudCompletion(
  enrollment: CloudCompletionEnrollment,
  dir = cloudCompletionSpoolDir(),
  nowMs = Date.now(),
): Promise<string> {
  const requestKey = `cloud-completion:${enrollment.native_session_id}:${enrollment.turn_id}`;
  const body = {
    action: "register",
    instance_ref: enrollment.instance_ref,
    native_session_id: enrollment.native_session_id,
    request_key: requestKey,
    cloud_completion: { sender: enrollment.sender, turn_id: enrollment.turn_id, name: enrollment.name },
    created_at_ms: nowMs,
  };
  await mkdir(dir, { recursive: true, mode: 0o700 });
  const path = join(dir, `${createHash("sha256").update(requestKey).digest("hex")}.json`);
  const temporary = `${path}.${randomBytes(6).toString("hex")}.tmp`;
  await writeFile(temporary, JSON.stringify(body), { mode: 0o600, flag: "wx" });
  await rename(temporary, path);
  return path;
}

/** The owner deletes a spool entry only after a confirmed enrollment. */
export async function awaitCloudCompletionEnrollment(
  path: string,
  timeoutMs = 6_000,
  pollMs = 250,
): Promise<CallbackEnrollmentStatus> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      await access(path);
    } catch {
      return "enrolled";
    }
    if (Date.now() >= deadline) return "queued";
    await new Promise(resolve => setTimeout(resolve, pollMs));
  }
}
