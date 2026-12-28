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

test("host context style and resize updates apply in place without rebuilding the DOM or resetting UI state", async () => {
  const dom = new JSDOM("<!doctype html><html><head></head><body><main id=\"app\"></main></body></html>");
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const app = mount(root);
  receive({
    jsonrpc: "2.0",
    id: sent[0].id,
    result: {
      protocolVersion: "2026-01-26",
      hostContext: { locale: "en", displayMode: "fullscreen", availableDisplayModes: ["inline", "fullscreen"] },
      hostCapabilities: {},
      hostInfo: { name: "test", version: "1" },
    },
  });
  await tick();

  // Deliver a pending confirmation and open its draft edit textarea.
  receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.pendingFixture) } });
  await tick();
  const editBtn = [...root.querySelectorAll("button")].find((b) => b.textContent === "Edit")!;
  editBtn.click();
  await tick();
  const textarea = root.querySelector("textarea")!;
  assert.ok(textarea);
  textarea.value = "Unsaved draft edit";

  // Count DOM rebuilds (root.replaceChildren) across H=4 non-layout host context updates.
  let rebuilds = 0;
  const origReplace = root.replaceChildren.bind(root);
  root.replaceChildren = (...nodes: (string | Node)[]) => { rebuilds++; return origReplace(...nodes); };

  for (const params of [
    { theme: "dark" },
    { styles: { variables: { "--color-text-primary": "#fafafa" } } },
    { safeAreaInsets: { top: 8, right: 0, bottom: 34, left: 0 } },
    { containerDimensions: { width: 720, height: 540 } },
  ]) {
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params });
  }
  await tick();

  assert.equal(rebuilds, 0, "theme, variables, safe-area insets and dimensions must not rebuild DOM");
  assert.equal(document.documentElement.getAttribute("data-theme"), "dark");
  assert.equal(document.documentElement.style.getPropertyValue("--color-text-primary"), "#fafafa");
  assert.equal(document.documentElement.style.getPropertyValue("--safe-bottom"), "34px");
  assert.equal(root.querySelector("textarea"), textarea, "same textarea node preserved");
  assert.equal(textarea.value, "Unsaved draft edit", "unsaved edit survives non-layout updates");

  // Layout / language / availableDisplayModes changes DO trigger render().
  receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "zh-CN" } });
  await tick();
  assert.equal(rebuilds, 1);
  assert.equal(document.documentElement.lang, "zh-CN");

  receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { displayMode: "inline" } });
  await tick();
  assert.equal(rebuilds, 2);

  receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { availableDisplayModes: ["inline"] } });
  await tick();
  assert.equal(rebuilds, 3);

  app.close();
});

test("connect() skips duplicate renders and fragmented payloads cache continuation RPCs across host events", async () => {
  const dom = new JSDOM("<!doctype html><html><head></head><body><main id=\"app\"></main></body></html>");
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const sent: any[] = [];
  const toolCalls: any[] = [];
  const full = JSON.stringify({ ...f.agendaFixture, view: "agenda" });
  const cut1 = Math.floor(full.length / 3), cut2 = Math.floor((2 * full.length) / 3);

  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  dom.window.postMessage = (message: any) => {
    sent.push(message);
    if (message.method === "tools/call") {
      toolCalls.push(message.params);
      const page = message.params.arguments._page;
      const sc = page === "f1"
        ? { view: "fragment", value: full.slice(cut1, cut2), shown: cut2 - cut1, total: full.length, truncated: true, next: { tool: "agenda", args: { _page: "f2" } } }
        : { view: "fragment", value: full.slice(cut2), shown: full.length - cut2, total: full.length, truncated: false };
      queueMicrotask(() => receive({ jsonrpc: "2.0", id: message.id, result: { structuredContent: sc } }));
    }
  };
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const app = mount(root);
  const initId = sent[0].id;

  // Tool result arrives before connect() resolves (F = 3 fragments -> 2 continuation RPCs).
  receive({
    jsonrpc: "2.0",
    method: "ui/notifications/tool-result",
    params: {
      structuredContent: { view: "fragment", value: full.slice(0, cut1), shown: cut1, total: full.length, truncated: true, next: { tool: "agenda", args: { _page: "f1" } } },
    },
  });
  await tick();
  assert.equal(toolCalls.length, 2);
  assert.match(root.textContent!, /Monday, November 16/);

  let rebuilds = 0;
  const origReplace = root.replaceChildren.bind(root);
  root.replaceChildren = (...nodes: (string | Node)[]) => { rebuilds++; return origReplace(...nodes); };

  // connect() resolves with default locale/displayMode/availableDisplayModes (only theme changed) -> no duplicate render.
  receive({
    jsonrpc: "2.0",
    id: initId,
    result: {
      protocolVersion: "2026-01-26",
      hostContext: { theme: "dark", locale: "en", displayMode: "inline" },
      hostCapabilities: {},
      hostInfo: { name: "test", version: "1" },
    },
  });
  await tick();
  assert.equal(rebuilds, 0, "connect() with unchanged layout fields must not duplicate render");
  assert.equal(toolCalls.length, 2, "no extra continuation RPCs on connect()");

  // H = 3 non-layout host context updates: 0 rebuilds, 0 extra continuation RPCs.
  receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { theme: "light" } });
  receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { containerDimensions: { width: 500, height: 300 } } });
  receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { safeAreaInsets: { top: 0, right: 0, bottom: 12, left: 0 } } });
  await tick();
  assert.equal(rebuilds, 0);
  assert.equal(toolCalls.length, 2);

  // Switching displayMode re-renders the DOM from cached assembly with 0 extra continuation RPCs.
  receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { displayMode: "fullscreen" } });
  await tick();
  assert.equal(rebuilds, 1);
  assert.equal(toolCalls.length, 2);
  assert.match(root.textContent!, /Monday, November 16/);

  app.close();
});
