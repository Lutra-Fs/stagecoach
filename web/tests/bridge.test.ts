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
  try {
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
  } finally {
    app.close();
  }
});

test("all built cards remain below 128 KiB and contain the standard bridge", () => {
  for (const name of ["card"]) {
    const html = readFileSync(new URL(`../dist/${name}.html`,import.meta.url));
    assert.ok(html.length < 128 * 1024,`${name}: ${html.length}`);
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
  try {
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
  } finally {
    app.close();
  }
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
  try {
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
  } finally {
    app.close();
  }
});

test("app.close() closes any BroadcastChannel opened by mount()", async () => {
  const dom = new JSDOM("<!doctype html><html><head></head><body><main id=\"app\"></main></body></html>");
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const channels: { name: string; closed: boolean }[] = [];
  const origBroadcastChannel = globalThis.BroadcastChannel;
  (globalThis as any).BroadcastChannel = class {
    name: string;
    closed = false;
    onmessage: ((ev: MessageEvent) => void) | null = null;
    constructor(name: string) {
      this.name = name;
      channels.push(this);
    }
    postMessage() {}
    close() { this.closed = true; }
  };

  const app = mount(root);
  try {
    receive({
      jsonrpc: "2.0",
      id: sent[0].id,
      result: {
        protocolVersion: "2026-01-26",
        hostContext: { locale: "en", displayMode: "inline" },
        hostCapabilities: {},
        hostInfo: { name: "test", version: "1" },
      },
    });
    await tick();
    receive({
      jsonrpc: "2.0",
      method: "ui/notifications/tool-result",
      params: { structuredContent: { ...structuredClone(f.agendaFixture), view: "agenda", seq: 1 } },
    });
    await tick();
    assert.equal(channels.length, 1);
    assert.equal(channels[0].closed, false);
  } finally {
    app.close();
    globalThis.BroadcastChannel = origBroadcastChannel;
  }
  assert.equal(channels[0].closed, true);
});

test("late rejection of a superseded fragment does not overwrite a newer card", async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const alertEl = document.getElementById("alert")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const app = mount(root);
  try {
    receive({
      jsonrpc: "2.0",
      id: sent[0].id,
      result: {
        protocolVersion: "2026-01-26",
        hostContext: { locale: "en", displayMode: "inline" },
        hostCapabilities: {},
        hostInfo: { name: "test", version: "1" },
      },
    });
    await tick();

    // Fragmented tool result #1 starts an in-flight continuation RPC that does not reply yet.
    const full = JSON.stringify({ ...f.agendaFixture, view: "agenda" });
    const cut = Math.floor(full.length / 2);
    receive({
      jsonrpc: "2.0",
      method: "ui/notifications/tool-result",
      params: {
        structuredContent: { view: "fragment", value: full.slice(0, cut), shown: cut, total: full.length, truncated: true, next: { tool: "agenda", args: { _page: "f1" } } },
      },
    });
    const staleCallId = sent.find((m) => m.method === "tools/call").id;

    // Newer complete tool result #2 supersedes #1 and renders.
    receive({
      jsonrpc: "2.0",
      method: "ui/notifications/tool-result",
      params: { structuredContent: structuredClone(f.pendingFixture) },
    });
    await tick();
    assert.match(root.textContent!, /Re: A quick decision on Friday/);
    assert.equal(root.getAttribute("aria-busy"), null);

    // Late rejection of #1's continuation RPC must not overwrite #2 with an error notice.
    receive({ jsonrpc: "2.0", id: staleCallId, error: { code: -32000, message: "stale fragment failed" } });
    await tick();
    assert.match(root.textContent!, /Re: A quick decision on Friday/);
    assert.doesNotMatch(root.textContent!, /The request did not go through/);
    assert.doesNotMatch(alertEl.textContent!, /The request did not go through/);
  } finally {
    app.close();
  }
});

