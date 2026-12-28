import { test } from "node:test";
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";
import { App } from "../src/bridge";
import { mount } from "../src/main";
import * as f from "../src/fixtures";
import { McpUiInitializeRequestSchema, McpUiInitializedNotificationSchema, McpUiUpdateModelContextRequestSchema, McpUiMessageRequestSchema, McpUiRequestDisplayModeRequestSchema } from "@modelcontextprotocol/ext-apps";
import { readFileSync } from "node:fs";

test("bridge uses standard Apps message shapes, authenticates parent and correlates replies", async () => {
  const dom = new JSDOM("<html><body></body></html>");
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any, source: any = dom.window) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source }));
  const reply = (result: any) => receive({ jsonrpc: "2.0", id: sent.at(-1).id, result });
  const app = new App({ name: "test", version: "1" });
  const connection = app.connect();
  McpUiInitializeRequestSchema.parse(sent[0]);
  reply({ protocolVersion: "2026-01-26", hostContext: { locale: "en" }, hostCapabilities: {}, hostInfo: {name:"test",version:"1"} });
  await connection;
  McpUiInitializedNotificationSchema.parse(sent[1]);
  const context = app.updateModelContext({ content: [{ type: "text", text: "selection" }] });
  McpUiUpdateModelContextRequestSchema.parse(sent.at(-1)); reply({}); await context;
  const message = app.sendMessage({ role: "user", content: [{ type: "text", text: "reply" }] });
  McpUiMessageRequestSchema.parse(sent.at(-1)); reply({}); await message;
  const display = app.requestDisplayMode({ mode: "fullscreen" });
  McpUiRequestDisplayModeRequestSchema.parse(sent.at(-1)); reply({mode:"fullscreen"}); await display;
  const tool = app.callServerTool({ name: "apply", arguments: { pending_id: "p", card_token: "t", action: "confirm" } });
  assert.equal(sent.at(-1).method,"tools/call"); reply({structuredContent:{state:"confirmed"}}); await tool;
  let result: any;
  app.ontoolresult = r => { result = r; };
  const notification = { jsonrpc:"2.0", method:"ui/notifications/tool-result", params:{ structuredContent:{state:"pending"}, _meta:{card_token:"secret"} } };
  receive(notification,null); assert.equal(result,undefined);
  receive({...notification,jsonrpc:"bad"}); assert.equal(result,undefined);
  receive(notification); assert.equal(result._meta.card_token,"secret");
  const failure=app.callServerTool({name:"read",arguments:{}});
  receive({jsonrpc:"2.0",id:sent.at(-1).id,error:{code:-32000,message:"failed"}});
  await assert.rejects(failure);
  app.close();
});

test("all built cards remain below 60 KB and contain the standard bridge", () => {
  for (const name of ["card"]) {
    const html = readFileSync(new URL(`../dist/${name}.html`,import.meta.url));
    assert.ok(html.length < 60000,`${name}: ${html.length}`);
    assert.ok(html.includes("ui/initialize"));
    assert.ok(html.includes("ui/update-model-context"));
  }
});

const tick = () => new Promise((r) => setTimeout(r, 0));

function hostHarness() {
  const dom = new JSDOM("<!doctype html><html><head></head><body><main></main></body></html>");
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = dom.window.document.querySelector("main")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const reply = (id: number, result: any) => receive({ jsonrpc: "2.0", id, result });
  const replyError = (id: number, message = "failed") => receive({ jsonrpc: "2.0", id, error: { code: -32000, message } });
  const notify = (method: string, params: any) => receive({ jsonrpc: "2.0", method, params });
  const app = new App({ name: "Stagecoach", version: "2.0.0" }, { availableDisplayModes: ["inline", "fullscreen"] });
  const mounted = mount(root, app);
  const initId = sent[0].id;
  const connect = (hostContext: Record<string, any>) =>
    reply(initId, { protocolVersion: "2026-01-26", hostContext, hostCapabilities: {}, hostInfo: { name: "host", version: "1" } });
  const toolCalls = () => sent.filter((m) => m.method === "tools/call");
  return { dom, root, sent, reply, replyError, notify, connect, toolCalls, close: mounted.close };
}

