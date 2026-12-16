import { createBrowserChatKit } from "./vendor/browser-chat-kit.js";

const POLL_ALARM = "herder-browser-chat-task-poll";
const state = { socket: null, busy: false, nextId: 1 };

function configured() {
  return chrome.storage.local.get("taskWorker").then(({ taskWorker }) => taskWorker);
}

function send(message) {
  if (state.socket?.readyState === WebSocket.OPEN) state.socket.send(JSON.stringify(message));
}

async function handleTask(task) {
  if (state.busy) return;
  state.busy = true;
  try {
    const kit = await createBrowserChatKit(task.provider);
    const result = await kit.run(task);
    send({ type: "task_result", version: 1, taskId: task.taskId, ok: true, result });
  } catch (error) {
    send({
      type: "task_result",
      version: 1,
      taskId: task.taskId,
      ok: false,
      error: { code: error?.code ?? "browser_chat_task_failed", message: String(error?.message ?? error) },
    });
  } finally {
    state.busy = false;
  }
}

async function connect() {
  const config = await configured();
  if (!config?.endpoint || !config.token) return;
  state.socket?.close();
  const socket = new WebSocket(config.endpoint);
  state.socket = socket;
  socket.addEventListener("open", () => {
    send({ type: "task_worker_hello", version: 1, token: config.token, worker: "agent-herder-browser-chat" });
  });
  socket.addEventListener("message", event => {
    let message;
    try { message = JSON.parse(event.data); } catch { socket.close(); return; }
    if (message?.type === "task" && message.version === 1 && typeof message.taskId === "string") {
      void handleTask(message);
    }
  });
  socket.addEventListener("close", () => {
    if (state.socket === socket) state.socket = null;
  });
}

chrome.alarms.onAlarm.addListener(alarm => {
  if (alarm.name === POLL_ALARM) void connect();
});
chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && changes.taskWorker) void connect();
});
void chrome.alarms.create(POLL_ALARM, { periodInMinutes: 0.5 });
void connect();
