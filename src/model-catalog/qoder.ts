import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { parseQoderListModels } from "./parsers.js";

export async function discoverQoder(bin: string, args: string[], cwd?: string, env?: NodeJS.ProcessEnv) {
  const { stdout } = await promisify(execFile)(bin, [...args, "--list-models"], { cwd, env, timeout: 2400 });
  return parseQoderListModels(stdout);
}
