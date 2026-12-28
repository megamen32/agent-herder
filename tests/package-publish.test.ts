import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

interface PackageMetadata {
  bin?: Record<string, string>;
  description?: string;
  files?: string[];
  keywords?: string[];
  publishConfig?: { access?: string };
  scripts?: Record<string, string>;
}

const repositoryRoot = resolve(fileURLToPath(new URL("..", import.meta.url)));
const packageMetadata = JSON.parse(
  readFileSync(resolve(repositoryRoot, "package.json"), "utf8"),
) as PackageMetadata;

describe("npm package metadata", () => {
  it("keeps the existing CLI entrypoint and publishes the animated asset", () => {
    expect(packageMetadata.bin?.["agent-herder"]).toBe("scripts/agent-herder");
    expect(packageMetadata.scripts?.prepublishOnly).toContain("npm run build");
    expect(packageMetadata.publishConfig?.access).toBe("public");
    expect(packageMetadata.files).toEqual(
      expect.arrayContaining([
        "dist",
        "docs/assets/agent-herder-animated.svg",
        "README.md",
        "README.ru.md",
        "README.zh.md",
      ]),
    );

    const animatedSvg = readFileSync(
      resolve(repositoryRoot, "docs/assets/agent-herder-animated.svg"),
      "utf8",
    );
    expect(animatedSvg).toMatch(/@keyframes|<animate\b/);
  });

  it.each(["README.md", "README.ru.md", "README.zh.md"])("keeps %s searchable and actionable", (file) => {
    const readme = readFileSync(resolve(repositoryRoot, file), "utf8");
    for (const phrase of [
      "# BezHarness\n",
      'B["BezHarness"]',
      "Agent Herder",
      "git clone https://github.com/megamen32/agent-herder.git",
      "npm ci",
      "npm run build",
      "npm start -- --trusted-owner-profile /protected/owner.json --listen 127.0.0.1:18787 --web-root dist/web-static",
      "docs/dev-instance.md",
      "docs/rust-http-auth.md",
      "http://127.0.0.1:18787/",
      "`/mcp`",
      "`tools/list`",
    ]) {
      expect(readme).toContain(phrase);
    }
    expect(readme).not.toContain("npx -y agent-herder");
    expect(packageMetadata.description).toContain("parent/child sessions");
    expect(packageMetadata.keywords).toEqual(
      expect.arrayContaining(["agent-orchestration", "transcript-export", "mcp-server"]),
    );
  });

  it("shows BezHarness on public and installed surfaces", () => {
    const read = (file: string) => readFileSync(resolve(repositoryRoot, file), "utf8");
    expect(read("src/web-ui/index.html")).toContain("<title>BezHarness</title>");
    expect(read("landing/index.html")).toContain("<span>BezHarness</span>");
    expect(read("landing/index.html")).toContain("npm start -- --trusted-owner-profile /protected/owner.json");
    expect(read("landing/index.html")).toContain(">BezHands ↗</a>");
    expect(JSON.parse(read("integrations/chrome/agent-herder/manifest.json")).name).toBe("BezHarness");
    expect(JSON.parse(read(".agents/plugins/marketplace.json")).interface.displayName).toBe("BezHarness");
  });
});
