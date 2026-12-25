import assert from "node:assert/strict";
import { test } from "vitest";
import { emptyProject, fromText, toText } from "../src/web-ui/settings/runtime-section.js";

test("the lists survive editing as text", () => {
  const models = { sizes: { S: ["Dot", "Claude Haiku"], M: ["GLM 5.4"], L: ["GPT Astra"] }, projects: { bez: { sizes: { S: ["GLM"] }, without: ["GPT", "Claude"] } } };
  assert.deepEqual(fromText(toText(models)), models);
});

test("blank lines, unnamed projects and empty lists are left out", () => {
  const text = { sizes: { S: " Dot \n\n", M: "", L: " " }, projects: [emptyProject(), { ...emptyProject(), name: " p ", without: "GPT, ,\nGLM" }] };
  assert.deepEqual(fromText(text), { sizes: { S: ["Dot"] }, projects: { p: { sizes: {}, without: ["GPT", "GLM"] } } });
});