test("non-layout host context updates preserve DOM state and skip fragment refetches, while layout updates rerender from cache", async () => {
  const h = hostHarness();
  try {
    h.connect({ locale: "en", displayMode: "inline", availableDisplayModes: ["inline"] });
    await tick();

    // Deliver a 3-fragment pending-send payload (2 continuation RPCs).
    const full = JSON.stringify({ view: "changes", ...f.pendingFixture });
    const cut1 = 20, cut2 = 60;
    h.notify("ui/notifications/tool-result", {
      structuredContent: {
        view: "fragment",
        value: full.slice(0, cut1),
        shown: cut1,
        total: full.length,
        truncated: true,
        next: { tool: "changes", args: { _page: "p1" } },
      },
      _meta: { card_tokens: { "pending-1": "test-card-token" } },
    });
    await tick();
    assert.equal(h.toolCalls().length, 1);
    h.reply(h.toolCalls()[0].id, {
      structuredContent: {
        view: "fragment",
        value: full.slice(cut1, cut2),
        shown: cut2 - cut1,
        total: full.length,
        truncated: true,
        next: { tool: "changes", args: { _page: "p2" } },
      },
    });
    await tick();
    assert.equal(h.toolCalls().length, 2);
    h.reply(h.toolCalls()[1].id, {
      structuredContent: {
        view: "fragment",
        value: full.slice(cut2),
        shown: full.length - cut2,
        total: full.length,
        truncated: false,
      },
    });
    await tick();
    assert.match(h.root.textContent!, /Alex Chen/);

    // Switch to fullscreen so we can open an edit textarea and verify local UI state survives non-layout updates.
    h.notify("ui/notifications/host-context-changed", { displayMode: "fullscreen" });
    await tick();
    assert.equal(h.toolCalls().length, 2, "displayMode rerender must reuse cached fragments");
    const editBtn = [...h.root.querySelectorAll("button")].find((b) => b.textContent === "Edit")!;
    editBtn.click();
    await tick();
    const textarea = h.root.querySelector("textarea")!;
    textarea.value = "Draft edit in progress";
    const firstChild = h.root.firstElementChild;

    // Send style, theme, safe-area inset, and container dimension notifications.
    for (const delta of [
      { theme: "dark" },
      { styles: { variables: { "--color-text-primary": "#fafafa" } } },
      { safeAreaInsets: { top: 8, right: 4, bottom: 24, left: 4 } },
      { containerDimensions: { width: 640, height: 480 } },
      { theme: "light", containerDimensions: { width: 800, height: 600 } },
    ]) {
      h.notify("ui/notifications/host-context-changed", delta);
    }
    await tick();

    // Theme and CSS properties updated in place, with zero DOM rebuilds and zero continuation RPCs.
    assert.equal(h.dom.window.document.documentElement.getAttribute("data-theme"), "light");
    assert.equal(h.dom.window.document.documentElement.style.getPropertyValue("--color-text-primary"), "#fafafa");
    assert.equal(h.dom.window.document.documentElement.style.getPropertyValue("--safe-bottom"), "24px");
    assert.equal(h.root.firstElementChild, firstChild, "non-layout updates must not rebuild DOM");
    assert.equal(h.root.querySelector("textarea"), textarea, "open textarea must survive non-layout updates");
    assert.equal(textarea.value, "Draft edit in progress");
    assert.equal(h.toolCalls().length, 2, "non-layout updates must not repeat tools/call");

    // Layout-relevant updates (locale, availableDisplayModes, displayMode) still rerender without repeating tools/call.
    h.notify("ui/notifications/host-context-changed", { locale: "zh-CN" });
    await tick();
    assert.notEqual(h.root.firstElementChild, firstChild, "locale change must rebuild DOM");
    assert.equal(h.dom.window.document.documentElement.lang, "zh-CN");
    assert.match(h.root.textContent!, /发送/);
    assert.equal(h.toolCalls().length, 2, "locale rerender must reuse cached fragments");

    const afterLocale = h.root.firstElementChild;
    h.notify("ui/notifications/host-context-changed", { availableDisplayModes: ["inline", "fullscreen"] });
    await tick();
    assert.notEqual(h.root.firstElementChild, afterLocale, "availableDisplayModes change must rebuild DOM");
    assert.equal(h.toolCalls().length, 2, "availableDisplayModes rerender must reuse cached fragments");
  } finally {
    h.close();
  }
});

test("connect skips duplicate render when layout context is unchanged and stale fragments do not overwrite newer results", async () => {
  const h = hostHarness();
  try {
    // Tool result arrives before connect() resolves.
    h.notify("ui/notifications/tool-result", { structuredContent: structuredClone(f.mailFixture) });
    await tick();
    const initialChild = h.root.firstElementChild;
    assert.ok(initialChild);

    // connect() resolves with only theme (no locale/displayMode/availableDisplayModes change): no duplicate rebuild.
    h.connect({ theme: "dark" });
    await tick();
    assert.equal(h.dom.window.document.documentElement.getAttribute("data-theme"), "dark");
    assert.equal(h.root.firstElementChild, initialChild, "connect must not trigger duplicate render when layout key is unchanged");

    // Start a slow fragmented result, then supersede it with a newer tool result before the fragment finishes.
    const slowPayload = JSON.stringify({ view: "changes", ...f.pendingFixture });
    h.notify("ui/notifications/tool-result", {
      structuredContent: {
        view: "fragment",
        value: slowPayload.slice(0, 10),
        shown: 10,
        total: slowPayload.length,
        truncated: true,
        next: { tool: "changes", args: { _page: "late" } },
      },
    });
    await tick();
    assert.equal(h.toolCalls().length, 1);
    const lateId = h.toolCalls()[0].id;

    // Newer result arrives and renders immediately.
    h.notify("ui/notifications/tool-result", { structuredContent: structuredClone(f.agendaFixture) });
    await tick();
    assert.match(h.root.textContent!, /Project catch-up/);

    // Late rejection from the superseded fragment must not overwrite the newer card with an error notice.
    h.replyError(lateId, "network error");
    await tick();
    assert.match(h.root.textContent!, /Project catch-up/);
    assert.doesNotMatch(h.root.textContent!, /did not go through/);
  } finally {
    h.close();
  }
});
