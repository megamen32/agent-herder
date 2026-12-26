import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

/** Pure: the page script with each selector placeholder replaced by the constant of the same name in dom_selectors.rs. */
export function fillSelectors(script, rust) {
  return script.replace(/__([A-Z]+(?:_[A-Z]+)*)__/g, (placeholder, name) => {
    const literal = rust.match(new RegExp(`const ${name}: &str = ("(?:[^"\\\\]|\\\\.)*");`))?.[1];
    if (!literal) throw new Error(`no selector for ${placeholder} in dom_selectors.rs`);
    return JSON.parse(literal);
  });
}

export async function build(output) {
  const adapter = new URL("../../../crates/herder/src/adapters/", import.meta.url);
  const kit = new URL("../../../../browser-chat-kit/", import.meta.url);
  const source = [
    "chatgpt/account.js", "chatgpt/native.js", "chatgpt/read.js", "chatgpt/model-picker.js", "chatgpt/composer.js", "chatgpt/foreign-draft.js",
    "chatgpt/cancel.js", "chatgpt/download.js", "zai/list.js", "zai/page.js", "zai/files.js", "zai/stop.js",
  ];
  const selectors = await readFile(new URL("chatgpt/dom_selectors.rs", adapter), "utf8");
  const shared = (await Promise.all(source.map(name => readFile(new URL(name, adapter), "utf8"))))
    .map(text => fillSelectors(text, selectors));
  const dispatch = await readFile(new URL("site-dispatch.js", import.meta.url), "utf8");
  const files = ["manifest.json", "background.js", "connection.js", "options.html", "options.js", "task-worker.js", "task-worker-protocol.md"];
  await mkdir(output, { mode: 0o700 });
  await Promise.all(files.map(name => copyFile(new URL(name, import.meta.url), join(output, name))));
  await mkdir(join(output, "vendor"), { mode: 0o700 });
  await copyFile(new URL("vendor/browser-chat-kit.js", import.meta.url), join(output, "vendor/browser-chat-kit.js"));
  await mkdir(join(output, "vendor/browser-chat-kit/lib"), { mode: 0o700, recursive: true });
  for (const file of ["chatgpt-core.js", "chatgpt-state.js", "scoped-chatgpt.js", "chatgpt.js", "zai.js", "zai-send.js"]) {
    await copyFile(new URL(`lib/${file}`, kit), join(output, `vendor/browser-chat-kit/lib/${file}`));
  }
  // Chrome serializes the injected function alone. Keep the shared provider
  // functions inside it so it is self-contained in the page's main world.
  const body = shared.map((text, index) => source[index] === "chatgpt/read.js"
    ? `const readChatGpt = ${text.trim()};` : text.trim()).join("\n\n");
  await writeFile(join(output, "site.js"),
    `export async function executeSite(provider, op, encoded) {
  const params = JSON.parse(encoded);

${body}

  async function dispatch() {
${dispatch.trimEnd().split("\n").map(line => "  " + line).join("\n")}
  }
  return JSON.stringify(await dispatch());
}
`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv.length !== 3) {
    throw new Error("usage: node build.mjs /path/to/new-extension-directory");
  }
  await build(resolve(process.argv[2]));
}
