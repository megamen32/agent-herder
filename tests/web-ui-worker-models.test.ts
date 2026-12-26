import assert from "node:assert/strict";
import { test } from "vitest";
import { emptyProject, fromText, toText } from "../src/web-ui/settings/runtime-section.js";

test("the lists survive editing as text", () => {
  const models = { sizes: { S: ["Dot", "Claude Haiku"], M: ["GLM 5.4"], L: ["GPT Astra"] }, projects: { bez: { sizes: { S: ["GLM"] }, without: ["GPT", "Claude"], folder: "/srv/bez" } }, places: { "GLM 5.4": { instance: "oc", model: "zai/glm-5.4" }, Dot: { instance: "pro100" } } };
  assert.deepEqual(fromText(toText(models)), models);
});

test("blank lines, unnamed projects and empty lists are left out", () => {
  const text = { sizes: { S: " Dot \n\n", M: "", L: " " }, projects: [emptyProject(), { ...emptyProject(), name: " p ", without: "GPT, ,\nGLM" }], places: "no place\n A b=x \n" };
  assert.deepEqual(fromText(text), { sizes: { S: ["Dot"] }, projects: { p: { sizes: {}, without: ["GPT", "GLM"] } }, places: { "A b": { instance: "x" } } });
});
