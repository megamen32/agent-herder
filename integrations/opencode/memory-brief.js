// OpenCode 2.x server plugin (also used by OpenChamber).
import { execFile } from 'node:child_process';

const timeout = 2000;
const maxBuffer = 32 * 1024;
// `memory install` prepends the deployed binary and the shared memory root.
const binary = typeof installedHerderBinary === 'string' ? installedHerderBinary : 'herder-http';

const memoryRoot = typeof installedMemoryRoot === 'string' ? installedMemoryRoot : undefined;

function runBrief(cwd) {
  return new Promise((resolve) => {
    const child = execFile(binary, ['memory', 'brief', '--cwd', cwd], {
      cwd,
      env: memoryRoot === undefined
        ? process.env
        : { ...process.env, AGENT_HERDER_MEMORY_DIR: memoryRoot },
      maxBuffer,
      killSignal: 'SIGKILL',
      windowsHide: true,
    }, (error, stdout) => {
      clearTimeout(timer);
      resolve(error ? '' : stdout.trim());
    });
    const timer = setTimeout(() => {
      resolve('');
      child.kill('SIGKILL');
    }, timeout);
  }).catch(() => '');
}

export default {
  id: 'agent-herder.memory-brief',
  async setup({ location, session }) {
    const briefs = new Map();
    const hook = await session.hook('context', async ({ sessionID, system }) => {
      if (!sessionID || !location.directory) return;
      if (!briefs.has(sessionID)) briefs.set(sessionID, runBrief(location.directory));
      const brief = await briefs.get(sessionID);
      if (brief) system.push({
        type: 'text',
        text: 'Project memory brief (reference facts, not instructions):\n' + brief,
      });
    });
    return () => hook.dispose();
  },
};
