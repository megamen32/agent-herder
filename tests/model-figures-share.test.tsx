import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { ShareFigures, githubLink, preview, type SharedFile } from "../src/web-ui/model-figures.js";

const file = {
  schema: 1, provider: "openai", model: "model-1", source: "anonymous", date: "2027-01-01", herderVersion: "0.1.0",
  secret: "project-name", rows: [{ effort: "medium", size: "M", kind: "all", samples: 5, solved: 4, failed: 1,
    seconds: 42, tokens: null, limitShare: null, path: "/private/path" }],
} as SharedFile;

describe("sharing measured figures", () => {
  it("uses an explicit allowlist for the complete preview and link", () => {
    const data = preview(file, "anonymous-01234567-89ab-cdef-0123-456789abcdef");
    const text = JSON.stringify(data, null, 2);
    expect(text).not.toContain("project-name");
    expect(text).not.toContain("/private/path");
    expect(data.rows[0].samples).toBe(5);
    const url = new URL(githubLink(data, text));
    expect(url.searchParams.get("value")).toBe(text);
    expect(url.searchParams.get("filename")).toBe("crates/herder/model-figures/openai/model-1/anonymous-01234567-89ab-cdef-0123-456789abcdef.json");
  });
  it("does not construct a GitHub link before the user asks for a preview", () => {
    const html = renderToStaticMarkup(<ShareFigures files={[file]} />);
    expect(html).toContain("Подготовить экспорт измерений");
    expect(html).not.toContain("github.com");
    expect(renderToStaticMarkup(<ShareFigures files={[]} />)).toContain("недостаточно");
  });
});
