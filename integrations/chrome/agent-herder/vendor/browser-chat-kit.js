import "./browser-chat-kit/lib/chatgpt-core.js";
import "./browser-chat-kit/lib/chatgpt-state.js";
import "./browser-chat-kit/lib/scoped-chatgpt.js";
import "./browser-chat-kit/lib/zai.js";
import "./browser-chat-kit/lib/chatgpt.js";
import "./browser-chat-kit/lib/zai-send.js";

const drivers = { chatgpt: globalThis.UserIOScopedChatGPT, zai: globalThis.UserIOZai };

export async function createBrowserChatKit(provider) {
  const driver = drivers[provider];
  if (!driver) throw Object.assign(new Error("unsupported_browser_chat_provider"), { code: "unsupported_browser_chat_provider" });
  return {
    async run(task) {
      const args = task.args && typeof task.args === "object" ? task.args : {};
      const operation = task.operation || task.method;
      if (operation === "list") return driver.list(args);
      if (operation === "open" || operation === "find") return driver.exactTab ? driver.exactTab(args.chat_ref) : driver.findTab(args);
      if (operation === "read" || operation === "history") return driver.read(args);
      if (operation === "send") return provider === "chatgpt" ? globalThis.UserIOScopedChatGPT.firstSend(args) : globalThis.UserIOZaiSend.send(args);
      if (operation === "await_reply") return driver.read(args);
      throw Object.assign(new Error("unsupported_browser_chat_operation"), { code: "unsupported_browser_chat_operation" });
    },
  };
}