test("connect() rejection clears current and cancels any in-flight render", async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const alertEl = document.getElementById("alert")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const full = JSON.stringify({ ...f.agendaFixture, view: "agenda" });
  const cut = Math.floor(full.length / 2);
  let resolveFragment!: (value: any) => void;
  const app = new App({ name: "Stagecoach", version: "2.0.0" }, { availableDisplayModes: ["inline", "fullscreen"] });
  app.callServerTool = () => new Promise((resolve) => { resolveFragment = resolve; });

  mount(root, app);
  try {
    const initId = sent[0].id;

    // Fragmented tool result arrives before connect() rejects.
    receive({
      jsonrpc: "2.0",
      method: "ui/notifications/tool-result",
      params: {
        structuredContent: { view: "fragment", value: full.slice(0, cut), shown: cut, total: full.length, truncated: true, next: { tool: "agenda", args: { _page: "f1" } } },
      },
    });
    assert.ok(resolveFragment);

    // connect() rejects -> must clear current, cancel the in-flight render, and show the connection error.
    receive({ jsonrpc: "2.0", id: initId, error: { code: -32000, message: "init failed" } });
    await tick();
    assert.match(alertEl.textContent!, /Could not connect to the host/);

    // Late resolution of the cancelled fragment must not overwrite the connection error.
    resolveFragment({
      structuredContent: { view: "fragment", value: full.slice(cut), shown: full.length - cut, total: full.length, truncated: false },
    });
    await tick();
    assert.match(alertEl.textContent!, /Could not connect to the host/);
    assert.doesNotMatch(root.textContent!, /Monday, November 16/);

    // Subsequent host context updates must not re-render a stale `current` payload.
    app.onhostcontextchanged?.({ displayMode: "fullscreen" });
    await tick();
    assert.match(alertEl.textContent!, /Could not connect to the host/);
    assert.doesNotMatch(root.textContent!, /Monday, November 16/);
  } finally {
    app.close();
  }
});

test("tool-input anchors focus on #app, announces localized Loading… in the SR-only #live region, and restores focus on tool-result", async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p><p id="live" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const statusEl = document.getElementById("status")!;
  const alertEl = document.getElementById("alert")!;
  const liveEl = document.getElementById("live")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const app = mount(root);
  try {
    // Initial mount announces English loading status to screen readers only (no visible notice above the skeleton)
    // without stealing focus from body.
    assert.equal(liveEl.textContent, "Loading…");
    assert.equal(statusEl.textContent, "");
    assert.equal(alertEl.textContent, "");
    assert.equal(document.activeElement, document.body);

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

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    assert.equal(statusEl.textContent, "");
    assert.equal(liveEl.textContent, "");

    const weekBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:view:week"]')!;
    assert.ok(weekBtn);
    weekBtn.focus();
    assert.equal(document.activeElement, weekBtn);

    // Consecutive tool-input events keep focus on #app, announce Loading… in #live, and preserve the original focus key.
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, root);
    assert.equal(root.tabIndex, -1);
    assert.equal(root.getAttribute("aria-busy"), "true");
    assert.equal(liveEl.textContent, "Loading…");
    assert.equal(statusEl.textContent, "");
    assert.equal(alertEl.textContent, "");

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, root);
    assert.equal(liveEl.textContent, "Loading…");

    // Follow-up tool-result restores focus to the matching [data-focus-key] control and clears every live region.
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    assert.equal(statusEl.textContent, "");
    assert.equal(liveEl.textContent, "");
    assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "agenda:view:week");
    assert.notEqual(document.activeElement, weekBtn, "focus moved to the newly rendered control");

    // Switching locale to zh-CN announces localized 加载中… on tool-input and restores focus on tool-result.
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "zh-CN" } });
    await tick();
    assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "agenda:view:week");

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, root);
    assert.equal(liveEl.textContent, "加载中…");
    assert.equal(statusEl.textContent, "");

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    assert.equal(statusEl.textContent, "");
    assert.equal(liveEl.textContent, "");
    assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "agenda:view:week");
  } finally {
    app.close();
  }
});

test("tool-result rendering a different view kind falls back focus to h1[tabindex=-1]", async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const app = mount(root);
  try {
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

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    const weekBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:view:week"]')!;
    weekBtn.focus();
    assert.equal(document.activeElement, weekBtn);

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, root);

    // Follow-up result renders a different view kind (changes) that has no agenda:view:week control.
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.recentFixture) } });
    await tick();
    const heading = root.querySelector<HTMLElement>('h1[tabindex="-1"]')!;
    assert.ok(heading);
    assert.equal(document.activeElement, heading);
  } finally {
    app.close();
  }
});

