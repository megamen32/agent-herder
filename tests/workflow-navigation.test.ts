import { readFileSync } from "node:fs";
import ts from "typescript";
import { describe, expect, it } from "vitest";

const source = ts.createSourceFile("main.tsx",
  readFileSync(new URL("../src/web-ui/main.tsx", import.meta.url), "utf8"),
  ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);

function linkedSessionEffect(): string {
  const found: ts.CallExpression[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node) && node.expression.getText(source) === "React.useEffect"
        && node.arguments[0]?.getText(source).includes("linkedResolution.kind")) found.push(node);
    ts.forEachChild(node, visit);
  };
  visit(source);
  if (found.length !== 1) throw new Error("expected exactly one session-link effect");
  return ts.transpileModule(found[0].getText(source), {
    compilerOptions: { target: ts.ScriptTarget.ES2022 },
  }).outputText;
}

function navigationFixture() {
  const address = { hostId: "remote", harness: "codex", nativeSessionId: "native" };
  const key = `mesh:${JSON.stringify([address.hostId, address.harness, address.nativeSessionId])}`;
  const values: Record<string, unknown> = { activeKey: key, deepLinkKey: key, hash: key, remoteSelection: undefined };
  const writes: string[] = [];
  let dependencies: unknown[] | undefined;
  const effect = new Function("React", "linkedResolution", "activeKey", "page", "shouldRestoreSessionLink",
    "setRemoteSelection", "writeSessionToHash", "setDeepLinkKey", "setActiveKey", "setMobileView", linkedSessionEffect());
  const set = (name: string) => (value: unknown) => {
    values[name] = typeof value === "function" ? value(values[name]) : value;
  };
  return {
    address, key, values, writes,
    render(page: string, resolution: unknown) {
      effect({ useEffect(callback: () => void, next: unknown[]) {
        if (!dependencies || next.some((value, index) => !Object.is(value, dependencies![index]))) {
          dependencies = next; callback();
        }
      } }, resolution, values.activeKey, page,
      // Inject the pure decision; workflow-policy tests cover that decision separately.
      (currentPage: string) => currentPage === "chat",
      set("remoteSelection"), (hash: string) => { values.hash = hash; writes.push(hash); },
      set("deepLinkKey"), set("activeKey"), set("mobileView"));
    },
  };
}

describe("Workflows keeps ownership of its page during session-list refresh", () => {
  it("keeps remote selection empty across refresh and preserves the session deep link", () => {
    const fixture = navigationFixture();
    for (let refresh = 0; refresh < 2; refresh += 1) {
      fixture.render("workflows", { kind: "remote", address: { ...fixture.address } });
      expect(fixture.values.remoteSelection).toBeUndefined();
      expect(fixture.values.activeKey).toBe(fixture.key);
      expect(fixture.values.deepLinkKey).toBe(fixture.key);
      expect(fixture.values.hash).toBe(fixture.key);
    }
    expect(fixture.writes).toEqual([]);
  });

  it("restores remote chat after the page changes with the same catalog identity", () => {
    const fixture = navigationFixture();
    const resolution = { kind: "remote", address: fixture.address };
    fixture.render("workflows", resolution);
    expect(fixture.values.remoteSelection).toBeUndefined();
    fixture.render("chat", resolution);
    expect(fixture.values.remoteSelection).toEqual(fixture.address);
    expect(fixture.writes).toEqual([fixture.key]);
    expect(fixture.values.mobileView).toBe("chat");
  });
  it.each(["jobs", "statistics"])("does not restore chat when navigating to %s", page => {
    const fixture = navigationFixture();
    const resolution = { kind: "remote", address: fixture.address };
    fixture.render("chat", resolution);
    fixture.render(page, resolution);
    expect(fixture.values.remoteSelection).toBeUndefined();
    expect(fixture.writes).toEqual([fixture.key]);
  });

  it("preserves local session resolution on the chat page", () => {
    const fixture = navigationFixture();
    fixture.render("chat", { kind: "local", key: "codex:local" });
    expect(fixture.values.remoteSelection).toBeUndefined();
    expect(fixture.values.activeKey).toBe("codex:local");
    expect(fixture.values.deepLinkKey).toBe("codex:local");
    expect(fixture.writes).toEqual([]);
  });
});
