// Temporary compatibility seam for the shared browser-chat-kit dependency.
// Replace this file with the pinned, audited kit bundle when it is published.
export async function createBrowserChatKit() {
  const error = new Error("browser_chat_kit_unavailable");
  error.code = "browser_chat_kit_unavailable";
  throw error;
}