test("skeleton does not steal external focus and View skips restore when focus leaves #app during loading", async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><button id="host-btn" type="button">Host</button><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const hostBtn = document.getElementById("host-btn") as HTMLButtonElement;
  const statusEl = document.getElementById("status")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  hostBtn.focus();
  assert.equal(document.activeElement, hostBtn);

  const app = mount(root);
  try {
    // Initial skeleton() does not steal focus from outside #app.
    assert.equal(document.activeElement, hostBtn);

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

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    assert.equal(document.activeElement, hostBtn);

    // tool-input while focus is outside #app does not steal focus.
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, hostBtn);
    assert.equal(statusEl.textContent, "Loading…");

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    assert.equal(document.activeElement, hostBtn);

    // Focus inside #app -> tool-input holds focus on #app -> user leaves #app -> tool-result does not steal focus.
    const weekBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:view:week"]')!;
    weekBtn.focus();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, root);
    hostBtn.focus();
    assert.equal(document.activeElement, hostBtn);

    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    assert.equal(document.activeElement, hostBtn);

    // Cancelled request clears held focus key so a later unrelated focus on #app does not restore the old key.
    const dayBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:view:day"]')!;
    dayBtn.focus();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, root);
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-cancelled", params: {} });
    assert.equal(statusEl.textContent, "Request cancelled.");
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    const heading = root.querySelector<HTMLElement>('h1[tabindex="-1"]')!;
    assert.equal(document.activeElement, heading, "cleared held focus falls back to heading instead of stale key");

    // A later skeleton drawn while focus is outside #app also forgets the key held by the earlier one.
    const weekAgain = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:view:week"]')!;
    weekAgain.focus();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, root);
    hostBtn.focus();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: {} } });
    assert.equal(document.activeElement, hostBtn);
    root.focus();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.agendaFixture) } });
    await tick();
    assert.equal(document.activeElement, root.querySelector<HTMLElement>('h1[tabindex="-1"]'), "held key forgotten once a skeleton found focus outside #app");
  } finally {
    app.close();
  }
});

test("mount() host context changes stay on navigated views and keep BroadcastChannel bound to active kind", async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p><p id="live" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));

  const channels: { name: string; closed: boolean }[] = [];
  const origBroadcastChannel = globalThis.BroadcastChannel;
  (globalThis as any).BroadcastChannel = class {
    name: string;
    closed = false;
    onmessage: ((ev: MessageEvent) => void) | null = null;
    constructor(name: string) { this.name = name; channels.push(this); }
    postMessage() {}
    close() { this.closed = true; }
  };
  const openChannels = () => channels.filter((c) => !c.closed).map((c) => c.name);

  const app = mount(root);
  const toolCalls: any[] = [];
  app.callServerTool = async (p) => {
    toolCalls.push(p);
    if (p.name === "agenda") return { structuredContent: { ...(p.arguments.view === "week" ? structuredClone(f.weekFixture) : structuredClone(f.agendaFixture)), seq: 100 } };
    if (p.name === "status") return { structuredContent: { ...structuredClone(f.mailFixture), seq: 101 } };
    if (p.name === "changes") return { structuredContent: { ...structuredClone(f.moveFixture), seq: 102 } };
    if (p.name === "read") return { structuredContent: { ...structuredClone(f.readFixture), seq: 103 } };
    return { structuredContent: {} };
  };
  app.updateModelContext = async () => ({});

  try {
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

    // 1. Decisions -> Agenda, then locale change must stay on Agenda and keep the agenda channel.
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: { ...structuredClone(f.deckFixture), seq: 10 } } });
    await tick();
    assert.ok(openChannels().includes("stagecoach-mail"));
    const agendaNav = root.querySelector<HTMLButtonElement>('[data-focus-key="nav:agenda"]')!;
    agendaNav.focus();
    agendaNav.click();
    await tick();
    await tick();
    assert.equal(root.querySelector('[data-focus-key="nav:agenda"]')?.getAttribute("aria-current"), "page");
    assert.deepEqual(openChannels(), ["stagecoach-agenda"]);
    const channelCount = channels.length;

    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "zh-CN" } });
    await tick();
    assert.equal(root.querySelector('nav.nav')?.getAttribute("aria-label"), "视图");
    assert.equal(root.querySelector('[data-focus-key="nav:agenda"]')?.getAttribute("aria-current"), "page");
    assert.deepEqual(openChannels(), ["stagecoach-agenda"]);
    assert.equal(channels.length, channelCount, "host context re-render does not rebind BroadcastChannel");

    // 2. Day -> Week, then locale change must keep the week view, not bounce back to the day payload.
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "en" } });
    await tick();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: { ...structuredClone(f.agendaFixture), seq: 20 } } });
    await tick();
    const weekBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:view:week"]')!;
    weekBtn.focus();
    weekBtn.click();
    await tick();
    await tick();
    assert.equal(root.querySelector("h1")?.textContent, "Week");
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "zh-CN" } });
    await tick();
    assert.equal(root.querySelector("h1")?.textContent, "本周", "stays on week after locale change");

    // 3. mail -> Review (changes), then locale change must stay on changes (never bounce to mail).
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "en" } });
    await tick();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: { ...structuredClone(f.mailFixture), seq: 30 } } });
    await tick();
    const reviewBtn = [...root.querySelectorAll("button")].find((b) => b.textContent === "Review")!;
    reviewBtn.focus();
    reviewBtn.click();
    await tick();
    await tick();
    assert.equal(root.querySelector("h1")?.textContent, "Changes");
    assert.deepEqual(openChannels(), ["stagecoach-changes"]);
    assert.equal(root.querySelector("nav.nav"), null);
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "zh-CN" } });
    await tick();
    assert.equal(root.querySelector("h1")?.textContent, "变更", "stays on changes after locale change");
    assert.deepEqual(openChannels(), ["stagecoach-changes"]);

    // 4. agenda -> linked mail keeps reading on locale change and Back returns to agenda.
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "en" } });
    await tick();
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: { ...structuredClone(f.reviewFixture), seq: 40 } } });
    await tick();
    const mailLink = root.querySelector<HTMLButtonElement>('[data-focus-key^="agenda:review-mail:"]')!;
    mailLink.focus();
    mailLink.click();
    await tick();
    await tick();
    const subject = f.readFixture.untrusted_mail.headers.subject;
    assert.equal(root.querySelector("h1")?.textContent, subject);
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "zh-CN" } });
    await tick();
    assert.equal(root.querySelector("h1")?.textContent, subject, "stays on linked mail after locale change");
    const backBtn = [...root.querySelectorAll("button")].find((b) => b.textContent === "返回")!;
    backBtn.focus();
    backBtn.click();
    await tick();
    await tick();
    assert.equal(root.querySelector('[data-focus-key="nav:agenda"]')?.getAttribute("aria-current"), "page");

    assert.ok(toolCalls.some((c) => c.name === "agenda" && Object.keys(c.arguments).length === 0), "switchTo called agenda({})");
  } finally {
    app.close();
    globalThis.BroadcastChannel = origBroadcastChannel;
  }
});

