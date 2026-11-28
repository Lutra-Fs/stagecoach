import { test } from "node:test";
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";
import { App } from "../src/bridge";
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
