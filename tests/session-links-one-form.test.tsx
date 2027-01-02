import React from "react";
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { SessionSidebarRow } from "../src/web-ui/session-sidebar.js";
import { UnfinishedList } from "../src/web-ui/session-metadata.js";
import { CostSection } from "../src/web-ui/quota-panel.js";

const raw = (file: string) => readFileSync(new URL("../crates/herder/src/mcp/transport/" + file, import.meta.url), "utf8");
const pure = (html: string) => html.split("/* pure:start")[1].split("/* pure:end */")[0].replace(/^[^\n]*\n/, "");
const progress = raw("progress.html"), waits = raw("waits.html");
const project = new Function(pure(progress) + pure(waits) + ";return {view,plan,waitItems}")();

it.each([["opencode", "ses_sample"], ["codex", "thread"], ["fast_agent", "fast"], ["claude", "cse_sample"], ["chatgpt", "chat_sample"]])(
  "shows a linked %s session without a bare ID in the list, unfinished, costs and work board", (harness, id) => {
    const link = { label: harness + "/" + id, url: "/#/session/" + harness + "%3A" + id + "?hostId=sample" };
    const title = "A human title", now = Date.parse("2026-12-31T02:00:00Z");
    const at = new Date(now).toISOString();
    const noop = () => undefined;
    const sidebar = <SessionSidebarRow session={{ id, harness, link, title, cwd: "", status: "idle", lastActivity: at }}
      title={title} selected={false} pinned={false} canPin={false} statusClass="idle" onSelect={noop} onPin={noop} />;
    const unfinished = <UnfinishedList filter={{harness:"",project:""}} answer={{degraded:[],readAtMs:now,items:[
      {id,harness,link,title,goal:null,state:"blocked",cwd:null,project:null,movedAtMs:now,remaining:[],openCount:0,doneCount:0},
    ]}} limit={10} onFilter={noop} onMore={noop} />;
    const costs = <CostSection days={1} setDays={noop} reload={noop} report={{issues:[],jobs:[
      {root:id,rootLink:link,apiUsd:1,line:title,branches:[{session:id,link,models:{}}]},
    ]}} />;
    for (const screen of [sidebar, unfinished, costs]) {
      const html = renderToStaticMarkup(screen);
      expect(html).toContain('href="' + link.url + '"');
      expect(html).toContain(">" + link.label + "</span></a>");
      expect(html).not.toContain(">" + id + "<");
      expect(html).not.toContain(">" + harness + ":" + id + "<");
      expect(html).toContain(title);
    }

    const assigneeLink = {...link,url:"https://herder.example" + link.url};
    const task = {id:"item",topic:"project",title,at,state:"active",assignee:id,assigneeLink};
    const row = project.view([task], [], [], [], now, "").work[0];
    const branch = project.plan([{...task,level:"goal"}], "")[0];
    const wait = project.waitItems([task], [], new Set(), now)[0];
    const callback = project.waitItems([], [], new Set(), now, [{
      session_ref: "session:child",
      label: { title, link: assigneeLink },
      callback_wait_graph: {scope:"authorized_child_instance", edges:[
        {target:"session:child", waiter:"session:parent", queued:1, in_flight:0},
      ]},
    }]).find((item: { id: string }) => item.id === "session:child");
    for (const item of [row, branch, wait, callback]) {
      expect(item.session).toEqual(assigneeLink);
      expect(item.why ?? item.who ?? "").not.toContain(id);
    }
    const append = progress.slice(progress.indexOf("const appendSession"), progress.indexOf("const line = (r, right)"));
    const appendSession = new Function("el", append + ";return appendSession")(
      (tag: string, _class: string, text: string) => ({tag, text, addEventListener: noop})
    );
    for (const item of [row, branch, wait, callback]) {
      const nodes: unknown[] = [];
      appendSession({append: (node: unknown) => nodes.push(node)}, item.session);
      expect(nodes).toMatchObject([{tag:"a",text:assigneeLink.label,href:assigneeLink.url}]);
    }
  }
);

it("does not print an opaque assignee address if its binding could not be read", () => {
  const now = Date.parse("2026-12-31T02:00:00Z");
  const task = {id:"item", topic:"project", title:"Work", at:new Date(now).toISOString(),
    state:"active", assignee:"session:opaque", assigneeDisplayName:""};
  expect(project.view([task], [], [], [], now, "").work[0].who).not.toContain("session:opaque");
  expect(project.waitItems([task], [], new Set(), now)[0].who).toBe("");
});