test("every fullscreen surface tells the model what is in view, once per change, and never a body or a token", async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p><p id="live" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.getElementById("app")!;
  const sent: any[] = [];
  dom.window.postMessage = (message: any) => { sent.push(message); };
  const receive = (data: any) => dom.window.dispatchEvent(new dom.window.MessageEvent("message", { data, source: dom.window }));
  const tick = () => new Promise((r) => setTimeout(r, 0));
  const app = mount(root);
  const contexts: any[] = [];
  const toolCalls: any[] = [];
  // Context updates go through the real bridge (so the wire shape is checked) and are answered at once.
  const realUpdate = app.updateModelContext.bind(app);
  app.updateModelContext = (p) => {
    contexts.push(JSON.parse(p.content[0].text));
    const request = realUpdate(p);
    receive({ jsonrpc: "2.0", id: sent.at(-1).id, result: {} });
    return request;
  };
  app.callServerTool = async (p) => {
    toolCalls.push(p);
    const a = p.arguments;
    const data =
      p.name === "status" ? f.deckFixture
      : p.name === "agenda" ? { ...(a.view === "week" ? f.weekFixture : f.matterFixture), date: a.date ?? f.matterFixture.date }
      : p.name === "changes" ? (a.pending_id ? { ...f.pendingFixture, card_token: "secret-token", body: "secret body" } : a.set_id ? { ...f.moveFixture, set_id: a.set_id } : f.recentFixture)
      : p.name === "read" ? f.readFixture
      : p.name === "act" ? { incomplete: false, changes: f.page([]) }
      : {};
    return { structuredContent: structuredClone(data), _meta: { card_tokens: { "pending-1": "secret-token" } } };
  };
  const key = (k: string) => root.querySelector<HTMLButtonElement>(`[data-focus-key="${k}"]`)!;
  const click = async (k: string) => { const b = key(k); assert.ok(b, `no control ${k}: ${[...root.querySelectorAll("button")].map((x) => x.textContent).join(" | ")}`); b.click(); await tick(); await tick(); };
  const last = () => contexts.at(-1);
  try {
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

    // Decisions, deck: the surface, its mode, and the mail in focus as id, folder and subject.
    receive({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: { structuredContent: structuredClone(f.deckFixture) } });
    await tick();
    assert.deepEqual(last(), { view: "decisions", mode: "deck", selected_mail: [{ id: "<msg-1@example.test>", folder: "INBOX", subject: "A quick decision on Friday" }] });
    assert.equal(contexts.length, 1);
    // A locale or theme redraw of the same view says nothing: the context did not change.
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "zh-CN" } });
    await tick();
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { theme: "dark" } });
    await tick();
    assert.equal(contexts.length, 1, "a redraw of the same context is not news");
    receive({ jsonrpc: "2.0", method: "ui/notifications/host-context-changed", params: { locale: "en" } });
    await tick();
    // Switching to the list changes the mode: said once.
    await click("mail:mode:list");
    assert.deepEqual(last(), { view: "decisions", mode: "list", selected_mail: [] });
    assert.equal(contexts.length, 2);

    // Agenda: the day or week in view, what on it is overdue or asks something (uids only), and no mail selected.
    await click("nav:agenda");
    assert.deepEqual(last(), { view: "agenda", date: "2026-11-16", range: "day", overdue_count: 0, open_questions: ["matter-1"], selected_mail: [] });
    // The day stepper asks for the calendar's own next day, in UTC, and the model hears the new date.
    await click("agenda:day:next");
    assert.deepEqual(toolCalls.at(-1), { name: "agenda", arguments: { date: "2026-11-17", view: "day" } });
    assert.deepEqual(last(), { view: "agenda", date: "2026-11-17", range: "day", overdue_count: 0, open_questions: ["matter-1"], selected_mail: [] });
    await click("agenda:day:today");
    assert.deepEqual(toolCalls.at(-1), { name: "agenda", arguments: { view: "day" } });
    await click("agenda:view:week");
    assert.deepEqual(last(), { view: "agenda", date: "2026-11-16", range: "week", overdue_count: 0, open_questions: [], selected_mail: [] }, "the week fixture has no to-dos: nothing on it asks anything");

    // Activity: the recent sets, with nothing selected; a set or an item names its identity, never its token or body.
    await click("nav:activity");
    assert.deepEqual(toolCalls.at(-1), { name: "changes", arguments: {} });
    assert.deepEqual(last(), { view: "activity", selected_mail: [] });
    const reviewButtons = [...root.querySelectorAll<HTMLButtonElement>("button")].filter((b) => b.textContent === "Review");
    assert.ok(reviewButtons.length >= 2);
    reviewButtons[0].click(); // the pending confirmation
    await tick(); await tick();
    assert.deepEqual(toolCalls.at(-1), { name: "changes", arguments: { set_id: "draft-1", pending_id: "pending-1" } });
    assert.deepEqual(last(), { view: "changes", set_id: "draft-1", pending_id: "pending-1", selected_mail: [] });
    assert.ok(!JSON.stringify(last()).includes("secret"), "the card token and body stay on the card");
    // Edit opens three text controls; typing into them is never reported to the model either.
    const edit = [...root.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "Edit")!;
    assert.ok(edit, "the pending item can be edited");
    edit.click();
    await tick();
    assert.equal(root.querySelectorAll("input, textarea").length, 3);
    assert.equal(contexts.filter((c) => c.view === "changes").length, 1, "editing changes nothing the model is told");
    // Back from the item returns to a fresh Activity.
    await click("changes:back");
    assert.deepEqual(toolCalls.at(-1), { name: "changes", arguments: {} });
    assert.deepEqual(last(), { view: "activity", selected_mail: [] });
    const setReview = [...root.querySelectorAll<HTMLButtonElement>("button")].filter((b) => b.textContent === "Review").at(-1)!;
    setReview.click();
    await tick(); await tick();
    assert.deepEqual(toolCalls.at(-1), { name: "changes", arguments: { set_id: "matters-01jd3z" } });
    assert.deepEqual(last(), { view: "changes", set_id: "matters-01jd3z", selected_mail: [] }, "an absent pending_id is left out");
    await click("changes:back");
    assert.deepEqual(last(), { view: "activity", selected_mail: [] });
    // Decisions again: the deck's focus is news once more, since the context changed since.
    await click("nav:decisions");
    assert.deepEqual(last(), { view: "decisions", mode: "deck", selected_mail: [{ id: "<msg-1@example.test>", folder: "INBOX", subject: "A quick decision on Friday" }] });

    for (const raw of contexts) {
      assert.equal(/"(?:body|body_text|card_token|card_tokens|token)"/i.test(JSON.stringify(raw)), false, `leaked private field in context: ${JSON.stringify(raw)}`);
      assert.equal(JSON.stringify(raw).includes("secret"), false, `a secret value reached the model: ${JSON.stringify(raw)}`);
    }
    // Every context update went through the standard Apps request shape.
    const updates = sent.filter((m) => m.method === "ui/update-model-context");
    assert.equal(updates.length, contexts.length);
    for (const u of updates) McpUiUpdateModelContextRequestSchema.parse(u);
  } finally {
    app.close();
  }
});
