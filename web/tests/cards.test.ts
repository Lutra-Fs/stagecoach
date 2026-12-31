import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";
import { readFileSync } from "node:fs";
import { renderCard } from "../src/render";
import { shiftDate } from "../src/agenda";
import { disableStaleControls, mount } from "../src/main";
import type { App } from "../src/bridge";
import { theme } from "../src/theme";
import { translator, resolvedLocale, keys } from "../src/i18n";
import * as f from "../src/fixtures";
import type { Bridge, Data } from "../src/ui";

let root: HTMLElement, calls: Data[], host: Data, answer: (p: Data) => Data, bridge: Bridge;
beforeEach(() => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p><p id="live" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></p></div><main id="app"></main></body></html>');
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  root = document.querySelector("main")!;
  calls = [];
  host = { locale: "en", displayMode: "fullscreen", availableDisplayModes: ["inline", "fullscreen"] };
  answer = () => ({ structuredContent: { sets: f.page([]), pending: f.page([]) } });
  bridge = {
    getHostContext: () => host,
    callServerTool: async (p) => { calls.push(p); return answer(p); },
    updateModelContext: async (p) => void calls.push({ context: JSON.parse(p.content[0].text) }),
    sendMessage: async (p) => { calls.push({ message: p.content[0].text }); return {}; },
    requestDisplayMode: async (p) => { calls.push({ display: p.mode }); return { mode: host.grant ?? p.mode }; },
  };
});
const tick = () => new Promise((r) => setTimeout(r, 0));
const show = (data: Data) => renderCard(root, structuredClone(data), bridge);
const statusEl = () => document.getElementById("status")!;
const alertEl = () => document.getElementById("alert")!;
const liveEl = () => document.getElementById("live")!;
const buttons = () => [...root.querySelectorAll("button")];
const button = (label: string) => buttons().find((b) => b.textContent === label)!;
async function click(label: string) {
  assert.ok(button(label), `no button "${label}" in: ${buttons().map((b) => b.textContent).join(" | ")}`);
  button(label).click();
  await tick();
}
async function pick(...indexes: number[]) {
  const boxes = [...root.querySelectorAll<HTMLInputElement>("input[type=checkbox]")];
  for (const i of indexes) { boxes[i].checked = true; boxes[i].dispatchEvent(new window.Event("change")); }
  await tick();
}
const inline = () => { host.displayMode = "inline"; };
/** Requests to the server only: the model-context updates the views send are not tool calls. */
const tools = () => calls.filter((c) => c.name);
/** Every model-context update so far, decoded. */
const contexts = () => calls.filter((c) => c.context).map((c) => c.context);
const all = { mail: f.mailFixture, deck: f.deckFixture, read: f.readFixture, moves: f.moveFixture, recent: f.recentFixture, pending: f.pendingFixture, uncertain: f.uncertainFixture, agenda: f.agendaFixture, week: f.weekFixture, todos: f.todoFixture, review: f.reviewFixture, matter: f.matterFixture };
/** The status card opens on the deck; the whole list is one tap away. */
const list = async () => { await click("List"); };

test("the inline card is a summary: no inner scrolling, no menu, at most two actions, a way to open", () => {
  inline();
  for (const [name, data] of Object.entries(all)) {
    show(data);
    assert.ok(buttons().length <= 2, `${name}: ${buttons().length} actions`);
    assert.equal(root.querySelectorAll("select, textarea, input, pre").length, 0, name);
    // Wherever an inline card offers Send or Confirm, the whole item is in view: never a clamped preview.
    if (buttons().some((b) => ["Send", "Confirm"].includes(b.textContent ?? ""))) assert.equal(root.querySelectorAll(".clamp").length, 0, `${name} confirms from a clamp`);
  }
  show({ ...f.pendingFixture, inline_ok: true });
  assert.equal(root.querySelectorAll(".clamp").length, 0);
  show(f.mailFixture);
  // What needs the person, never the size of the Inbox; one mail and what its verdict recommends.
  assert.match(root.textContent!, /Needs you7/);
  assert.deepEqual([...root.querySelectorAll(".tags .tag")].map((t) => t.textContent), ["3 to-dos", "2 unsure mails", "1 unjudgeable mail", "1 waiting for your confirmation"]);
  assert.equal(root.querySelectorAll(".row").length, 1);
  assert.match(root.textContent!, /Your statement is ready[\s\S]*Suggested: Archive/);
  assert.deepEqual(buttons().map((b) => b.textContent), ["Archive", "Open"]);
});

test("Open asks the host for full screen and falls back to opening in place", async () => {
  inline();
  show(f.mailFixture);
  await click("Open");
  assert.deepEqual(calls, [{ display: "fullscreen" }]);
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 0, "the host re-renders after granting");
  host.grant = "inline";
  await click("Open");
  // In place it is the deck: one mail at a time, the whole list one tap away.
  assert.ok(button("Skip") && button("Archive"));
  await list();
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 8);
  root.removeAttribute("data-open");
  host.availableDisplayModes = ["inline"];
  calls = [];
  show(f.mailFixture);
  await click("Open");
  // Nothing is asked of the host; the deck only tells the model which mail is in focus.
  assert.deepEqual(calls.filter((c) => !c.context), []);
  assert.equal(calls.filter((c) => c.context).length, 1);
  assert.ok(button("Archive"));
});

test("nothing on screen is an internal identifier or a raw state name", () => {
  for (const mode of ["inline", "fullscreen"]) {
    host.displayMode = mode;
    for (const [name, data] of Object.entries(all)) {
      show(data);
      const seen = root.textContent!;
      for (const raw of ["msg-", "moves:", "cal:", "draft-", "draft:", "pending-", "local-", "move-", "matters-", "events-", "executed", "unverified", "frozen", "event-", "cursor-", "test-card-token", "undefined", "null", "[object"])
        assert.ok(!seen.includes(raw), `${name}/${mode} shows ${raw}`);
    }
  }
});

test("every string has a Chinese translation and views render in it", () => {
  const zh = translator("zh-CN"), en = translator("en");
  for (const k of keys) assert.notEqual(zh(k), en(k), k);
  assert.equal(zh("{0} moved to {1}", 3, "Archive"), "3 封已移到 Archive");
  host.locale = "zh-CN";
  const fixed = /[A-Za-z]{4,}/g; // fixture content is English; chrome must not be
  const allowed = new Set(["Archive", "INBOX", "Stagecoach"]); // host folder names and the product name
  const chrome = (data: Data) => { show(data); return [...document.querySelectorAll("button:not(.link):not(.chip), h1, h2, .state, .hint, .notice, p.meta")].map((n) => n.textContent!).join(" "); };
  for (const [name, data] of Object.entries({ ...all, read: undefined, moves: f.moveFixture })) {
    if (!data) continue;
    const said = new Set(JSON.stringify(data).match(fixed)); // what the fixture itself says is content, not chrome
    const text = chrome(data);
    const leaked = (text.match(fixed) ?? []).filter((w) => !said.has(w) && !allowed.has(w));
    assert.deepEqual(leaked, [], `${name}: untranslated chrome ${leaked} in "${text}"`);
  }
});

test("actions that cannot work are disabled and say why; selection reaches the model as ids and subjects", async () => {
  show(f.mailFixture);
  await list();
  assert.ok(button("Archive").disabled && button("Reply").disabled && button("Work").disabled);
  assert.match(root.textContent!, /Select mail first\./);
  await pick(0, 1);
  assert.ok(!button("Archive").disabled && button("Reply").disabled);
  assert.match(root.textContent!, /Select one mail to reply\./);
  const context = calls.at(-1)!.context.selected_mail;
  assert.deepEqual(context.map((c: Data) => c.subject), ["A quick decision on Friday", "Lease renewal: signature needed by 30 November"]);
  assert.deepEqual(Object.keys(context[0]), ["id", "folder", "subject"]);
});

test("archive removes the rows, reports once, and undo reloads the list from the server", async () => {
  show(f.mailFixture);
  await list();
  await pick(0, 1);
  answer = (p) => ({ structuredContent: { set_id: "moves:7", incomplete: false, changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:7" }))) } });
  await click("Archive");
  const act = calls.find((c) => c.name === "act")!;
  assert.deepEqual(act.arguments, { action: "archive", keys: ["<msg-1@example.test>", "<msg-2@example.test>"], folder: "INBOX" });
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 6);
  assert.match(root.textContent!, /2 moved to Archive/);
  answer = (p) => ({ structuredContent: p.name === "status" ? f.mailFixture : { incomplete: false, changes: f.page([]) } });
  await click("Undo");
  assert.deepEqual(calls.slice(-2).map((c) => [c.name, c.arguments]), [["act", { action: "undo", set_id: "moves:7" }], ["status", {}]]);
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 8);
});

test("a folder is chosen from visible buttons; a skipped or unfinished move is said in words", async () => {
  show(f.mailFixture);
  await list();
  await pick(2);
  answer = (p) => ({ structuredContent: { set_id: "s", incomplete: false, changes: f.page([{ key: p.arguments.keys[0], state: "rejected", from: "INBOX", to: "Work" }]) } });
  await click("Work");
  assert.equal(calls.find((c) => c.name === "act")!.arguments.to, "Work");
  assert.match(alertEl().textContent!, /1 skipped/);
  assert.equal(statusEl().textContent, "");
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 8);
  answer = () => ({ isError: true, content: [{ type: "text", text: "The folder is read-only." }], structuredContent: {} });
  await click("Work");
  assert.equal(alertEl().textContent, "The folder is read-only.");
  assert.equal(statusEl().textContent, "");
  answer = () => { throw Error("network"); };
  await click("Work");
  assert.match(alertEl().textContent!, /did not go through/);
  assert.equal(statusEl().textContent, "");
  assert.equal(root.querySelectorAll(".notice").length, 0, "notices live in sibling regions outside <main>");
});

test("opening a mail replaces the list; reply is a readable request to the model, not a form", async () => {
  show(f.mailFixture);
  await list();
  answer = () => ({ structuredContent: f.readFixture });
  await click("A quick decision on Friday");
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 0);
  assert.match(root.textContent!, /Could you confirm[\s\S]*agenda\.pdf/);
  assert.equal(root.querySelectorAll("textarea").length, 0);
  await click("Reply");
  assert.equal(calls.at(-1)!.message, "Draft a reply to “A quick decision on Friday” from Alex Chen.");
  assert.equal(calls.filter((c) => c.context).at(-1)!.context.selected_mail[0].id, "<msg-1@example.test>");
  assert.match(statusEl().textContent!, /Asked in the conversation/);
  assert.equal(alertEl().textContent, "");
  await click("Back");
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 8);
});

test("more rows of one group are appended through its immutable continuation", async () => {
  show(f.mailFixture);
  await list();
  answer = (p) => ({ structuredContent: { view: "row", value: { ...f.envelope, key: p.arguments._page, subject: "Next row", reason: "" }, shown: 1,
    ...(p.arguments._page === "fixture-unsure" ? { next: { tool: "status", args: { _page: "fixture-last" } }, truncated: true } : { truncated: false }) } });
  await click("More · unsure");
  assert.deepEqual(calls.filter((c) => c.name), [{ name: "status", arguments: { _page: "fixture-unsure" } }]);
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 9);
  await click("More · unsure");
  assert.deepEqual(calls.filter((c) => c.name).at(-1), { name: "status", arguments: { _page: "fixture-last" } });
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 10);
  assert.equal(button("More · unsure"), undefined);
});

test("a pending send shows the whole message and confirms with the card token; edit never saves clipped text", async () => {
  show(f.pendingFixture);
  assert.match(root.textContent!, /To: Alex Chen[\s\S]*Friday at 10:00 works[\s\S]*This cannot be undone\. Expires in 14 min/);
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "confirmed" } });
  await click("Send");
  assert.deepEqual(tools()[0], { name: "apply", arguments: { pending_id: "pending-1", card_token: "test-card-token", action: "confirm" } });
  assert.deepEqual(tools()[1], { name: "changes", arguments: { set_id: "draft-1" } });
  assert.match(root.textContent!, /sent/);
  assert.equal(button("Send"), undefined);
  show(f.pendingFixture);
  await click("Edit");
  const box = root.querySelector("textarea")!;
  assert.equal(box.value, f.pendingFixture.body);
  box.value = "Shorter.";
  calls = [];
  await click("Save");
  assert.deepEqual(tools()[0], { name: "apply", arguments: { pending_id: "pending-1", card_token: "test-card-token", action: "edit", body: "Shorter." } });
  show({ ...f.pendingFixture, body_next: { tool: "changes", args: { pending_id: "pending-1", part: "6000" } } });
  assert.equal(button("Edit"), undefined);
  show({ ...f.pendingFixture, card_token: undefined });
  assert.equal(button("Send"), undefined);
  assert.match(root.textContent!, /Confirmation is not available here/);
});

test("a closed set allows only discard with the original token", async () => {
  show({ ...f.pendingFixture, confirmation_available: false, editable: false });
  assert.equal(button("Send"), undefined);
  assert.equal(button("Edit"), undefined);
  answer = () => ({ structuredContent: { ...f.pendingFixture, state: "discarded" } });
  await click("Discard");
  assert.deepEqual(tools()[0].arguments, { pending_id: "pending-1", card_token: "test-card-token", action: "discard" });
});

test("an uncertain outcome warns and offers nothing to repeat", () => {
  show(f.uncertainFixture);
  assert.match(alertEl().textContent!, /uncertain/);
  assert.equal(statusEl().textContent, "");
  assert.equal(buttons().length, 0);
});

test("unknown and uncertain receipts warn consistently, and the skipped state has its own label", () => {
  for (const state of ["uncertain", "future_state", "constructor"]) {
    show({ ...f.uncertainFixture, state });
    assert.match(alertEl().textContent!, /do not repeat it/);
    assert.equal(statusEl().textContent, "");
    assert.equal(buttons().length, 0);
  }
  show({ ...f.uncertainFixture, state: "skipped" });
  assert.equal(root.querySelector(".state")!.textContent, "skipped");
});

test("recent changes and a change set read as what happened, with one undo for the set", async () => {
  show(f.recentFixture);
  assert.match(root.textContent!, /Waiting for your confirmation[\s\S]*3 mails archived[\s\S]*Matter updated/);
  answer = () => ({ structuredContent: f.moveFixture });
  await buttons().filter((b) => b.textContent === "Review")[1].click();
  await tick();
  assert.deepEqual(tools()[0], { name: "changes", arguments: { set_id: "local-01jd5q" } });
  assert.match(root.textContent!, /INBOX → Archive[\s\S]*uncertain[\s\S]*Work[\s\S]*created/);
  await click("Undo all");
  assert.deepEqual(tools()[1], { name: "act", arguments: { action: "undo", set_id: "moves:01JD5Q" } });
});

test("the week is grouped by day in the calendar's zone, with end times, all-day events and calendar names", async () => {
  show(f.agendaFixture);
  assert.match(root.textContent!, /Monday, November 16/);
  assert.match(root.textContent!, /All dayRates due/);
  assert.match(root.textContent!, /10:00–11:00Project catch-upWorkMeeting room 2/);
  assert.match(root.textContent!, /11:00Free until 15:30/);
  assert.equal(button("Day").getAttribute("aria-pressed"), "true");
  answer = () => ({ structuredContent: f.weekFixture });
  await click("Week");
  assert.deepEqual(tools()[0], { name: "agenda", arguments: { date: "2026-11-16", view: "week" } });
  assert.equal(root.querySelector("h1")!.textContent, "Week");
  assert.deepEqual([...root.querySelectorAll("h2")].map((h) => h.textContent), ["Monday, November 16", "Tuesday, November 17", "Thursday, November 19", "Friday, November 20"]);
  show({ configured: false });
  assert.match(root.textContent!, /Calendar not configured/);
});

test("an older card is a record: it stops acting and stops telling the model", async () => {
  show(f.mailFixture);
  await list();
  calls = [];
  root.dataset.stale = "1";
  disableStaleControls(root);
  const checkbox = root.querySelector<HTMLInputElement>("input[type=checkbox]")!;
  assert.equal(checkbox.disabled, true);
  assert.equal(checkbox.getAttribute("aria-disabled"), "true");
  assert.equal(checkbox.tabIndex, -1);
  // Clicking the row background on a stale card must not toggle the checkbox or update model context.
  root.querySelector<HTMLElement>(".row")!.click();
  await tick();
  assert.equal(checkbox.checked, false);
  assert.equal(calls.length, 0);
  await pick(0);
  assert.equal(calls.length, 0);
  button("Archive").disabled = false;
  await click("Archive");
  assert.equal(calls.length, 0);
});

test("superseded cards disable buttons, checkboxes, and textareas, keep text readable, and stay disabled after redraw", async () => {
  const channels = new Map<string, Set<FakeBroadcastChannel>>();
  class FakeBroadcastChannel {
    onmessage: ((event: { data: Data }) => void) | null = null;
    constructor(public name: string) {
      if (!channels.has(name)) channels.set(name, new Set());
      channels.get(name)!.add(this);
    }
    postMessage(data: Data) {
      for (const peer of channels.get(this.name) ?? []) {
        if (peer !== this) peer.onmessage?.({ data });
      }
    }
    close() {
      channels.get(this.name)?.delete(this);
    }
  }
  const prevBC = (globalThis as Data).BroadcastChannel;
  (globalThis as Data).BroadcastChannel = FakeBroadcastChannel;
  try {
    const assertAllDisabled = (container: HTMLElement) => {
      const controls = [...container.querySelectorAll<HTMLButtonElement | HTMLInputElement | HTMLTextAreaElement>("button, input, textarea")];
      assert.ok(controls.length > 0, "expected interactive controls");
      for (const control of controls) {
        assert.equal(control.disabled, true, `${control.tagName} should be disabled`);
        assert.equal(control.getAttribute("aria-disabled"), "true", `${control.tagName} should have aria-disabled="true"`);
        assert.equal(control.tabIndex, -1, `${control.tagName} should have tabIndex -1`);
      }
    };
    const fakeApp = (): App => ({
      ...bridge,
      connect: async () => {},
      close: () => {},
    } as unknown as App);

    // 1) Mail list card: superseded by peer seq > seq while focus is on a checkbox, then redrawn on host context change.
    const app1 = fakeApp();
    const mounted1 = mount(root, app1);
    app1.ontoolresult!({ structuredContent: { ...structuredClone(f.mailFixture), seq: 1 } });
    await tick();
    await list();
    const firstBox = root.querySelector<HTMLInputElement>("input[type=checkbox]")!;
    firstBox.focus();
    assert.equal(document.activeElement, firstBox);

    const peerMail = new FakeBroadcastChannel("stagecoach-mail");
    peerMail.postMessage({ id: "newer-peer", seq: 2, hello: true });
    assert.equal(root.dataset.stale, "1");
    const notice = statusEl();
    assert.equal(notice.getAttribute("role"), "status");
    assert.match(notice.textContent!, /read-only/i);
    assert.equal(document.activeElement, notice, "focus should move out of root to the read-only notice");
    assertAllDisabled(root);
    assert.equal(root.getAttribute("aria-hidden"), null, "card text remains exposed to screen readers");
    assert.match(root.textContent!, /A quick decision on Friday/);

    // Trigger host context change redraw: newly rendered controls must stay disabled.
    calls = [];
    host.locale = "zh-CN";
    app1.onhostcontextchanged!(host);
    await tick();
    assertAllDisabled(root);
    assert.equal(calls.length, 0);
    host.locale = "en";
    mounted1.close();
    peerMail.close();

    // 2) Changes card in Edit mode (textarea + Save/Cancel buttons): superseded while focus is inside the textarea.
    const root2 = document.createElement("main");
    document.body.append(root2);
    const app2 = fakeApp();
    const mounted2 = mount(root2, app2);
    app2.ontoolresult!({ structuredContent: { ...structuredClone(f.pendingFixture), seq: 10 }, _meta: { card_tokens: { "pending-1": "test-card-token" } } });
    await tick();
    const editBtn = [...root2.querySelectorAll("button")].find((b) => b.textContent === "Edit")!;
    editBtn.click();
    await tick();
    const textarea = root2.querySelector("textarea")!;
    assert.ok(textarea, "expected edit textarea");
    textarea.focus();
    assert.equal(document.activeElement, textarea);

    const peerChanges = new FakeBroadcastChannel("stagecoach-changes");
    peerChanges.postMessage({ id: "newer-changes", seq: 11, hello: true });
    assert.equal(root2.dataset.stale, "1");
    assert.equal(statusEl().getAttribute("role"), "status");
    assert.match(statusEl().textContent!, /read-only/i);
    assert.equal(document.activeElement, statusEl());
    assertAllDisabled(root2);
    assert.equal(textarea.disabled, true);
    assert.equal(textarea.getAttribute("aria-disabled"), "true");
    assert.equal(textarea.tabIndex, -1);

    // Host context redraw on stale changes card keeps all controls disabled.
    host.locale = "zh-CN";
    app2.onhostcontextchanged!(host);
    await tick();
    assertAllDisabled(root2);
    host.locale = "en";
    mounted2.close();
    peerChanges.close();
    root2.remove();

    // 3) Staleness must not steal focus when document.activeElement is outside root.
    const root3 = document.createElement("main");
    const outside = document.createElement("button");
    outside.textContent = "Outside control";
    document.body.append(outside, root3);
    const app3 = fakeApp();
    const mounted3 = mount(root3, app3);
    app3.ontoolresult!({ structuredContent: { ...structuredClone(f.mailFixture), seq: 20 } });
    await tick();
    outside.focus();
    assert.equal(document.activeElement, outside);
    const peerOutside = new FakeBroadcastChannel("stagecoach-mail");
    peerOutside.postMessage({ id: "newer-outside", seq: 21, hello: true });
    assert.equal(root3.dataset.stale, "1");
    assert.equal(statusEl().getAttribute("role"), "status");
    assert.match(statusEl().textContent!, /read-only/i);
    assertAllDisabled(root3);
    assert.equal(document.activeElement, outside, "staleness must not steal focus from an element outside root");
    mounted3.close();
    peerOutside.close();
    outside.remove();
    root3.remove();

    // 4) An in-flight view-internal async redraw (More with a selected mail) completing after staleness
    // must still render all buttons, checkboxes, and action-bar buttons disabled and non-tabbable.
    const root4 = document.createElement("main");
    document.body.append(root4);
    let resolveMore!: (value: Data) => void;
    const morePending = new Promise<Data>((resolve) => { resolveMore = resolve; });
    const app4 = {
      ...fakeApp(),
      callServerTool: async (p: { name: string; arguments: Data }) => {
        if (p.name === "status" && p.arguments._page === "fixture-unsure") return morePending;
        return bridge.callServerTool(p);
      },
    } as unknown as App;
    const mounted4 = mount(root4, app4);
    app4.ontoolresult!({ structuredContent: { ...structuredClone(f.deckFixture), seq: 30 } });
    await tick();
    [...root4.querySelectorAll("button")].find((b) => b.textContent === "List")!.click();
    await tick();
    // Select one mail so actions() refresh() would enable Archive/Trash/Move/Reply/Add to to-dos if live.
    const box4 = root4.querySelector<HTMLInputElement>("input[type=checkbox]")!;
    box4.checked = true;
    box4.dispatchEvent(new window.Event("change"));
    await tick();
    assert.equal([...root4.querySelectorAll("button")].find((b) => b.textContent === "Archive")!.disabled, false);
    // Start in-flight More request, then mark card stale before it resolves.
    const moreBtn = [...root4.querySelectorAll("button")].find((b) => b.textContent?.startsWith("More"))!;
    moreBtn.click();
    const peerInflight = new FakeBroadcastChannel("stagecoach-mail");
    peerInflight.postMessage({ id: "newer-inflight", seq: 31, hello: true });
    assert.equal(root4.dataset.stale, "1");
    assertAllDisabled(root4);
    // Resolve the in-flight request so mail.ts redraws via new View(...) directly.
    resolveMore({
      structuredContent: {
        view: "rows",
        values: [{
          key: "<msg-99@example.test>", folder: "INBOX", subject: "Late arrival",
          from_name: "Late Sender", from_addr: "late@example.test", date: "2026-11-15T10:00:00Z",
        }],
      },
    });
    await tick();
    assert.match(root4.textContent!, /Late arrival/, "in-flight redraw completed");
    assertAllDisabled(root4);
    const lateBox = [...root4.querySelectorAll<HTMLInputElement>("input[type=checkbox]")].find((c) => c.getAttribute("aria-label") === "Late arrival")!;
    assert.ok(lateBox, "expected newly rendered checkbox");
    assert.equal(lateBox.disabled, true);
    assert.equal(lateBox.getAttribute("aria-disabled"), "true");
    assert.equal(lateBox.tabIndex, -1);
    const archiveAfter = [...root4.querySelectorAll("button")].find((b) => b.textContent === "Archive")!;
    assert.equal(archiveAfter.disabled, true);
    assert.equal(archiveAfter.getAttribute("aria-disabled"), "true");
    assert.equal(archiveAfter.tabIndex, -1);
    mounted4.close();
    peerInflight.close();
    root4.remove();
  } finally {
    (globalThis as Data).BroadcastChannel = prevBC;
  }
});

test("remote text is never parsed as markup", () => {
  const evil = "<img src=x onerror=alert(1)>";
  show({ ...f.mailFixture, groups: { todos: f.page([{ ...f.envelope, subject: evil, from_name: evil, reason: evil }]) } });
  show({ untrusted_mail: { headers: { ...f.envelope, subject: evil }, body_text: evil, attachment_names: [evil] } });
  show({ ...f.pendingFixture, subject: evil, body: evil, to: evil });
  assert.equal(root.querySelectorAll("img").length, 0);
});

test("host styling: variables, fallbacks and safe-area insets are applied", () => {
  theme({ theme: "dark", locale: "zh-CN", safeAreaInsets: { top: 0, right: 0, bottom: 34, left: 0 }, styles: { variables: { "--color-text-primary": "#fafafa", bad: "x" } } });
  const s = document.documentElement.style;
  assert.equal(s.getPropertyValue("--safe-bottom"), "34px");
  assert.equal(s.getPropertyValue("--color-text-primary"), "#fafafa");
  const dark = JSON.parse(readFileSync(new URL("./dark.json", import.meta.url), "utf8"));
  assert.equal(s.getPropertyValue("--fallback-surface"), dark.surface);
  assert.equal(s.getPropertyValue("--fallback-edge"), dark.edge);
  assert.equal(document.documentElement.lang, "zh-CN");
  const css = readFileSync(new URL("../src/style.css", import.meta.url), "utf8");
  assert.equal(css.replace(/var\(--fallback-[a-z]+, #[0-9a-f]+\)/g, "").match(/#[0-9a-f]{3,8}\b/gi), null, "colours only as fallbacks");
  assert.ok(!/<select|overflow:\s*(auto|scroll)/.test(css));
});

test("html lang derives from supported i18n locales and resets when switching back to unsupported or missing locales", () => {
  for (const [input, expected] of [
    ["zh-CN", "zh-CN"],
    ["zh", "zh"],
    ["zh_CN", "zh-CN"],
    ["zh-hans-cn", "zh-Hans-CN"],
    ["en-US", "en-US"],
    ["en_gb", "en-GB"],
    ["en", "en"],
    ["fr-FR", "en"],
    ["de", "en"],
    ["", "en"],
    ["   ", "en"],
    ["zh--CN", "en"],
    [undefined, "en"],
  ] as const) {
    assert.equal(resolvedLocale(input), expected, `resolvedLocale(${String(input)})`);
    theme(input === undefined ? {} : { locale: input });
    assert.equal(document.documentElement.lang, expected, `theme({ locale: ${String(input)} })`);
    assert.equal(translator(input)("Archive"), expected.startsWith("zh") ? "归档" : "Archive");
  }
  theme({ locale: "zh-CN" });
  assert.equal(document.documentElement.lang, "zh-CN");
  theme({ locale: "fr-FR" });
  assert.equal(document.documentElement.lang, "en");
  theme({ locale: "zh-CN" });
  assert.equal(document.documentElement.lang, "zh-CN");
  theme({});
  assert.equal(document.documentElement.lang, "en");
});

// ---- integration review (2026-11-17): the card against the shapes the server really sends
const frag = (value: string, total: number, next?: Data) => ({ structuredContent: { view: "fragment", value, shown: value.length, total, truncated: !!next, ...(next ? { next } : {}) } });

test("a clipped pending send cannot be sent until the whole body is loaded", async () => {
  const body = "Hi Alex,\n\n" + "x".repeat(50) + "\n\nThe part that matters.";
  answer = (p) => p.arguments._page === "b:0" ? frag(body.slice(0, 30), body.length, { tool: "changes", args: { _page: "b:30" } })
    : frag(body.slice(30), body.length);
  show({ view: "changes", ...f.pendingFixture, body: body.slice(0, 20) + "…", body_next: { tool: "changes", args: { _page: "b:0" } } });
  assert.equal(button("Send"), undefined);
  assert.match(root.textContent!, /Load all of it before confirming/);
  await click("Show all");
  assert.equal(tools().length, 2);
  assert.ok(root.textContent!.includes("The part that matters."));
  await click("Send");
  assert.deepEqual(tools().at(-2), { name: "apply", arguments: { pending_id: "pending-1", card_token: "test-card-token", action: "confirm" } });
});

test("an event confirmation says what it will do and needs the snapshots that operation changes", async () => {
  const ev = { id: "e1", uid: "u1", calendar: "Work", title: "Review with Alex", start: { kind: "date_time", value: "2026-11-20T00:00:00Z" },
    end: { kind: "date_time", value: "2026-11-20T01:00:00Z" }, location: "Room 2", attendees: [{ address: "mailto:alex@example.test", status: null }] };
  const pending = { ...f.pendingFixture, kind: "event", operation: "delete", subject: "Review with Alex", to: "", body: "" };
  show({ view: "changes", ...pending });
  assert.equal(button("Confirm"), undefined, "the shell has no snapshot: nothing to confirm yet");
  show({ view: "changes", ...pending, before: ev });
  assert.match(root.textContent!, /Delete this event/);
  assert.match(root.textContent!, /Invitations go to 1 people/);
  assert.match(root.textContent!, /Room 2/);
  assert.ok(root.textContent!.includes("alex@example.test") && !root.textContent!.includes("mailto:"));
  assert.ok(button("Confirm"));

  for (const [operation, before, proposed] of [
    ["create", false, true], ["update", true, true], ["delete", true, false],
    ["rsvp", true, false], ["unknown", true, true],
  ] as const) {
    for (const hasBefore of [false, true]) {
      for (const hasProposed of [false, true]) {
        show({ view: "changes", ...pending, operation, before: hasBefore && ev, proposed: hasProposed && ev });
        assert.equal(Boolean(button("Confirm")), (!before || hasBefore) && (!proposed || hasProposed), operation);
      }
    }
  }
});

test("an unfinished archive still removes what moved and offers undo for it", async () => {
  show({ ...f.mailFixture, view: "status" });
  await list();
  await pick(0, 1);
  answer = (p) => ({ isError: true, content: [{ type: "text", text: "1 of 2 not verified" }], structuredContent: { view: "changes", set_id: "moves:8", incomplete: true,
    changes: f.page([{ key: p.arguments.keys[0], from: "INBOX", to: "Archive", state: "executed", set_id: "moves:8" },
      { key: p.arguments.keys[1], from: "INBOX", to: "Archive", state: "unverified", set_id: "moves:8" }]), calendar: f.page([]), items: f.page([]) } });
  await click("Archive");
  assert.ok(!root.textContent!.includes("A quick decision on Friday"), "the executed row left the list");
  assert.ok(root.textContent!.includes("Lease renewal"), "the unverified row stays");
  assert.ok(button("Undo"));
  assert.match(alertEl().textContent!, /did not finish/);
});

test("a result that arrived in parts is shown whole; a rejected calendar change reads as not done", async () => {
  const view = JSON.stringify({ view: "changes", set_id: "cal:1", incomplete: false, changes: f.page([]), items: f.page([]),
    calendar: f.page([{ set_id: "cal:1", operation: "update", subject: "Dentist", state: "rejected", calendar: "Personal", undo_available: false, incomplete: false, undo_instructions: "" }]) });
  answer = () => frag(view.slice(10), view.length);
  await show({ view: "fragment", value: view.slice(0, 10), shown: 10, total: view.length, truncated: true, next: { tool: "changes", args: { _page: "v:10" } } });
  assert.match(root.textContent!, /Dentist/);
  assert.match(root.textContent!, /not done/);
  assert.doesNotMatch(root.textContent!, /Nothing needs you/);
});

test("later events of a long agenda are one click away", async () => {
  const extra = { id: "event-9", calendar: "Personal", title: "Late swim", start: "2026-11-16T08:00:00Z", end: "2026-11-16T09:00:00Z", attendees: [], busy: true };
  answer = () => ({ structuredContent: { view: "row", value: extra, shown: 1, total: 4, truncated: false } });
  show({ ...f.agendaFixture, events: { ...f.agendaFixture.events, next: { tool: "agenda", args: { _page: "r:3" } } } });
  assert.doesNotMatch(root.textContent!, /Late swim/);
  await click("More");
  assert.match(root.textContent!, /Late swim/);
  assert.equal(button("More"), undefined);
});

/** Lane Z: the server composes set labels (`{set_id, label, at}` rows) and stamps results with
 * `seq`; the card shows the words and the time, never the id, and an older card is read-only. */
test("recent sets are said in words with their time, and no set id reaches the screen", () => {
  show(f.recentFixture);
  assert.match(root.textContent!, /3 mails archived/);
  assert.match(root.textContent!, /Review with Alex added/);
  assert.match(root.textContent!, /Nov 1\d/);
  assert.doesNotMatch(root.textContent!, /local-01jd5q|events-01jd4a|matters-01jd3z/);
});

test("to-dos are their own list: overdue first, done and undone in place, recurring ones read-only", async () => {
  show(f.todoFixture);
  const text = root.textContent!;
  assert.ok(text.indexOf("To-do list") > text.indexOf("Rates due"), "to-dos come after the day's events");
  assert.match(text, /Pay the invoiceOverdue since/);
  assert.equal(root.querySelectorAll(".row").length, 6);
  assert.equal(buttons().filter((b) => b.textContent === "Done").length, 2, "the recurring to-do has no Done");
  answer = () => ({ structuredContent: { set_id: "cal-9", incomplete: false, calendar: f.page([{ set_id: "cal-9", state: "executed", operation: "update" }]) } });
  await click("Done");
  assert.deepEqual(tools()[0], { name: "act", arguments: { action: "complete_todo", calendar: "todo", id: "todo-1.ics", expected_revision: '"r1"' } });
  assert.match(root.textContent!, /Pay the invoice.*done/);
  // Undo writes a new revision: the next Done must use the one read after it.
  const fresh = structuredClone(f.todoFixture);
  fresh.todos.items[0].revision = '"r9"';
  answer = (p) => ({ structuredContent: p.name === "agenda" ? fresh : { set_id: "cal-9", incomplete: false } });
  await click("Undo");
  await tick();
  assert.deepEqual(tools()[1], { name: "act", arguments: { action: "undo", set_id: "cal-9" } });
  assert.deepEqual(tools()[2], { name: "agenda", arguments: { date: "2026-11-16", view: "day" } });
  assert.equal(buttons().filter((b) => b.textContent === "Done").length, 2);
  await click("Done");
  assert.equal(tools()[3].arguments.expected_revision, '"r9"');
});

test("after an undo whose re-read fails, the to-do is not offered with its old revision", async () => {
  show(f.todoFixture);
  answer = () => ({ structuredContent: { view: "changes", set_id: "cal-9", incomplete: false, calendar: f.page([{ set_id: "cal-9", state: "executed" }]) } });
  await click("Done");
  answer = (p) => (p.name === "agenda" ? { isError: true, content: [{ type: "text", text: "calendar unavailable" }], structuredContent: {} } : { structuredContent: { incomplete: false } });
  await click("Undo");
  await tick();
  assert.match(alertEl().textContent!, /calendar unavailable/);
  assert.equal(buttons().filter((b) => b.textContent === "Done").length, 1, "only the other to-do");
});

test("completing a to-do that needs confirmation shows the confirmation, never done", async () => {
  for (const state of ["pending", "unverified"]) {
    show(f.todoFixture);
    const waiting = {
      state, kind: "event", operation: "update", subject: "Pay the invoice", set_id: "cal-5", pending_id: "p5", confirmation_available: true, incomplete: false,
      before: { component: "todo", title: "Pay the invoice", calendar: "todo", status: "NEEDS-ACTION", attendees: [{ address: "mailto:a@example.test" }] },
      proposed: { component: "todo", title: "Pay the invoice", calendar: "todo", status: "COMPLETED", attendees: [{ address: "mailto:a@example.test" }] },
    };
    answer = () => ({
      structuredContent: { view: "changes", set_id: "cal-5", incomplete: false, calendar: f.page([]), changes: f.page([]), items: f.page([waiting]) },
      _meta: { card_tokens: { p5: "token" } },
    });
    await click("Done");
    assert.equal(button("Undo"), undefined, state);
    assert.doesNotMatch(root.textContent!, /To-do list/, state);
    assert.match(root.textContent!, /Change this to-do[\s\S]*not completed[\s\S]*completed/);
    assert.equal(Boolean(button("Confirm")), state === "pending", state);
  }
});

test("a deadline is a day in the calendar's zone, whatever zone the browser is in", () => {
  const data = structuredClone(f.todoFixture);
  data.todos.items[0].due = "2026-11-09T13:00:00+00:00"; // Sydney midnight of 10 November
  show(data);
  assert.match(root.textContent!, /Overdue since Nov 10(?! \d)/);
  assert.match(root.textContent!, /Due Nov 16 17:00/);
});

test("the inline agenda counts to-dos and overdue ones without listing them", () => {
  inline();
  show(f.todoFixture);
  assert.deepEqual([...root.querySelectorAll(".tags .tag")].map((t) => t.textContent), ["3 to-dos", "1 overdue"]);
  show({ ...f.todoFixture, unreadable: 2 });
  assert.match(root.textContent!, /2 to-dos could not be read/);
  assert.equal(root.querySelectorAll(".row").length, 3);
});

test("a mail becomes a to-do only where the server can do it, and the to-do can be undone", async () => {
  show(f.mailFixture);
  assert.equal(button("Add to to-dos"), undefined);
  show({ ...f.mailFixture, todo_available: true });
  await list();
  await pick(0);
  answer = () => ({ structuredContent: { set_id: "cal-7", incomplete: false, calendar: f.page([{ set_id: "cal-7", state: "executed", operation: "create" }]) } });
  await click("Add to to-dos");
  const first = calls.find((c) => c.name === "act")!;
  assert.equal(first.arguments.action, "todo");
  assert.ok(first.arguments.key && first.arguments.folder);
  assert.match(root.textContent!, /Added to to-dos/);
  answer = () => ({ structuredContent: { set_id: "cal-7", incomplete: false } });
  await click("Undo");
  assert.deepEqual(calls.filter((c) => c.name === "act")[1].arguments, { action: "undo", set_id: "cal-7" });
  assert.match(statusEl().textContent!, /Removed from to-dos/);
});

test("a dated to-do from a later page goes before the undated ones", async () => {
  const data = structuredClone(f.todoFixture);
  data.todos.next = { tool: "agenda", args: { _page: "r:2" } };
  show(data);
  answer = () => ({ structuredContent: { view: "row", value: { id: "todo-9.ics", calendar: "todo", title: "Renew the pass", due: "2026-11-16T07:00:00Z", overdue: false, revision: '"r9"', completable: true } } });
  await click("More");
  await tick();
  const text = root.textContent!;
  const order = ["Pay the invoice", "Book the car service", "Renew the pass", "Water the plants"].map((s) => text.indexOf(s));
  assert.ok(order.every((n, i) => n > 0 && (!i || n > order[i - 1])), order.join());
});

test("a matter question offers each answer and opens its linked mail", async () => {
  const fixture: Data = structuredClone(f.todoFixture);
  fixture.todos.items[0].matter = { uid: "fixture", next_step: "Check the bill", question: { text: "You replied: is this step done?", id: "q1", answers: ["wait", "keep_open"] }, mails: f.page([{ key:"k1", folder:"Archive", subject:"Bill", sender:"shop@example.test" }]) };
  show(fixture);
  assert.match(root.textContent!, /Check the bill/);
  assert.ok(button("Keep open"));
  answer = p => ({ structuredContent: p.name === "agenda" ? f.todoFixture : p.name === "read" ? f.readFixture : { incomplete:false } });
  await click("Move to waiting");
  assert.deepEqual(tools()[0], { name:"act", arguments:{ action:"answer_matter", uid:"fixture", question_id:"q1", answer:"wait" } });
  show(fixture);
  await click("Bill · shop@example.test");
  assert.deepEqual(tools().at(-1), { name:"read", arguments:{ key:"k1", folder:"Archive" } });
  assert.match(root.textContent!, /Could you confirm/, "the linked mail replaces the agenda");
  assert.doesNotMatch(root.textContent!, /Nothing needs you/, "no empty mail list in its place");
  await click("Back");
  assert.match(root.textContent!, /Check the bill/, "Back returns to the agenda it was opened from");
  assert.ok(!calls.some((c) => c.name === "status"), "and never detours through status");
});

test("uncertain linked mail shows its location status without a read action", () => {
  const fixture: Data = structuredClone(f.todoFixture);
  fixture.todos.items[0].matter = {uid:"one", mails:f.page([{subject:"Bill",sender:"Shop",key:"k"}])};
  show(fixture);
  assert.match(root.textContent!, /Bill · Shop · Mail location unknown/);
  assert.ok(![...root.querySelectorAll("button")].some(b=>b.textContent?.includes("Bill")));
});

test("deleted matters have both translated answers without a calendar revision", () => {
  host.locale = "zh";
  const fixture:Data = structuredClone(f.todoFixture);
  Object.assign(fixture.todos.items[0], { revision:null, completable:false, matter:{uid:"m",mails:f.page([]), question:{id:"q",text:"The to-do was deleted: not doing it, or deleted by mistake?",answers:["cancel","restore"]}} });
  show(fixture);
  assert.ok(button("不再处理"));
  assert.ok(button("恢复待办"));
});

test("a saved answer says when its decision will be recorded", () => {
  show({ ...f.moveFixture, memory_pending: true });
  assert.match(statusEl().textContent!, /The next sync will record your decision/);
  assert.equal(alertEl().textContent, "");
  host.locale = "zh";
  show({ ...f.moveFixture, memory_pending: true });
  assert.match(statusEl().textContent!, /下次同步会记录你的决定/);
  assert.equal(alertEl().textContent, "");
});

test("Undo all shows the corrected matter and the refusal from the same call", async () => {
  show(f.moveFixture);
  answer = ({ name }) => ({ structuredContent: name === "act" ? {
    ...f.moveFixture, set_id: "correction", incomplete: true, changes: f.page([]),
    calendar: f.page([{ subject: "Invoice", operation: "undo_matter", calendar: "Waiting", state: "executed" }]),
    undo_note: "Permit: the to-do changed",
  } : f.moveFixture });
  await click("Undo all");
  assert.match(root.textContent!, /Invoice/);
  assert.match(root.textContent!, /Waiting[\s\S]*Matter restored/);
  assert.match(alertEl().textContent!, /Permit: the to-do changed/);
});

test("a clipped matter refusal opens the full reason beside its correction", async () => {
  const details = { tool: "changes", args: { _page: "refusal" } };
  show({ ...f.moveFixture, undo_note: "Permit…", details });
  answer = () => ({ structuredContent: { view: "fragment", value: "Permit was edited on the phone.", total: 31 } });
  await click("Show all");
  assert.deepEqual(tools()[0], { name: details.tool, arguments: details.args });
  assert.match(alertEl().textContent!, /Permit was edited on the phone/);
  assert.match(root.textContent!, /Review with Alex/);
});

test("a successful matter undo shows the returned calendar correction", async () => {
  show(f.moveFixture);
  answer = ({ name }) => ({ structuredContent: name === "act" ? {
    ...f.moveFixture, set_id: "correction", incomplete: false, changes: f.page([]),
    calendar: f.page([{ subject: "Permit", operation: "undo_matter", calendar: "Action", state: "executed" }]),
  } : f.moveFixture });
  await click("Undo all");
  assert.match(root.textContent!, /PermitActionMatter restored/);
});

test("imported questions retain their exact wording in both locales", async () => {
  for (const locale of ["en", "zh-CN"]) {
    host.locale = locale;
    for (const text of ["Review section {0} with the owner", "constructor"]) {
      const fixture = structuredClone(f.matterFixture);
      fixture.todos.items[0].matter.question.text = text;
      await show(fixture);
      assert.ok([...root.querySelectorAll("p")].some(p => p.textContent === text));
    }
  }
});


test("fragmented list pages append rows and preserve the next page", async () => {
  const next = { tool: "status", args: { _page: "following" } };
  const page = JSON.stringify({ view: "status", groups: { unsure: f.page([
    { ...f.envelope, key: "fragment-row-1", subject: "First recovered row" },
    { ...f.envelope, key: "fragment-row-2", subject: "Second recovered row" },
  ]) } });
  const middle = Math.floor(page.length / 2);
  answer = (p) => p.arguments._page === "fixture-unsure"
    ? frag(page.slice(0, middle), page.length, { tool: "status", args: { _page: "fragment-tail" } })
    : p.arguments._page === "fragment-tail" ? frag(page.slice(middle), page.length, next)
    : { structuredContent: { view: "row", value: { ...f.envelope, key: "last-row", subject: "Final recovered row" }, shown: 1, truncated: false } };
  show(f.mailFixture);
  await list();
  await click("More · unsure");
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 10);
  assert.match(root.textContent!, /First recovered row/);
  assert.match(root.textContent!, /Second recovered row/);
  await click("More · unsure");
  assert.deepEqual(calls.filter((c) => c.name).at(-1), { name: "status", arguments: { _page: "following" } });
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 11);
  assert.match(root.textContent!, /Final recovered row/);
  assert.equal(button("More · unsure"), undefined);
});

test("agenda reports matter binding conflicts without exposing internal identifiers", () => {
  host.locale = "zh";
  show({ ...f.agendaFixture, message: {text: "Matter private-id: ambiguous binding"} });
  assert.match(root.textContent!, /部分事项关联需要核对/);
  assert.ok(!root.textContent!.includes("private-id"));
});

// ---- decisions: one call, one calm card; the deck; the way back; two taps
const acts = () => calls.filter((c) => c.name === "act");
const moved = (to: string, set: string) => (p: Data) => ({ structuredContent: { set_id: set, incomplete: false, changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to, state: "executed", set_id: set }))) } });

test("the inline card says what needs the person and offers one recommended action beside Open", async () => {
  inline();
  show(f.deckFixture);
  assert.match(root.textContent!, /Needs you9/);
  // A calm summary of what waits, never the size of the Inbox.
  assert.deepEqual([...root.querySelectorAll(".tags .tag")].map((t) => t.textContent), ["3 to-dos", "1 event to review", "2 unsure mails", "1 unjudgeable mail", "1 waiting for your confirmation", "1 open questions"]);
  assert.ok(!root.textContent!.includes("30"));
  assert.equal(root.querySelectorAll(".row").length, 1);
  assert.deepEqual(buttons().map((b) => b.textContent), ["Add to to-dos", "Open"]);
  // Accepting does the one thing, says it, and the next recommendation takes its place.
  answer = () => ({ structuredContent: { set_id: "cal:3", incomplete: false, calendar: f.page([{ set_id: "cal:3", state: "executed", operation: "create" }]) } });
  await click("Add to to-dos");
  assert.deepEqual(acts().at(-1), { name: "act", arguments: { action: "todo", key: "<msg-1@example.test>", folder: "INBOX" } });
  assert.match(root.textContent!, /Added to to-dos/);
  assert.ok(root.textContent!.includes("Your statement is ready"), "the next mail with a recommendation");
  assert.deepEqual(buttons().map((b) => b.textContent), ["Archive", "Open"]);
  // A to-do is recommended only where the server says mail can become one.
  show({ ...f.deckFixture, todo_available: false });
  assert.ok(!root.textContent!.includes("Add to to-dos"));
  // With nothing recommended: a few rows, how many more, and a way in.
  const plain = structuredClone(f.deckFixture);
  for (const rows of Object.values(plain.groups) as Data[]) for (const row of rows.items) delete row.suggestion;
  show(plain);
  assert.equal(root.querySelectorAll(".row").length, 4);
  assert.match(root.textContent!, /5 more/);
  assert.deepEqual(buttons().map((b) => b.textContent), ["Open"]);
  // Nothing to decide: said in so many words, and nothing to tap.
  show({ ...f.mailFixture, needs_you: 0, decisions: {}, counts: {}, pending: [], groups: { todos: f.page([]), waiting: f.page([]), unsure: f.page([]), unjudgeable: f.page([]) } });
  assert.match(root.textContent!, /Nothing needs you/);
  assert.equal(buttons().length, 0);
});

test("the deck takes one mail at a time, acts on it, moves on and offers undo without a running total", async () => {
  show(f.deckFixture);
  const text = root.textContent!;
  assert.deepEqual([...root.querySelectorAll(".tags .tag")].map((t) => t.textContent), ["3 to-dos", "1 event to review", "2 unsure mails", "1 unjudgeable mail", "1 waiting for your confirmation", "1 open questions"]);
  assert.doesNotMatch(text, /\d+ of \d+/, "no running total");
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 0, "nothing to select: one mail is in focus");
  assert.ok(text.includes("A quick decision on Friday") && !text.includes("Lease renewal"), "one mail in focus");
  assert.equal(button("One at a time").getAttribute("aria-pressed"), "true");
  assert.match(text, /Waiting for your confirmation[\s\S]*Expires in \d+ min/, "a prepared send stays in sight");
  // M3 deck: the mail on its card, Stagecoach's recommendation in a callout, the primary action filled and the rest tonal.
  const card = [...root.querySelectorAll<HTMLElement>("article.card")].at(-1)!;
  assert.ok(card, "the focused mail sits on an M3 card");
  assert.equal(card.querySelector(".subject")!.textContent, "A quick decision on Friday");
  assert.equal(card.querySelector(".callout")!.textContent, "Asks you to choose a date", "the reason is a callout apart from the mail");
  assert.equal(card.querySelector(".tag")!.textContent, "to-do", "the category sits as a clean tag beside the sender");
  assert.ok(button("Add to to-dos").classList.contains("primary"), "the recommended action is the one filled button");
  for (const label of ["Archive", "Trash", "Move…", "Reply"]) assert.ok(button(label).classList.contains("tonal"), `${label} is tonal`);
  assert.equal(button("Add to to-dos").dataset.focusKey, "mail:primary", "the to-do is the recommendation here, so it is the filled button, not a tonal twin");
  assert.ok(button("Show message").classList.contains("text"));
  assert.equal(button("Previous"), undefined, "nothing to step back to on the first mail");
  for (const label of ["Add to to-dos", "Archive", "Trash", "Move…", "Reply", "Show message", "Skip"]) assert.ok(button(label), label);
  // The open matter question is answered where it stands: its card, the mail it is about, and the answers it takes.
  assert.match(root.textContent!, /Open questions1[\s\S]*Invoice for November[\s\S]*Check the amount before paying\./);
  assert.match(root.textContent!, /You replied: is this step done\?/);
  assert.ok(button("billing@example.test"), "the linked mail opens in place without duplicating the matter title");
  assert.ok(button("Move to waiting") && button("Keep open"));
  assert.equal(button("Previous"), undefined);
  // The model is told which mail is in focus, once per mail, and on which surface and mode.
  await tick();
  const focus = calls.filter((c) => c.context);
  assert.equal(focus.length, 1);
  assert.deepEqual(focus[0].context.selected_mail.map((m: Data) => m.id), ["<msg-1@example.test>"]);
  // Skip moves on without acting.
  await click("Skip");
  assert.ok(root.textContent!.includes("Lease renewal") && !root.textContent!.includes("A quick decision"));
  assert.equal(acts().length, 0);
  assert.deepEqual(calls.filter((c) => c.context).at(-1).context.selected_mail[0].id, "<msg-2@example.test>");
  // Archiving the focused mail moves the deck on and leaves an undo, out of the way.
  answer = moved("Archive", "moves:deck");
  await click("Archive");
  assert.deepEqual(acts().at(-1), { name: "act", arguments: { action: "archive", keys: ["<msg-2@example.test>"], folder: "INBOX" } });
  assert.match(root.textContent!, /1 moved to Archive/);
  assert.ok(root.textContent!.includes("Parent-teacher interview"), "the next mail is in focus");
  assert.ok(!root.textContent!.includes("Lease renewal"));
  // Undo puts the mail back in front of the person, where it was, without reloading.
  answer = () => ({ structuredContent: { incomplete: false, changes: f.page([]) } });
  await click("Undo");
  assert.deepEqual(acts().at(-1), { name: "act", arguments: { action: "undo", set_id: "moves:deck" } });
  assert.match(statusEl().textContent!, /Moved back/);
  assert.ok(root.textContent!.includes("Lease renewal"), "the undone mail is back in focus");
  assert.ok(!calls.some((c) => c.name === "status"));
  // An event candidate says why it waits and is settled in the conversation.
  await click("Skip");
  await click("Skip");
  assert.match(root.textContent!, /Events to review/);
  assert.match(root.textContent!, /Dentist[\s\S]*Rescheduled event/);
  assert.ok(!root.textContent!.includes("reschedule") && !root.textContent!.includes("<msg-9"));
  await click("Review in conversation");
  assert.deepEqual(calls.at(-1), { message: "Review the event “Dentist” at 2026-11-18T03:00:00Z from the mail “Your appointment on Thursday” (Clinic): create it, update the calendar, or tell me it is not ready." });
  assert.match(statusEl().textContent!, /Asked in the conversation: review the event/);
  // Trash is a first-class action here too.
  answer = moved("Trash", "moves:bin");
  await click("Trash");
  assert.deepEqual(acts().at(-1)!.arguments, { action: "trash", keys: ["<msg-9@example.test>"], folder: "INBOX" });
  assert.match(root.textContent!, /1 moved to Trash/);
  // The body opens in place when wanted.
  assert.equal(root.querySelectorAll("pre").length, 0);
  answer = () => ({ structuredContent: { ...f.readFixture, untrusted_mail: { ...f.readFixture.untrusted_mail, headers: { ...f.readFixture.untrusted_mail.headers, key: "<msg-6@example.test>" } } } });
  await click("Show message");
  assert.deepEqual(calls.filter((c) => c.name).at(-1), { name: "read", arguments: { key: "<msg-6@example.test>", folder: "INBOX" } });
  assert.match(root.textContent!, /Could you confirm[\s\S]*book the room by Wednesday/);
  // The whole list is one tap away and back.
  await click("List");
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 8);
  await click("One at a time");
  assert.ok(button("Skip"));
  // The quick jump opens the prepared send exactly where it is reviewed.
  answer = () => ({ structuredContent: f.moveFixture });
  await click("Review");
  assert.deepEqual(calls.filter((c) => c.name).at(-1), { name: "changes", arguments: { set_id: "draft-1", pending_id: "pending-1" } });
});

test("skipped mail is not lost: the deck says when it has come to the end and starts over", async () => {
  show(f.mailFixture);
  for (let i = 0; i < 6; i++) await click("Skip");
  assert.match(root.textContent!, /Nothing left to review/);
  await click("Start over");
  assert.ok(root.textContent!.includes("A quick decision on Friday"));
});

test("a mail opened from the agenda returns there with Back, and acting on it keeps that way back", async () => {
  const agenda = structuredClone(f.reviewFixture);
  const label = "Your appointment on Thursday · clinic@example.test";
  show(agenda);
  answer = () => ({ structuredContent: f.readFixture });
  await click(label);
  assert.deepEqual(tools().at(-1), { name: "read", arguments: { key: "booking@example.test", folder: "Inbox" } });
  assert.match(root.textContent!, /Could you confirm/, "the linked mail replaces the agenda");
  assert.doesNotMatch(root.textContent!, /Nothing needs you/, "no empty mail list in its place");
  await click("Back");
  assert.match(root.textContent!, /Dentist/, "Back returns to the agenda it was opened from");
  assert.ok(!calls.some((c) => c.name === "status"), "and never detours through status");
  // Filing the opened mail: the undo stays in this view, and so does the way back.
  calls = [];
  show(agenda);
  answer = (p) => ({ structuredContent: p.name === "read" ? f.readFixture : { set_id: "moves:7", incomplete: false, changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:7" }))) } });
  await click(label);
  await click("Archive");
  // Filed as the mail that was read, by the identity the read returned.
  assert.deepEqual(acts().at(-1), { name: "act", arguments: { action: "archive", keys: ["<msg-1@example.test>"], folder: "INBOX" } });
  assert.match(root.textContent!, /1 moved to Archive/);
  assert.doesNotMatch(root.textContent!, /Nothing needs you/);
  assert.ok(button("Back") && button("Undo"));
  assert.ok(button("Archive").disabled, "a filed mail is not offered for filing twice");
  answer = () => ({ structuredContent: { incomplete: false, changes: f.page([]) } });
  await click("Undo");
  assert.deepEqual(acts().at(-1), { name: "act", arguments: { action: "undo", set_id: "moves:7" } });
  assert.match(statusEl().textContent!, /Moved back/);
  assert.equal(alertEl().textContent, "");
  assert.ok(button("Back") && !button("Undo"));
  assert.ok(!calls.some((c) => c.name === "status"), "undo kept the context");
  await click("Back");
  assert.match(root.textContent!, /Dentist/);
});

test("an inline confirmation shows the whole item unclamped and takes two taps, standing down only on Cancel", async (t) => {
  inline();
  const data = { ...f.pendingFixture, inline_ok: true };
  show(data);
  // The whole message is in view, never a clamped preview, with exactly two actions.
  assert.equal(root.querySelectorAll(".clamp").length, 0);
  assert.match(root.textContent!, /To: Alex Chen[\s\S]*Friday at 10:00 works[\s\S]*This cannot be undone\. Expires in 14 min/);
  assert.deepEqual(buttons().map((b) => b.textContent), ["Send", "Discard"]);
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "confirmed" } });
  await click("Send");
  assert.equal(calls.length, 0, "the first tap only arms");
  // Armed, the two actions are the second tap and Cancel: still two, never a third.
  assert.deepEqual(buttons().map((b) => b.textContent), ["Tap again to send", "Cancel"]);
  assert.equal(statusEl().textContent, "Tap again to send");
  assert.equal(alertEl().textContent, "");
  await click("Tap again to send");
  assert.deepEqual(calls[0], { name: "apply", arguments: { pending_id: "pending-1", card_token: "test-card-token", action: "confirm" } });
  assert.equal(button("Send"), undefined, "a sent message is not offered for sending again");
  // Disarmed, the second action discards in one tap: the item is still only prepared.
  show(data);
  calls = [];
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "discarded" } });
  await click("Discard");
  assert.deepEqual(calls[0], { name: "apply", arguments: { pending_id: "pending-1", card_token: "test-card-token", action: "discard" } });
  // A real `send` tool response wraps the single pending item inside a ChangeSet envelope:
  // inline mode still renders the item directly with no outer "Changes" heading or 3rd "Refresh" button.
  show({
    view: "changes", set_id: "draft-1", incomplete: false,
    changes: f.page([]), calendar: f.page([]),
    items: f.page([{ ...f.pendingFixture, inline_ok: true }]),
  });
  assert.deepEqual([...root.querySelectorAll("button")].map((b) => b.textContent), ["Send", "Discard"]);
  assert.equal(root.querySelectorAll(".clamp").length, 0);
  // Without the server's word that the whole item is here, the inline card stays a way in.
  show(f.pendingFixture);
  assert.equal(button("Send"), undefined);
  assert.ok(button("Open"));
  // The arm keeps no clock (WCAG 2.2.1: a confirmation never depends on how fast the person
  // reacts): it stands down only on Cancel, and a later tap arms again. (While the clock is
  // mocked the test waits with setImmediate, which keeps its own real time.)
  const moment = () => new Promise<void>((r) => setImmediate(r));
  t.mock.timers.enable({ apis: ["setTimeout"] });
  try {
    show(data);
    calls = [];
    answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "confirmed" } });
    button("Send").click();
    await moment();
    assert.ok(button("Tap again to send") && button("Cancel"));
    t.mock.timers.tick(3000);
    t.mock.timers.tick(60000);
    assert.ok(button("Tap again to send") && !button("Send"), "the arm holds: nothing expires");
    assert.equal(statusEl().textContent, "Tap again to send");
    button("Cancel").click();
    await moment();
    assert.deepEqual(buttons().map((b) => b.textContent), ["Send", "Discard"], "Cancel stands down");
    assert.equal(statusEl().textContent, "", "and the status line is clear again");
    assert.equal(alertEl().textContent, "", "and the alert line is clear");
    assert.equal(calls.length, 0, "Cancel neither sent nor discarded anything");
    button("Send").click();
    await moment();
    assert.ok(button("Tap again to send"), "a new first tap");
    assert.equal(calls.length, 0, "nothing was sent by the separate tap");
    button("Tap again to send").click();
    await moment();
    assert.deepEqual(calls[0], { name: "apply", arguments: { pending_id: "pending-1", card_token: "test-card-token", action: "confirm" } });
  } finally {
    t.mock.timers.reset();
  }
  // An event confirmation arms with its own words.
  const ev = { id: "e1", uid: "u1", calendar: "Work", title: "Review with Alex", start: { kind: "date_time", value: "2026-11-20T00:00:00Z" }, end: { kind: "date_time", value: "2026-11-20T01:00:00Z" }, attendees: [] };
  show({ ...f.pendingFixture, inline_ok: true, kind: "event", operation: "create", subject: "Review with Alex", to: "", body: "", proposed: ev });
  assert.deepEqual(buttons().map((b) => b.textContent), ["Confirm", "Discard"]);
  button("Confirm").click();
  await tick();
  assert.ok(button("Tap again to confirm"));
});

test("Trash is offered beside Archive in the list", async () => {
  show(f.mailFixture);
  await list();
  assert.ok(button("Trash").disabled, "nothing selected, nothing to trash");
  await pick(2);
  assert.ok(!button("Trash").disabled);
  answer = moved("Trash", "moves:bin");
  await click("Trash");
  assert.deepEqual(acts().at(-1), { name: "act", arguments: { action: "trash", keys: ["<msg-3@example.test>"], folder: "INBOX" } });
  assert.match(root.textContent!, /1 moved to Trash/);
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 7);
});

test("mail from one folder is filed together, however many are selected; two folders say so", async () => {
  const rows = Array.from({ length: 25 }, (_, i) => ({ ...f.envelope, key: `<msg-${100 + i}@example.test>`, subject: `Unsorted ${i}`, date: "2026-11-15T09:00:00Z", reason: "", ...(i === 24 ? { folder: "Archive" } : {}) }));
  show({ ...f.mailFixture, groups: { ...f.mailFixture.groups, pending_classification: f.page(rows) } });
  await list();
  const all = [...root.querySelectorAll<HTMLInputElement>("input[type=checkbox]")];
  assert.equal(all.length, 33, "8 listed + 25 unsorted");
  // The first eight rows are the other groups; the unsorted ones are Inbox mail but the last, which sits in Archive.
  for (const box of all.slice(8, 32)) { box.checked = true; box.dispatchEvent(new window.Event("change")); }
  await tick();
  assert.ok(!button("Archive").disabled && !button("Trash").disabled, "24 mails of one folder file together");
  assert.doesNotMatch(root.textContent!, /at most/, "no cap is mentioned; the only remark is about replying to one mail");
  // One mail from another folder in the selection: the movers stop and the hint says why.
  all[32].checked = true;
  all[32].dispatchEvent(new window.Event("change"));
  await tick();
  assert.equal(button("Archive").disabled, true);
  assert.equal(root.querySelector(".hint")!.textContent, "Select mail from one folder.");
});

test("a continuation page of several rows appends them all and keeps the next page", async () => {
  show(f.mailFixture);
  await list();
  // The first continuation page carries two rows packed together, then names the page after it.
  answer = (p) => ({ structuredContent: p.arguments._page === "fixture-unsure"
    ? { view: "rows", values: [{ ...f.envelope, key: "packed-1", subject: "Packed one", reason: "" }, { ...f.envelope, key: "packed-2", subject: "Packed two", reason: "" }],
      shown: 2, total: 3, truncated: true, next: { tool: "status", args: { _page: "fixture-last" } } }
    : { view: "row", value: { ...f.envelope, key: "packed-3", subject: "Packed three", reason: "" }, shown: 1, total: 3, truncated: false } });
  await click("More · unsure");
  assert.deepEqual(calls.filter((c) => c.name), [{ name: "status", arguments: { _page: "fixture-unsure" } }]);
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 10, "both rows of the page were appended");
  assert.match(root.textContent!, /Packed one[\s\S]*Packed two/);
  assert.ok(button("More · unsure"), "the page's own next call continues the list");
  await click("More · unsure");
  assert.deepEqual(calls.filter((c) => c.name).at(-1), { name: "status", arguments: { _page: "fixture-last" } });
  assert.equal(root.querySelectorAll("input[type=checkbox]").length, 11);
  assert.match(root.textContent!, /Packed three/);
  assert.equal(button("More · unsure"), undefined);
});

test("the agenda lists event candidates to review and hands them to the conversation", async () => {
  show(f.reviewFixture);
  assert.match(root.textContent!, /Events to review1/);
  assert.match(root.textContent!, /DentistRescheduled event · Nov 18/);
  assert.ok(!root.textContent!.includes("reschedule") && !root.textContent!.includes("booking@example"));
  await click("Review in conversation");
  assert.deepEqual(calls.find((c) => c.message)!.message, "Review the event “Dentist” at 2026-11-18T03:00:00Z from the mail “Your appointment on Thursday” (clinic@example.test): create it, update the calendar, or tell me it is not ready.");
  assert.match(statusEl().textContent!, /Asked in the conversation: review the event/);
  assert.equal(alertEl().textContent, "");
});

test("the inline agenda answers a question with one or two offered answers, and otherwise just opens", async () => {
  inline();
  show(f.matterFixture);
  assert.match(root.textContent!, /You replied: is this step done\?/);
  assert.deepEqual(buttons().map((b) => b.textContent), ["Move to waiting", "Keep open"]);
  answer = (p) => ({ structuredContent: p.name === "agenda" ? f.todoFixture : { incomplete: false } });
  await click("Keep open");
  assert.deepEqual(acts().at(-1), { name: "act", arguments: { action: "answer_matter", uid: "matter-1", question_id: "q1", answer: "keep_open" } });
  assert.deepEqual(calls.filter((c) => c.name === "agenda").at(-1), { name: "agenda", arguments: { date: "2026-11-16", view: "day" } });
  // The answer is recorded, the question is gone, and the card is a summary again.
  assert.equal(statusEl().textContent, "Answer recorded.");
  assert.equal(alertEl().textContent, "");
  assert.deepEqual(buttons().map((b) => b.textContent), ["Open"]);
  // More answers than the card has room for: open.
  const wide = structuredClone(f.matterFixture);
  wide.todos.items[0].matter.question.answers = ["wait", "keep_open", "restore"];
  show(wide);
  assert.ok(!button("Keep open"));
  assert.deepEqual(buttons().map((b) => b.textContent), ["Open"]);
});

test("row-level Undo reverses one move or calendar change without undoing the whole set", async () => {
  const mixed = {
    view: "changes",
    set_id: "moves:mix",
    incomplete: false,
    changes: f.page([
      { id: 11, key: "<a@x>", from: "Inbox", to: "Archive", state: "executed", label: "First mail" },
      { id: 12, key: "<b@x>", from: "Inbox", to: "Archive", state: "executed", undone_by: 99, label: "Already undone" },
      { id: 13, key: "<c@x>", from: "Inbox", to: "Archive", state: "unverified", label: "Uncertain mail" },
    ]),
    calendar: f.page([
      { change_id: 21, set_id: "moves:mix", operation: "create", subject: "Dentist", calendar: "Personal", state: "executed", undo_available: true, incomplete: false },
      { change_id: 22, set_id: "moves:mix", operation: "create", subject: "Shared", calendar: "Work", state: "executed", undo_available: false, incomplete: false },
    ]),
    items: f.page([]),
  };
  show(mixed);
  // Only the reversible move (#11) and reversible calendar item (#21) get row-level Undo buttons.
  assert.equal(buttons().filter((b) => b.textContent === "Undo").length, 2);
  assert.ok(button("Undo all"));
  answer = (p) => ({ structuredContent: p.name === "act" ? { incomplete: false, changes: f.page([]), calendar: f.page([]) } : mixed });
  buttons().filter((b) => b.textContent === "Undo")[0].click();
  await tick();
  assert.deepEqual(tools()[0], { name: "act", arguments: { action: "undo_item", move_id: 11 } });
  assert.deepEqual(tools()[1], { name: "changes", arguments: { set_id: "moves:mix" } });
  calls = [];
  buttons().filter((b) => b.textContent === "Undo")[1].click();
  await tick();
  assert.deepEqual(tools()[0], { name: "act", arguments: { action: "undo_item", change_id: 21 } });
  assert.deepEqual(tools()[1], { name: "changes", arguments: { set_id: "moves:mix" } });
});

async function activate(label: string) {
  const target = button(label);
  assert.ok(target, `no button "${label}" in: ${buttons().map((b) => b.textContent).join(" | ")}`);
  target.focus();
  target.click();
  await tick();
}

test("initial render and background redraws never steal focus from outside root, and no positive tabindex exists", async () => {
  const outside = document.createElement("button");
  outside.textContent = "Host composer";
  document.body.append(outside);
  outside.focus();
  assert.equal(document.activeElement, outside);

  for (const data of [f.deckFixture, f.mailFixture, f.agendaFixture, f.pendingFixture]) {
    await show(data);
    assert.equal(document.activeElement, outside, "render must not steal focus from outside root");
    for (const node of root.querySelectorAll<HTMLElement>("[tabindex]")) {
      assert.ok(node.tabIndex <= 0, `positive tabindex=${node.tabIndex} on ${node.tagName}`);
    }
  }
});

test("mail deck and list transitions preserve focus without dropping to BODY", async () => {
  await show(f.deckFixture);

  // Skip advances to the next mail and focuses its primary action.
  await activate("Skip");
  assert.ok(root.contains(document.activeElement), "focus stays inside root after Skip");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "mail:primary");

  // Switching to List and back to One at a time keeps focus on the activated toggle.
  await activate("List");
  assert.equal(document.activeElement?.textContent, "List");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "mail:mode:list");

  await activate("One at a time");
  assert.equal(document.activeElement?.textContent, "One at a time");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "mail:mode:deck");

  // Skipping past the last mail focuses Start over; activating Start over focuses the first item's primary control.
  await show(f.mailFixture);
  for (let i = 0; i < 6; i++) await activate("Skip");
  assert.equal(document.activeElement?.textContent, "Start over");
  await activate("Start over");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "mail:primary");

  // Opening a mail from the list and pressing Back returns focus to the originating subject button.
  await activate("List");
  answer = () => ({ structuredContent: f.readFixture });
  await activate("A quick decision on Friday");
  assert.ok(root.contains(document.activeElement), "focus stays inside root when reading a mail");
  assert.notEqual(document.activeElement, document.body);
  await activate("Back");
  assert.equal(document.activeElement?.textContent, "A quick decision on Friday");

  // More keeps focus on More while more pages exist, then moves to the first newly appended row.
  answer = (p) => ({
    structuredContent: {
      view: "row",
      value: { ...f.envelope, key: p.arguments._page, subject: `Row ${p.arguments._page}`, reason: "" },
      shown: 1,
      ...(p.arguments._page === "fixture-unsure"
        ? { next: { tool: "status", args: { _page: "fixture-last" } }, truncated: true }
        : { truncated: false }),
    },
  });
  await activate("More · unsure");
  assert.equal(document.activeElement?.textContent, "More · unsure");
  await activate("More · unsure");
  assert.equal(document.activeElement?.textContent, "Row fixture-last");
});

test("agenda toggles, to-do Done/Undo, More, and linked mail Back restore focus cleanly", async () => {
  await show(f.agendaFixture);

  // Day <-> Week keeps focus on the activated toggle.
  answer = (p) => ({ structuredContent: p.arguments.view === "week" ? f.weekFixture : f.agendaFixture });
  await activate("Week");
  assert.equal(document.activeElement?.textContent, "Week");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "agenda:view:week");
  await activate("Day");
  assert.equal(document.activeElement?.textContent, "Day");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "agenda:view:day");

  // Done moves focus to Undo in the same row; Undo restores focus to Done after refresh.
  await show(f.todoFixture);
  answer = () => ({ structuredContent: { set_id: "cal-9", incomplete: false, calendar: f.page([{ set_id: "cal-9", state: "executed", operation: "update" }]) } });
  await activate("Done");
  assert.equal(document.activeElement?.textContent, "Undo");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "agenda:todo:todo-1.ics");

  const fresh = structuredClone(f.todoFixture);
  fresh.todos.items[0].revision = '"r9"';
  answer = (p) => ({ structuredContent: p.name === "agenda" ? fresh : { set_id: "cal-9", incomplete: false } });
  await activate("Undo");
  await tick();
  assert.equal(document.activeElement?.textContent, "Done");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "agenda:todo:todo-1.ics");

  // More keeps focus inside root even when the last page removes the More button.
  const paged = structuredClone(f.agendaFixture);
  paged.events.next = { tool: "agenda", args: { _page: "r:3" } };
  await show(paged);
  answer = () => ({
    structuredContent: {
      view: "row",
      value: { id: "event-9", calendar: "Personal", title: "Late swim", start: "2026-11-16T08:00:00Z", end: "2026-11-16T09:00:00Z", attendees: [], busy: true },
      shown: 1,
      total: 4,
      truncated: false,
    },
  });
  await activate("More");
  assert.ok(root.contains(document.activeElement), "focus stays inside root after More disappears");
  assert.notEqual(document.activeElement, document.body);

  // Linked mail Back returns focus to the originating event-review link.
  await show(f.reviewFixture);
  const label = "Your appointment on Thursday · clinic@example.test";
  answer = () => ({ structuredContent: f.readFixture });
  await activate(label);
  await activate("Back");
  assert.equal(document.activeElement?.textContent, label);
});

test("confirmation card Edit focuses textarea, Cancel/Save restore focus, and nested sections scope focus", async () => {
  await show(f.pendingFixture);
  await activate("Edit");
  assert.equal(document.activeElement?.tagName, "TEXTAREA");

  // Cancel restores focus to Edit.
  answer = () => ({ structuredContent: f.pendingFixture });
  await activate("Cancel");
  assert.equal(document.activeElement?.textContent, "Edit");

  // Save restores focus to Edit when still pending.
  await activate("Edit");
  const box = root.querySelector("textarea")!;
  box.value = "Updated body.";
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, body: "Updated body." } });
  await activate("Save");
  assert.equal(document.activeElement?.textContent, "Edit");

  // Async action does not steal focus if user moved focus outside root before resolution.
  const outside = document.createElement("button");
  outside.textContent = "External";
  document.body.append(outside);
  let resolveCall!: (v: Data) => void;
  bridge.callServerTool = () => new Promise((r) => { resolveCall = r; });
  await show(f.agendaFixture);
  const weekBtn = button("Week");
  weekBtn.focus();
  weekBtn.click();
  outside.focus();
  resolveCall({ structuredContent: f.weekFixture });
  await tick();
  assert.equal(document.activeElement, outside, "async redraw must not steal focus moved outside root");

  // Nested changes(section, ...) does not steal focus from outside its section.
  const multi = {
    view: "changes",
    set_id: "set-multi",
    incomplete: false,
    changes: f.page([]),
    calendar: f.page([]),
    items: f.page([
      { ...f.pendingFixture, pending_id: "p-1", subject: "First pending" },
      { ...f.pendingFixture, pending_id: "p-2", subject: "Second pending" },
    ]),
  };
  outside.focus();
  await show(multi);
  assert.equal(document.activeElement, outside);
  const sections = [...root.querySelectorAll("section")];
  assert.equal(sections.length, 2);
  const firstEdit = [...sections[0].querySelectorAll("button")].find((b) => b.textContent === "Edit")!;
  firstEdit.focus();
  firstEdit.click();
  await tick();
  assert.equal(document.activeElement?.tagName, "TEXTAREA");
  assert.ok(sections[0].contains(document.activeElement), "textarea focus is scoped to first section");

  // Refresh button preserves focus via changes:refresh.
  const setWithRefresh = {
    view: "changes",
    set_id: "moves:refresh-1",
    incomplete: false,
    changes: f.page([{ id: 1, key: "<r@x>", from: "Inbox", to: "Archive", state: "executed", label: "Moved mail" }]),
    calendar: f.page([]),
    items: f.page([]),
  };
  await show(setWithRefresh);
  answer = () => ({ structuredContent: setWithRefresh });
  await activate("Refresh");
  assert.equal(document.activeElement?.textContent, "Refresh");
  assert.equal((document.activeElement as HTMLElement).dataset.focusKey, "changes:refresh");
});

test("stale card redraws never restore focus onto stale controls", async () => {
  await show(f.deckFixture);
  button("List").focus();
  assert.ok(root.contains(document.activeElement));

  root.dataset.stale = "1";
  try {
    await show(f.deckFixture);
    assert.ok(!root.contains(document.activeElement), "stale card redraw must not restore focus inside root");
  } finally {
    delete root.dataset.stale;
  }
});

test("in-place redraws keep preventScroll while explicit Back navigation targets allow scrolling", async () => {
  const focusCalls: { text: string | null; key: string | undefined; options: FocusOptions | undefined }[] = [];
  const origFocus = window.HTMLElement.prototype.focus;
  window.HTMLElement.prototype.focus = function (this: HTMLElement, options?: FocusOptions) {
    focusCalls.push({ text: this.textContent, key: this.dataset.focusKey, options });
    return origFocus.call(this, options);
  };
  try {
    // In-place toggle in mail list uses preventScroll: true.
    await show(f.mailFixture);
    focusCalls.length = 0;
    await activate("List");
    const listRestore = focusCalls.at(-1);
    assert.equal(listRestore?.key, "mail:mode:list");
    assert.equal(listRestore?.options?.preventScroll, true);

    // Cross-view Back from opened mail to list uses explicit target and allows scrolling.
    answer = () => ({ structuredContent: f.readFixture });
    await activate("A quick decision on Friday");
    focusCalls.length = 0;
    await activate("Back");
    const backRestore = focusCalls.at(-1);
    assert.equal(backRestore?.text, "A quick decision on Friday");
    assert.notEqual(backRestore?.options?.preventScroll, true);

    // Cross-view Back from linked mail to agenda uses explicit target and allows scrolling.
    await show(f.reviewFixture);
    const label = "Your appointment on Thursday · clinic@example.test";
    answer = () => ({ structuredContent: f.readFixture });
    await activate(label);
    focusCalls.length = 0;
    await activate("Back");
    const agendaBackRestore = focusCalls.at(-1);
    assert.equal(agendaBackRestore?.text, label);
    assert.notEqual(agendaBackRestore?.options?.preventScroll, true);
  } finally {
    window.HTMLElement.prototype.focus = origFocus;
  }
});

test("fallback focus transitions allow scrolling while preserved in-place redraws keep preventScroll", async () => {
  const focusCalls: { tag: string; text: string | null; key: string | undefined; options: FocusOptions | undefined }[] = [];
  const origFocus = window.HTMLElement.prototype.focus;
  window.HTMLElement.prototype.focus = function (this: HTMLElement, options?: FocusOptions) {
    focusCalls.push({ tag: this.tagName, text: this.textContent, key: this.dataset.focusKey, options });
    return origFocus.call(this, options);
  };
  try {
    // 1. Opening a message from Mail List falls back to h1[tabindex="-1"] without preventScroll.
    await show(f.mailFixture);
    await activate("List");
    answer = () => ({ structuredContent: f.readFixture });
    focusCalls.length = 0;
    await activate("A quick decision on Friday");
    const mailOpenRestore = focusCalls.at(-1);
    assert.equal(mailOpenRestore?.tag, "H1");
    assert.notEqual(mailOpenRestore?.options?.preventScroll, true);

    // 2. Activating Review from Mail or Recent changes falls back to destination h1 without preventScroll.
    await show(f.recentFixture);
    answer = () => ({ structuredContent: f.moveFixture });
    focusCalls.length = 0;
    await activate("Review");
    const reviewRestore = focusCalls.at(-1);
    assert.equal(reviewRestore?.tag, "H1");
    assert.notEqual(reviewRestore?.options?.preventScroll, true);

    // 3. Preserved in-place redraws in Agenda and Changes still use preventScroll: true.
    await show(f.agendaFixture);
    answer = () => ({ structuredContent: f.weekFixture });
    focusCalls.length = 0;
    await activate("Week");
    const weekRestore = focusCalls.at(-1);
    assert.equal(weekRestore?.key, "agenda:view:week");
    assert.equal(weekRestore?.options?.preventScroll, true);

    await show(f.todoFixture);
    answer = () => ({ structuredContent: { set_id: "cal-9", incomplete: false, calendar: f.page([{ set_id: "cal-9", state: "executed", operation: "update" }]) } });
    focusCalls.length = 0;
    await activate("Done");
    const todoRestore = focusCalls.at(-1);
    assert.equal(todoRestore?.key, "agenda:todo:todo-1.ics");
    assert.equal(todoRestore?.options?.preventScroll, true);

    const setWithRefresh = {
      view: "changes",
      set_id: "moves:refresh-scroll",
      incomplete: false,
      changes: f.page([{ id: 1, key: "<r@x>", from: "Inbox", to: "Archive", state: "executed", label: "Moved mail" }]),
      calendar: f.page([]),
      items: f.page([]),
    };
    await show(setWithRefresh);
    answer = () => ({ structuredContent: setWithRefresh });
    focusCalls.length = 0;
    await activate("Refresh");
    const refreshRestore = focusCalls.at(-1);
    assert.equal(refreshRestore?.key, "changes:refresh");
    assert.equal(refreshRestore?.options?.preventScroll, true);

    // 4. Agenda More: intermediate page preserves More with preventScroll: true; final page falls back to h1 without preventScroll.
    const pagedAgenda = structuredClone(f.agendaFixture);
    pagedAgenda.events.next = { tool: "agenda", args: { _page: "p:2" } };
    await show(pagedAgenda);
    answer = (p) => ({
      structuredContent: {
        view: "row",
        value: { id: `event-${p.arguments._page}`, calendar: "Personal", title: `Event ${p.arguments._page}`, start: "2026-11-16T08:00:00Z", end: "2026-11-16T09:00:00Z", attendees: [], busy: true },
        shown: 1,
        ...(p.arguments._page === "p:2"
          ? { next: { tool: "agenda", args: { _page: "p:last" } }, truncated: true }
          : { truncated: false }),
      },
    });
    focusCalls.length = 0;
    await activate("More");
    const agendaMidMore = focusCalls.at(-1);
    assert.equal(agendaMidMore?.key, "agenda:more:events");
    assert.equal(agendaMidMore?.options?.preventScroll, true);

    focusCalls.length = 0;
    await activate("More");
    const agendaFinalMore = focusCalls.at(-1);
    assert.equal(agendaFinalMore?.tag, "H1");
    assert.notEqual(agendaFinalMore?.options?.preventScroll, true);

    // 5. Changes More: intermediate page preserves More with preventScroll: true; final page falls back to h1 without preventScroll.
    const pagedChanges = structuredClone(f.recentFixture);
    pagedChanges.sets.next = { tool: "changes", args: { _page: "c:2" } };
    await show(pagedChanges);
    answer = (p) => ({
      structuredContent: {
        view: "row",
        value: { set_id: `local-${p.arguments._page}`, label: `Batch ${p.arguments._page}`, at: "2026-11-16T10:00:00Z" },
        shown: 1,
        ...(p.arguments._page === "c:2"
          ? { next: { tool: "changes", args: { _page: "c:last" } }, truncated: true }
          : { truncated: false }),
      },
    });
    focusCalls.length = 0;
    await activate("More");
    const changesMidMore = focusCalls.at(-1);
    assert.equal(changesMidMore?.key, "changes:more:sets");
    assert.equal(changesMidMore?.options?.preventScroll, true);

    focusCalls.length = 0;
    await activate("More");
    const changesFinalMore = focusCalls.at(-1);
    assert.equal(changesFinalMore?.tag, "H1");
    assert.notEqual(changesFinalMore?.options?.preventScroll, true);
  } finally {
    window.HTMLElement.prototype.focus = origFocus;
  }
});

test("sticky action bars sync --sticky-h via ResizeObserver, disconnect on redraw, and reset to 0px without .sticky", async () => {
  const originalRO = globalThis.ResizeObserver;
  const observers: { cb: ResizeObserverCallback; targets: Element[]; options: (ResizeObserverOptions | undefined)[]; disconnected: boolean }[] = [];
  class FakeResizeObserver {
    record: { cb: ResizeObserverCallback; targets: Element[]; options: (ResizeObserverOptions | undefined)[]; disconnected: boolean };
    constructor(cb: ResizeObserverCallback) {
      this.record = { cb, targets: [], options: [], disconnected: false };
      observers.push(this.record);
    }
    observe(target: Element, options?: ResizeObserverOptions) {
      this.record.targets.push(target);
      this.record.options.push(options);
    }
    unobserve() {}
    disconnect() { this.record.disconnected = true; }
  }
  const emitResize = (record: (typeof observers)[number], blockSize: number) => {
    const target = record.targets[0];
    record.cb([{ target, borderBoxSize: [{ blockSize, inlineSize: 390 }] } as unknown as ResizeObserverEntry], {} as ResizeObserver);
  };
  const style = document.documentElement.style;
  const origSetProperty = style.setProperty.bind(style);
  const stickyWrites: string[] = [];
  style.setProperty = (prop: string, val: string | null, priority?: string) => {
    if (prop === "--sticky-h") stickyWrites.push(val ?? "");
    return origSetProperty(prop, val, priority);
  };
  const origOffsetHeight = Object.getOwnPropertyDescriptor(window.HTMLElement.prototype, "offsetHeight");
  try {
    // 1. With ResizeObserver: deck observes its sticky bar with border-box and skips synchronous reflow/write.
    (globalThis as any).ResizeObserver = FakeResizeObserver;
    show(f.deckFixture);
    assert.equal(observers.length, 1);
    assert.ok(observers[0].targets[0].classList.contains("sticky"));
    assert.deepEqual(observers[0].options[0], { box: "border-box" });
    assert.deepEqual(stickyWrites, [], "no synchronous --sticky-h write before ResizeObserver fires");
    emitResize(observers[0], 48);
    assert.equal(style.getPropertyValue("--sticky-h"), "48px");
    // Unchanged height must not redundantly write --sticky-h.
    emitResize(observers[0], 48);
    assert.deepEqual(stickyWrites, ["48px"]);

    // 2. Switching to list disconnects deck's observer and observes list's sticky bar.
    await list();
    assert.equal(observers[0].disconnected, true);
    assert.equal(observers.length, 2);
    assert.deepEqual(observers[1].options[0], { box: "border-box" });
    emitResize(observers[1], 88);
    assert.equal(style.getPropertyValue("--sticky-h"), "88px");

    // 3. Wrapped chips / viewport resize updates --sticky-h without reload.
    emitResize(observers[1], 132.4);
    assert.equal(style.getPropertyValue("--sticky-h"), "133px");

    // 4. Switching to a view without .sticky disconnects the observer and resets --sticky-h to 0px.
    show(f.agendaFixture);
    assert.equal(observers[1].disconnected, true);
    assert.equal(style.getPropertyValue("--sticky-h"), "0px");

    // 5. Subsequent non-sticky views short-circuit clearSticky without touching --sticky-h.
    const writesAfterAgenda = stickyWrites.length;
    show(f.weekFixture);
    assert.equal(stickyWrites.length, writesAfterAgenda);

    // 6. Without ResizeObserver (JSDOM default), fallback defers offsetHeight read to a microtask after buttons are appended.
    delete (globalThis as any).ResizeObserver;
    Object.defineProperty(window.HTMLElement.prototype, "offsetHeight", {
      configurable: true,
      get(this: HTMLElement) { return this.children.length ? 64 : 12; },
    });
    show(f.deckFixture);
    assert.equal(style.getPropertyValue("--sticky-h"), "0px", "does not read empty bar synchronously");
    await Promise.resolve();
    assert.equal(style.getPropertyValue("--sticky-h"), "64px", "reads populated bar height in microtask");

    // 7. A queued fallback microtask is ignored if the view is cleared before it runs.
    show(f.deckFixture);
    show(f.agendaFixture);
    await Promise.resolve();
    assert.equal(style.getPropertyValue("--sticky-h"), "0px");
  } finally {
    style.setProperty = origSetProperty;
    if (origOffsetHeight) Object.defineProperty(window.HTMLElement.prototype, "offsetHeight", origOffsetHeight);
    else delete (window.HTMLElement.prototype as any).offsetHeight;
    if (originalRO === undefined) delete (globalThis as any).ResizeObserver;
    else globalThis.ResizeObserver = originalRO;
  }
});

test("renderCard caches assembled fragments across rerenders, evicts failures, and drops stale draws", async () => {
  const full = JSON.stringify({ view: "changes", set_id: "cal:9", incomplete: false, changes: f.page([]), items: f.page([]),
    calendar: f.page([{ set_id: "cal:9", operation: "update", subject: "Cached dentist", state: "rejected", calendar: "Personal", undo_available: false, incomplete: false, undo_instructions: "" }]) });
  const a = Math.floor(full.length / 3), b = Math.floor((2 * full.length) / 3);
  const fragmented: Data = { view: "fragment", value: full.slice(0, a), shown: a, total: full.length, truncated: true, next: { tool: "changes", args: { _page: "p1" } } };
  answer = (p) => p.arguments._page === "p1"
    ? frag(full.slice(a, b), full.length, { tool: "changes", args: { _page: "p2" } })
    : frag(full.slice(b), full.length);

  // First render fetches the 2 continuation fragments (F - 1 = 2).
  await renderCard(root, fragmented, bridge);
  assert.equal(tools().length, 2);
  assert.match(root.textContent!, /Cached dentist/);

  // Re-rendering the same payload on locale / displayMode changes reuses the cached assembly with 0 RPCs.
  host.locale = "zh-CN";
  await renderCard(root, fragmented, bridge);
  host.displayMode = "inline";
  await renderCard(root, fragmented, bridge);
  assert.equal(tools().length, 2);
  // A redraw of the same view tells the model nothing new: one context update for the whole sequence.
  assert.equal(contexts().length, 1);
  assert.match(root.textContent!, /Cached dentist/);

  // A failed assembly is evicted so a subsequent render retries and succeeds.
  host.locale = "en";
  host.displayMode = "fullscreen";
  const flaky: Data = { view: "fragment", value: full.slice(0, a), shown: a, total: full.length, truncated: true, next: { tool: "changes", args: { _page: "p1" } } };
  let failOnce = true;
  answer = (p) => {
    if (failOnce) { failOnce = false; throw Error("transient"); }
    return p.arguments._page === "p1"
      ? frag(full.slice(a, b), full.length, { tool: "changes", args: { _page: "p2" } })
      : frag(full.slice(b), full.length);
  };
  calls = [];
  await assert.rejects(() => renderCard(root, flaky, bridge));
  assert.equal(calls.length, 1);
  await renderCard(root, flaky, bridge);
  assert.equal(tools().length, 3);
  assert.equal(contexts().length, 0, "the same view is not told to the model again");
  assert.match(root.textContent!, /Cached dentist/);

  // A newer render supersedes an in-flight fragmented render so the stale result cannot overwrite the DOM.
  let release!: (v: Data) => void;
  const slow: Data = { view: "fragment", value: full.slice(0, 10), shown: 10, total: full.length, truncated: true, next: { tool: "changes", args: { _page: "slow" } } };
  const slowBridge: Bridge = {
    ...bridge,
    callServerTool: () => new Promise((r) => { release = r; }),
  };
  const first = renderCard(root, slow, slowBridge);
  await renderCard(root, structuredClone(f.agendaFixture), slowBridge);
  assert.match(root.textContent!, /Monday, November 16/);
  release(frag(full.slice(10), full.length));
  await first;
  assert.match(root.textContent!, /Monday, November 16/);
  assert.doesNotMatch(root.textContent!, /Cached dentist/);
});

test("every card view exposes exactly one h1 and never skips heading levels", async () => {
  const checkHeadings = (label: string) => {
    const headings = [...root.querySelectorAll("h1, h2, h3, h4, h5, h6")].map((h) => Number(h.tagName[1]));
    assert.equal(headings.filter((l) => l === 1).length, 1, `${label}: expected exactly one h1, got ${JSON.stringify(headings)}`);
    assert.equal(headings[0], 1, `${label}: first heading must be h1, got ${JSON.stringify(headings)}`);
    for (let i = 1; i < headings.length; i++) {
      assert.ok(headings[i] <= headings[i - 1] + 1, `${label}: skipped heading level in ${JSON.stringify(headings)}`);
    }
  };
  for (const mode of ["inline", "fullscreen"] as const) {
    host.displayMode = mode;
    for (const [name, data] of Object.entries(all)) {
      await show(data);
      checkHeadings(`${name}/${mode}`);
    }
  }
  // Fullscreen mail list view (with group h2 headings)
  host.displayMode = "fullscreen";
  await show(f.mailFixture);
  await list();
  checkHeadings("mail-list/fullscreen");
  // Multi-item change set (outer h1 + nested section h2 + h3 Before/Proposed)
  const ev = { id: "e1", uid: "u1", calendar: "Work", title: "Review", start: { kind: "date_time", value: "2026-11-20T00:00:00Z" }, end: { kind: "date_time", value: "2026-11-20T01:00:00Z" }, attendees: [] };
  await show({
    view: "changes", set_id: "multi-1", incomplete: false, changes: f.page([]), calendar: f.page([]),
    items: f.page([
      { ...f.pendingFixture, pending_id: "p1", kind: "event", operation: "update", before: ev, proposed: ev },
      { ...f.pendingFixture, pending_id: "p2" },
    ]),
  });
  checkHeadings("changes-multi/fullscreen");
});

test("preview-card containers scope notices locally without colliding with sibling live regions", async () => {
  const cardA = document.createElement("div");
  cardA.className = "preview-card";
  const cardB = document.createElement("div");
  cardB.className = "preview-card";
  root.append(cardA, cardB);
  await renderCard(cardA, structuredClone(f.uncertainFixture), bridge);
  await renderCard(cardB, structuredClone(f.mailFixture), bridge);
  assert.equal(statusEl().textContent, "", "document status region untouched");
  assert.equal(alertEl().textContent, "", "document alert region untouched");
  const noticeA = cardA.querySelector(".notice")!;
  assert.ok(noticeA, "error card renders its own scoped notice");
  assert.equal(noticeA.getAttribute("role"), "alert");
  assert.equal(noticeA.getAttribute("aria-live"), "assertive");
  assert.equal(cardB.querySelector(".notice"), null, "healthy sibling card has no notice");
});

test("Edit mode binds visible labels to the To, Subject and Message controls, keeps IDs unique, and sends only what changed", async () => {
  show(f.pendingFixture);
  assert.equal(root.querySelectorAll("input, textarea").length, 0, "nothing to type into before Edit");
  await click("Edit");
  const labels = [...root.querySelectorAll<HTMLLabelElement>("label.field-label")];
  const controls = [...root.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("label.field-label + input, label.field-label + textarea")];
  assert.deepEqual(labels.map((l) => l.textContent), ["To", "Subject", "Message"]);
  assert.deepEqual(controls.map((c) => c.id), labels.map((l) => l.htmlFor), "each control carries its label's id");
  for (const [c, name] of [[controls[0], "to"], [controls[1], "subject"], [controls[2], "message"]] as const)
    assert.match(c!.id, new RegExp(`^edit-${name}-\\d+$`), "ids are named after the field and unique per card");
  assert.ok(controls[0].matches("input[type=text]") && controls[1].matches("input[type=text]") && controls[2].matches("textarea"), "To and Subject are one-line text inputs, the message a textarea");
  assert.deepEqual(labels.map((l) => l.htmlFor), controls.map((c) => c.id), "every label is bound to its control");
  assert.deepEqual(labels.map((l) => l.nextElementSibling), controls, "each label sits directly before its control");
  assert.equal(controls[0].value, f.pendingFixture.to);
  assert.equal(controls[1].value, f.pendingFixture.subject);
  assert.equal(controls[2].value, f.pendingFixture.body, "the whole message, never a clipped preview");
  assert.equal(controls[2].dataset.focusKey, "changes:edit-box");
  assert.equal(document.activeElement, controls[2], "Edit still focuses the Message textarea");
  for (const c of controls) assert.equal(c.getAttribute("aria-label"), null, "a bound label needs no aria-label");

  // Only what changed is sent: the body alone, then a renamed subject and a new recipient.
  controls[2].value = "Shorter.";
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "pending" } });
  calls = [];
  await click("Save");
  assert.deepEqual(tools()[0], { name: "apply", arguments: { pending_id: "pending-1", card_token: "test-card-token", action: "edit", body: "Shorter." } });
  await click("Edit");
  const to = root.querySelector<HTMLInputElement>("input[type=text]")!, subject = root.querySelectorAll<HTMLInputElement>("input[type=text]")[1];
  to.value = "someone-else@example.test";
  subject.value = "Re: renamed";
  root.querySelector("textarea")!.value = "Body";
  calls = [];
  await click("Save");
  assert.deepEqual(tools()[0].arguments, { pending_id: "pending-1", card_token: "test-card-token", action: "edit", body: "Body", to: "someone-else@example.test", subject: "Re: renamed" });
  // Cancel restores the controls without sending anything.
  await click("Edit");
  assert.equal(root.querySelectorAll("input, textarea").length, 3);
  calls = [];
  await click("Cancel");
  assert.equal(root.querySelectorAll("input, textarea").length, 0);
  assert.deepEqual(tools().map((c) => c.name), ["changes"]);

  // Multi-item change set with two editable pending replies produces unique control IDs.
  show({
    view: "changes", set_id: "multi-edit", incomplete: false, changes: f.page([]), calendar: f.page([]),
    items: f.page([
      { ...f.pendingFixture, pending_id: "p1", subject: "First reply" },
      { ...f.pendingFixture, pending_id: "p2", subject: "Second reply" },
    ]),
  });
  for (const editBtn of buttons().filter((b) => b.textContent === "Edit")) editBtn.click();
  await tick();
  const ids = [...root.querySelectorAll<HTMLElement>("label.field-label")].map((l) => l.htmlFor);
  assert.equal(ids.length, 6);
  assert.equal(new Set(ids).size, 6, "control IDs must be unique across sections");
  assert.equal(root.querySelectorAll("textarea").length, 2);
  for (const l of root.querySelectorAll<HTMLLabelElement>("label.field-label")) assert.ok(document.getElementById(l.htmlFor), `${l.htmlFor} resolves`);

  // Chinese locale uses the localized labels.
  host.locale = "zh-CN";
  show(f.pendingFixture);
  await click("修改");
  assert.deepEqual([...root.querySelectorAll("label.field-label")].map((l) => l.textContent), ["收件人", "主题", "正文"]);
  assert.equal(root.querySelector("textarea")!.getAttribute("aria-label"), null);
});

test("repeated row buttons carry distinct aria-label values starting with their visible text", async () => {
  const assertDistinct = (list: HTMLButtonElement[], visible: string, context: string) => {
    assert.ok(list.length >= 2, `${context}: expected multiple "${visible}" buttons, got ${list.length}`);
    const names = list.map((b) => b.getAttribute("aria-label") ?? "");
    for (const name of names) {
      assert.ok(name.startsWith(visible), `${context}: aria-label "${name}" must start with "${visible}"`);
      assert.ok(!/[:：]\s*$/.test(name), `${context}: aria-label "${name}" must not end with a dangling colon`);
    }
    assert.equal(new Set(names).size, names.length, `${context}: duplicate aria-labels ${JSON.stringify(names)}`);
    return names;
  };

  // Recent changes: pending + set rows, including duplicate pending rows without subjects
  // and unlabeled sets sharing the same kind at different times.
  const recentMulti = structuredClone(f.recentFixture);
  recentMulti.pending = f.page([
    { pending_id: "pending-1", set_id: "draft-1", expires_at: Math.floor(Date.now() / 1000) + 600 },
    { pending_id: "pending-2", set_id: "draft-2", expires_at: Math.floor(Date.now() / 1000) + 600 },
  ]);
  recentMulti.sets = f.page([
    ...recentMulti.sets.items,
    { set_id: "local-01jd2a", label: null, at: 1794800000 },
    { set_id: "local-01jd1b", label: null, at: 1794700000 },
  ]);
  show(recentMulti);
  const reviewNames = assertDistinct(buttons().filter((b) => b.textContent === "Review"), "Review", "recentFixture");
  assert.ok(reviewNames.includes("Review: 3 mails archived"));
  assert.ok(reviewNames.includes("Review: Review with Alex added"));
  assert.ok(reviewNames.includes("Review: Matter updated"));
  assert.equal(reviewNames.filter((n) => n.startsWith("Review: Mail moves · ")).length, 2);

  // Mail deck and list views: multiple pending confirmations carry distinct contextual Review labels.
  const mailMultiPending = {
    ...structuredClone(f.mailFixture),
    pending: [
      { pending_id: "pending-1", set_id: "draft-1", expires_at: Math.floor(Date.now() / 1000) + 600 },
      { pending_id: "pending-2", set_id: "draft-2", expires_at: Math.floor(Date.now() / 1000) + 600 },
    ],
  };
  show(mailMultiPending);
  const deckReviewNames = assertDistinct(buttons().filter((b) => b.textContent === "Review"), "Review", "mail deck pending");
  assert.ok(deckReviewNames[0].includes("1 of 2"));
  assert.ok(deckReviewNames[1].includes("2 of 2"));
  await list();
  const listReviewNames = assertDistinct(buttons().filter((b) => b.textContent === "Review"), "Review", "mail list pending");
  assert.deepEqual(listReviewNames, deckReviewNames);

  // Change set: executed mail moves + undoable calendar change + multiple pending rows.
  const setWithPending = {
    ...structuredClone(f.moveFixture),
    pending: f.page([
      { pending_id: "p1", set_id: "draft-1" },
      { pending_id: "p2", set_id: "draft-2" },
    ]),
  };
  show(setWithPending);
  assertDistinct(buttons().filter((b) => b.textContent === "Review"), "Review", "change set pending");
  const undoNames = assertDistinct(buttons().filter((b) => b.textContent === "Undo"), "Undo", "moveFixture");
  assert.deepEqual(undoNames, [
    "Undo: A quick decision on Friday",
    "Undo: Lease renewal: signature needed by 30 November",
    "Undo: Review with Alex",
  ]);

  // Blank subjects fall back to localized item type labels without dangling colons.
  show({
    ...structuredClone(f.moveFixture),
    changes: f.page([{ id: 1, set_id: "s", key: "k1", label: "", subject: "", from: "INBOX", to: "Archive", state: "executed" }]),
    calendar: f.page([{ set_id: "s", change_id: 2, subject: "", calendar: "Work", operation: "create", state: "executed", undo_available: true }]),
  });
  assert.deepEqual(
    buttons().filter((b) => b.textContent === "Undo").map((b) => b.getAttribute("aria-label")),
    ["Undo: Mail moves", "Undo: Calendar change"],
  );

  // Agenda to-dos: Done and Undo buttons carry row titles.
  show(f.todoFixture);
  const doneNames = assertDistinct(buttons().filter((b) => b.textContent === "Done"), "Done", "todoFixture");
  assert.deepEqual(doneNames, ["Done: Pay the invoice", "Done: Book the car service"]);
  answer = () => ({ structuredContent: { set_id: "cal-9", incomplete: false, calendar: f.page([{ set_id: "cal-9", state: "executed", operation: "update" }]) } });
  await click("Done");
  assert.equal(button("Undo").getAttribute("aria-label"), "Undo: Pay the invoice");

  // Agenda event reviews: Review in conversation buttons carry distinct event titles.
  const multiReview = structuredClone(f.reviewFixture);
  multiReview.event_reviews = f.page([
    ...multiReview.event_reviews.items,
    { ...multiReview.event_reviews.items[0], key: "second@example.test", title: "Team offsite" },
  ]);
  show(multiReview);
  const revConvNames = assertDistinct(
    buttons().filter((b) => b.textContent === "Review in conversation"),
    "Review in conversation",
    "reviewFixture",
  );
  assert.deepEqual(revConvNames, [
    "Review in conversation: Dentist",
    "Review in conversation: Team offsite",
  ]);

  // Chinese locale uses localized action verbs and full-width colon separator.
  host.locale = "zh-CN";
  show(f.moveFixture);
  assert.deepEqual(
    buttons().filter((b) => b.textContent === "撤销").map((b) => b.getAttribute("aria-label")),
    [
      "撤销：A quick decision on Friday",
      "撤销：Lease renewal: signature needed by 30 November",
      "撤销：Review with Alex",
    ],
  );
});

test("folder chips expose localized move labels and labeled group semantics across deck, list, and reading views", async () => {
  const folders = ["Work", "Receipts", "Travel"];

  // Deck view (en): the folders wait behind one "Move…" toggle; opened, the group is labelled "Move to",
  // bare textContent + "Move to {0}" aria-label on chips.
  show(f.mailFixture);
  assert.equal(root.querySelector('.chips[role="group"]'), null, "deck keeps the folder chips behind Move… until asked for");
  const toggle = root.querySelector<HTMLButtonElement>('[data-focus-key="mail:move-toggle"]')!;
  assert.ok(toggle, "deck renders the Move… toggle");
  assert.equal(toggle.textContent, "Move…");
  assert.equal(toggle.getAttribute("aria-expanded"), "false");
  assert.ok(toggle.classList.contains("tonal"));
  toggle.focus();
  toggle.click();
  await tick();
  assert.equal(document.activeElement, root.querySelector('[data-focus-key="mail:move-toggle"]'), "the toggle keeps focus across the redraw");
  const deckToggle = root.querySelector<HTMLButtonElement>('[data-focus-key="mail:move-toggle"]')!;
  assert.equal(deckToggle.getAttribute("aria-expanded"), "true");
  const deckGroup = root.querySelector<HTMLElement>('.chips[role="group"]')!;
  assert.ok(deckGroup, "deck reveals the folder chip group");
  assert.equal(deckGroup.getAttribute("aria-label"), "Move to");
  assert.equal(deckGroup.getAttribute("aria-labelledby"), null);
  assert.equal(deckGroup.id, deckToggle.getAttribute("aria-controls"), "the toggle names the group it opens");
  const deckChips = [...deckGroup.querySelectorAll<HTMLButtonElement>("button.chip")];
  assert.deepEqual(deckChips.map((b) => b.textContent), folders);
  assert.deepEqual(deckChips.map((b) => b.getAttribute("aria-label")), folders.map((name) => `Move to ${name}`));
  // Closing it again hides the chips; advancing to the next mail closes it as well.
  deckToggle.click();
  await tick();
  assert.equal(root.querySelector('.chips[role="group"]'), null);
  await click("Move…");
  assert.ok(root.querySelector('.chips[role="group"]'));
  await click("Skip");
  assert.ok(root.querySelector('.chips[role="group"]') === null, "the drawer closes on the next mail");
  assert.equal(root.querySelector('[data-focus-key="mail:move-toggle"]')!.getAttribute("aria-expanded"), "false");
  await click("Previous");
  assert.equal(root.querySelector('.chips[role="group"]'), null, "stepping back does not reopen it either");

  // List view (en): aria-labelledby resolves to the visible "Move to" span id; disabled state toggles all chips.
  await list();
  const listGroup = root.querySelector<HTMLElement>('.chips[role="group"]')!;
  assert.ok(listGroup, "list renders folder chip group directly");
  assert.equal(root.querySelector('[data-focus-key="mail:move-toggle"]'), null, "the list needs no toggle");
  const listLabelId = listGroup.getAttribute("aria-labelledby");
  assert.ok(listLabelId, "list group uses aria-labelledby");
  assert.equal(listGroup.getAttribute("aria-label"), null);
  const listLabel = document.getElementById(listLabelId!);
  assert.ok(listLabel && listLabel.matches("span.meta") && listLabel.textContent === "Move to");
  const listChips = [...listGroup.querySelectorAll<HTMLButtonElement>("button.chip")];
  assert.deepEqual(listChips.map((b) => b.textContent), folders);
  assert.deepEqual(listChips.map((b) => b.getAttribute("aria-label")), folders.map((name) => `Move to ${name}`));
  assert.ok(listChips.every((b) => b.disabled), "all list folder chips start disabled until mail is selected");
  await pick(0);
  assert.ok(listChips.every((b) => !b.disabled), "selecting mail enables all list folder chips");

  // Reading view (en): opened from list so data.folders is present; aria-labelledby resolves to the visible "Move to" span id.
  answer = () => ({ structuredContent: f.readFixture });
  await click("A quick decision on Friday");
  const readGroup = root.querySelector<HTMLElement>('.chips[role="group"]')!;
  assert.ok(readGroup, "reading view renders folder chip group");
  const readLabelId = readGroup.getAttribute("aria-labelledby");
  assert.ok(readLabelId, "reading group uses aria-labelledby");
  assert.notEqual(readLabelId, listLabelId, "each render generates a unique aria-labelledby id");
  const readLabel = document.getElementById(readLabelId!);
  assert.ok(readLabel && readLabel.matches("span.meta") && readLabel.textContent === "Move to");
  const readChips = [...readGroup.querySelectorAll<HTMLButtonElement>("button.chip")];
  assert.deepEqual(readChips.map((b) => b.textContent), folders);
  assert.deepEqual(readChips.map((b) => b.getAttribute("aria-label")), folders.map((name) => `Move to ${name}`));
  assert.ok(readChips.every((b) => !b.disabled));

  // zh-CN localization across deck, list, and reading views.
  host.locale = "zh-CN";
  show(f.mailFixture);
  await click("移至…");
  const zhDeckGroup = root.querySelector<HTMLElement>('.chips[role="group"]')!;
  assert.equal(zhDeckGroup.getAttribute("aria-label"), "移到");
  assert.deepEqual([...zhDeckGroup.querySelectorAll("button.chip")].map((b) => b.textContent), folders);
  assert.deepEqual([...zhDeckGroup.querySelectorAll("button.chip")].map((b) => b.getAttribute("aria-label")), folders.map((name) => `移到${name}`));

  await click("列表");
  const zhListGroup = root.querySelector<HTMLElement>('.chips[role="group"]')!;
  const zhListLabel = document.getElementById(zhListGroup.getAttribute("aria-labelledby")!);
  assert.equal(zhListLabel?.textContent, "移到");
  assert.deepEqual([...zhListGroup.querySelectorAll("button.chip")].map((b) => b.textContent), folders);
  assert.deepEqual([...zhListGroup.querySelectorAll("button.chip")].map((b) => b.getAttribute("aria-label")), folders.map((name) => `移到${name}`));

  await click("A quick decision on Friday");
  const zhReadGroup = root.querySelector<HTMLElement>('.chips[role="group"]')!;
  const zhReadLabel = document.getElementById(zhReadGroup.getAttribute("aria-labelledby")!);
  assert.equal(zhReadLabel?.textContent, "移到");
  assert.deepEqual([...zhReadGroup.querySelectorAll("button.chip")].map((b) => b.textContent), folders);
  assert.deepEqual([...zhReadGroup.querySelectorAll("button.chip")].map((b) => b.getAttribute("aria-label")), folders.map((name) => `移到${name}`));

  // Multiple simultaneous cards produce distinct aria-labelledby IDs.
  host.locale = "en";
  root.replaceChildren();
  const cardA = document.createElement("div");
  const cardB = document.createElement("div");
  root.append(cardA, cardB);
  await renderCard(cardA, structuredClone({ ...f.readFixture, folders }), bridge);
  await renderCard(cardB, structuredClone({ ...f.readFixture, folders }), bridge);
  const idA = cardA.querySelector('.chips[role="group"]')?.getAttribute("aria-labelledby");
  const idB = cardB.querySelector('.chips[role="group"]')?.getAttribute("aria-labelledby");
  assert.ok(idA && idB && idA !== idB, "simultaneous cards must not duplicate aria-labelledby ids");
  assert.equal(document.querySelectorAll(`#${idA}`).length, 1);
  assert.equal(document.querySelectorAll(`#${idB}`).length, 1);

  // Edge cases: no toggle and never an empty role="group" when there are no folders at all.
  show({ ...f.mailFixture, folders: [] });
  assert.equal(root.querySelector('[data-focus-key="mail:move-toggle"]'), null, "deck omits Move… without folders");
  assert.equal(root.querySelector('.chips[role="group"]'), null, "deck omits empty folder group");
  await list();
  assert.equal(root.querySelector('.chips[role="group"]'), null, "list omits empty folder group");
  show(f.readFixture);
  assert.equal(root.querySelector('.chips[role="group"]'), null, "reading omits folder group when folders missing");
  // A move suggestion keeps its folder on the primary button; the drawer offers only the other folders.
  const moveSuggested = structuredClone(f.mailFixture);
  moveSuggested.groups.todos.items[0].suggestion = { action: "move", folder: "Work", reason: "Project mail" };
  show(moveSuggested);
  assert.equal(root.querySelector('.chips[role="group"]'), null, "deck omits folder group when suggestion is move");
  assert.equal(button("Move to Work").classList.contains("primary"), true);
  await click("Move…");
  assert.deepEqual([...root.querySelectorAll('.chips[role="group"] button.chip')].map((b) => b.textContent), ["Receipts", "Travel"], "the suggested folder is not offered twice");
  // One folder left beside the suggestion is still reachable.
  show({ ...moveSuggested, folders: ["Work"] });
  assert.equal(root.querySelector('[data-focus-key="mail:move-toggle"]'), null, "nothing else to move to: no toggle");
});

test("mail deck, list, and compact card announce filing, to-do, and list undo outcomes in live regions", async () => {
  // Fullscreen Mail Deck: Archive, Trash, Move, Add to to-dos populate #live while keeping inline moved.text
  const mailData = structuredClone(f.mailFixture);
  mailData.todo_available = true;
  show(mailData);
  assert.equal(liveEl().textContent, "");
  assert.equal(statusEl().textContent, "");
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:10",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: p.arguments.to ?? "Archive", state: "executed", set_id: "moves:10" }))),
    },
  });
  await click("Archive");
  assert.equal(liveEl().textContent, "1 moved to Archive");
  assert.equal(statusEl().textContent, "");
  assert.equal(alertEl().textContent, "");
  assert.match(root.textContent!, /1 moved to Archive/);

  answer = (p) => ({
    structuredContent: {
      set_id: "moves:11",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Trash", state: "executed", set_id: "moves:11" }))),
    },
  });
  await click("Trash");
  assert.equal(liveEl().textContent, "1 moved to Trash");
  assert.equal(statusEl().textContent, "");

  answer = (p) => ({
    structuredContent: {
      set_id: "moves:12",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: p.arguments.to, state: "executed", set_id: "moves:12" }))),
    },
  });
  // The folder is behind the Move… toggle; opening it announces nothing, moving does.
  await click("Move…");
  assert.equal(liveEl().textContent + statusEl().textContent + alertEl().textContent, "", "opening the drawer announces nothing");
  await click("Work");
  assert.equal(liveEl().textContent, "1 moved to Work");
  assert.equal(statusEl().textContent, "");

  answer = () => ({
    structuredContent: {
      set_id: "cal:13",
      incomplete: false,
      calendar: f.page([{ set_id: "cal:13", state: "executed" }]),
    },
  });
  await click("Add to to-dos");
  assert.equal(liveEl().textContent, "Added to to-dos");
  assert.equal(statusEl().textContent, "");
  assert.match(root.textContent!, /Added to to-dos/);

  // Fullscreen Mail List: filing announces in #live; Undo reloads from server and announces in #status
  show(f.mailFixture);
  await list();
  await pick(0, 1);
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:14",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:14" }))),
    },
  });
  await click("Archive");
  assert.equal(liveEl().textContent, "2 moved to Archive");
  assert.equal(statusEl().textContent, "");
  assert.match(root.textContent!, /2 moved to Archive/);

  answer = (p) => ({ structuredContent: p.name === "status" ? f.mailFixture : { incomplete: false, changes: f.page([]) } });
  await click("Undo");
  assert.equal(statusEl().textContent, "Moved back");
  assert.equal(liveEl().textContent, "");
  assert.equal(alertEl().textContent, "");

  // Compact Mail Card (inline): primary suggested action announces in #live and keeps inline moved.text
  inline();
  show(f.mailFixture);
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:15",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:15" }))),
    },
  });
  await click("Archive");
  assert.equal(liveEl().textContent, "1 moved to Archive");
  assert.equal(statusEl().textContent, "");
  assert.match(root.textContent!, /1 moved to Archive/);

  // zh-CN localization for filing and list-mode Undo
  host.displayMode = "fullscreen";
  host.locale = "zh-CN";
  show(f.mailFixture);
  await click("列表");
  await pick(0);
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:16",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:16" }))),
    },
  });
  await click("归档");
  assert.equal(liveEl().textContent, "1 封已移到 Archive");
  answer = (p) => ({ structuredContent: p.name === "status" ? f.mailFixture : { incomplete: false, changes: f.page([]) } });
  await click("撤销");
  assert.equal(statusEl().textContent, "已移回");
  assert.equal(liveEl().textContent, "");
});

test("mail list selection hints announce changes in #live without speaking on initial mount", async () => {
  const multiFolder = structuredClone(f.mailFixture);
  multiFolder.groups.todos.items[1].folder = "Work";
  show(multiFolder);
  await list();
  // Silent on initial mount even though visual hint shows "Select mail first."
  assert.equal(root.querySelector(".hint")?.textContent, "Select mail first.");
  assert.equal(liveEl().textContent, "");
  assert.equal(statusEl().textContent, "");

  const boxes = [...root.querySelectorAll<HTMLInputElement>("input[type=checkbox]")];
  const toggle = async (i: number, checked: boolean) => {
    boxes[i].checked = checked;
    boxes[i].dispatchEvent(new window.Event("change"));
    await tick();
  };

  // Select 1 mail -> hint clears -> #live stays empty
  await toggle(0, true);
  assert.equal(root.querySelector(".hint")?.textContent, "");
  assert.equal(liveEl().textContent, "");

  // Select 2nd mail from different folder -> "Select mail from one folder."
  await toggle(1, true);
  assert.equal(liveEl().textContent, "Select mail from one folder.");
  assert.equal(statusEl().textContent, "");

  // Uncheck different-folder mail, check another INBOX mail -> "Select one mail to reply."
  await toggle(1, false);
  await toggle(2, true);
  assert.equal(liveEl().textContent, "Select one mail to reply.");

  // Uncheck all -> "Select mail first."
  await toggle(0, false);
  await toggle(2, false);
  assert.equal(liveEl().textContent, "Select mail first.");

  // zh-CN localized selection hint
  host.locale = "zh-CN";
  show(multiFolder);
  await click("列表");
  assert.equal(liveEl().textContent, "");
  const zhBoxes = [...root.querySelectorAll<HTMLInputElement>("input[type=checkbox]")];
  zhBoxes[0].checked = true;
  zhBoxes[0].dispatchEvent(new window.Event("change"));
  zhBoxes[1].checked = true;
  zhBoxes[1].dispatchEvent(new window.Event("change"));
  await tick();
  assert.equal(liveEl().textContent, "请只选择同一文件夹的邮件。");
});

test("agenda to-do Done and Undo announce localized confirmations in #status while restoring focus", async () => {
  show(f.todoFixture);
  const doneBtn = button("Done");
  doneBtn.focus();
  answer = () => ({
    structuredContent: { set_id: "cal:50", incomplete: false, calendar: f.page([{ set_id: "cal:50", state: "executed" }]) },
  });
  await click("Done");
  assert.equal(statusEl().textContent, "To-do marked done.");
  assert.equal(liveEl().textContent, "");
  assert.equal(alertEl().textContent, "");
  assert.equal(document.activeElement?.textContent, "Undo");

  answer = (p) => ({
    structuredContent: p.name === "agenda" ? f.todoFixture : { set_id: "undo:50", incomplete: false, calendar: f.page([]) },
  });
  await click("Undo");
  assert.equal(statusEl().textContent, "To-do restored.");
  assert.equal(liveEl().textContent, "");
  assert.equal(alertEl().textContent, "");
  assert.equal(document.activeElement?.textContent, "Done");

  // zh-CN localization
  host.locale = "zh-CN";
  show(f.todoFixture);
  button("完成").focus();
  answer = () => ({
    structuredContent: { set_id: "cal:51", incomplete: false, calendar: f.page([{ set_id: "cal:51", state: "executed" }]) },
  });
  await click("完成");
  assert.equal(statusEl().textContent, "待办已标记完成。");
  answer = (p) => ({
    structuredContent: p.name === "agenda" ? f.todoFixture : { set_id: "undo:51", incomplete: false, calendar: f.page([]) },
  });
  await click("撤销");
  assert.equal(statusEl().textContent, "待办已恢复。");
});

test("changes draft Save, Send, Confirm, Discard, and Undo announce localized status while restoring focus", async () => {
  // Draft Edit -> Save restores focus to Edit and announces "Draft saved."
  show(f.pendingFixture);
  button("Edit").focus();
  await click("Edit");
  const box = root.querySelector("textarea")!;
  box.value = "Updated draft body.";
  answer = (p) => ({
    structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, body: "Updated draft body." },
  });
  await click("Save");
  assert.equal(statusEl().textContent, "Draft saved.");
  assert.equal(liveEl().textContent, "");
  assert.equal(alertEl().textContent, "");
  assert.equal(document.activeElement?.textContent, "Edit");

  // Send announces "Sent."
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "confirmed" } });
  await click("Send");
  assert.equal(statusEl().textContent, "Sent.");
  assert.equal(alertEl().textContent, "");

  // Discard announces "Discarded."
  show(f.pendingFixture);
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "discarded" } });
  await click("Discard");
  assert.equal(statusEl().textContent, "Discarded.");

  // Event Confirm announces "Confirmed."
  const eventPending = {
    ...f.pendingFixture,
    kind: "event",
    operation: "create",
    proposed: { title: "Sync", calendar: "Work", start: { kind: "date_time", value: "2026-11-20T10:00:00Z" }, end: { kind: "date_time", value: "2026-11-20T11:00:00Z" }, attendees: [] },
  };
  show(eventPending);
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...eventPending, state: "confirmed" } });
  await click("Confirm");
  assert.equal(statusEl().textContent, "Confirmed.");

  // Change set Undo all announces "Undone."
  show(f.moveFixture);
  answer = (p) => ({
    structuredContent: p.name === "changes" ? { ...f.moveFixture, changes: f.page([]) } : { set_id: "undo:1", incomplete: false, changes: f.page([]) },
  });
  await click("Undo all");
  assert.equal(statusEl().textContent, "Undone.");

  // zh-CN localization for Draft Save
  host.locale = "zh-CN";
  show(f.pendingFixture);
  await click("修改");
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, body: "已更新" } });
  await click("保存");
  assert.equal(statusEl().textContent, "草稿已保存。");
});

test("partial failure and server errors populate #alert and clear both #status and #live", async () => {
  // Populate #live first via a successful archive
  show(f.mailFixture);
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:20",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:20" }))),
    },
  });
  await click("Archive");
  assert.equal(liveEl().textContent, "1 moved to Archive");

  // Next action has a partial failure (incomplete: true) -> #alert gets error, #status and #live are cleared
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:21",
      incomplete: true,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Trash", state: "executed", set_id: "moves:21" }))),
    },
  });
  await click("Trash");
  assert.match(alertEl().textContent!, /Some of this did not finish/);
  assert.equal(statusEl().textContent, "");
  assert.equal(liveEl().textContent, "");

  // Server tool_error on reload overrides post-redraw status
  show(f.mailFixture);
  await list();
  await pick(0);
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:22",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:22" }))),
    },
  });
  await click("Archive");
  assert.equal(liveEl().textContent, "1 moved to Archive");
  answer = (p) =>
    p.name === "status"
      ? { isError: true, content: [{ type: "text", text: "Mailbox offline." }], structuredContent: f.mailFixture }
      : { structuredContent: { incomplete: false, changes: f.page([]) } };
  await click("Undo");
  assert.equal(alertEl().textContent, "Mailbox offline.");
  assert.equal(statusEl().textContent, "");
  assert.equal(liveEl().textContent, "");

  // Saved-item Undo with incomplete: true refreshes the card first, then announces the error in #alert
  const savedItem = { ...f.pendingFixture, state: "saved" };
  show(savedItem);
  let refreshed = false;
  answer = (p) => {
    if (p.name === "changes") {
      refreshed = true;
      return { structuredContent: { ...savedItem, state: "uncertain" } };
    }
    return { structuredContent: { set_id: savedItem.set_id, incomplete: true, changes: f.page([]) } };
  };
  await click("Undo");
  assert.equal(refreshed, true, "saved-item partial undo must refresh before throwing Notice");
  assert.match(root.textContent!, /uncertain/);
  assert.match(alertEl().textContent!, /Some of this did not finish/);
  assert.equal(statusEl().textContent, "");
  assert.equal(liveEl().textContent, "");
});

test("preview-card containers isolate sayInline() announcements without touching document #live", async () => {
  const card = document.createElement("div");
  card.className = "preview-card";
  card.dataset.open = "1";
  root.append(card);
  await renderCard(card, structuredClone(f.mailFixture), bridge);
  answer = (p) => ({
    structuredContent: {
      set_id: "moves:30",
      incomplete: false,
      changes: f.page(p.arguments.keys.map((key: string) => ({ key, from: "INBOX", to: "Archive", state: "executed", set_id: "moves:30" }))),
    },
  });
  const archiveBtn = [...card.querySelectorAll("button")].find((b) => b.textContent === "Archive")!;
  archiveBtn.click();
  await tick();
  assert.equal(liveEl().textContent, "", "document #live remains untouched");
  assert.equal(statusEl().textContent, "", "document #status remains untouched");
  assert.equal(alertEl().textContent, "", "document #alert remains untouched");
  const scopedLive = card.querySelector<HTMLElement>(":scope > .sr-only[role='status']")!;
  assert.ok(scopedLive, "preview-card creates its own scoped sr-only status element");
  assert.equal(scopedLive.getAttribute("aria-live"), "polite");
  assert.equal(scopedLive.getAttribute("aria-atomic"), "true");
  assert.equal(scopedLive.textContent, "1 moved to Archive");
});

test("fullscreen Decisions deck/list and Agenda render top-level nav chrome with counts and focus keys", async () => {
  await show(f.mailFixture);
  let nav = root.querySelector<HTMLElement>('nav.nav[aria-label="Views"]')!;
  assert.ok(nav, "fullscreen status deck renders top-level nav");
  assert.equal(root.querySelector('[role="tablist"]'), null, "top-level nav uses buttons, not ARIA tablist");
  let decisions = nav.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!;
  let agendaBtn = nav.querySelector<HTMLButtonElement>('[data-focus-key="nav:agenda"]')!;
  assert.equal(decisions.getAttribute("aria-current"), "page");
  assert.ok(decisions.classList.contains("on"));
  assert.equal(decisions.querySelector(".count")?.textContent, String(f.mailFixture.needs_you));
  assert.equal(agendaBtn.getAttribute("aria-current"), null);
  assert.equal(agendaBtn.querySelector(".count"), null);

  await click("List");
  nav = root.querySelector<HTMLElement>('nav.nav[aria-label="Views"]')!;
  assert.ok(nav, "fullscreen status list also renders top-level nav");
  decisions = nav.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!;
  assert.equal(decisions.getAttribute("aria-current"), "page");
  assert.equal(decisions.querySelector(".count")?.textContent, String(f.mailFixture.needs_you));

  await show(f.agendaFixture);
  nav = root.querySelector<HTMLElement>('nav.nav[aria-label="Views"]')!;
  assert.ok(nav, "fullscreen agenda renders top-level nav");
  decisions = nav.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!;
  agendaBtn = nav.querySelector<HTMLButtonElement>('[data-focus-key="nav:agenda"]')!;
  assert.equal(agendaBtn.getAttribute("aria-current"), "page");
  assert.ok(agendaBtn.classList.contains("on"));
  assert.equal(agendaBtn.textContent, "Agenda");
  assert.equal(decisions.getAttribute("aria-current"), null);
  assert.equal(decisions.querySelector(".count"), null, "Decisions has no count on Agenda (no pre-fetch)");
});

test("Decisions <-> Agenda switches clear stale mail context, announce via #live and focus target nav", async () => {
  await show(f.mailFixture);
  let loadingChecked = false;
  answer = (p) => {
    if (p.name === "agenda") {
      assert.deepEqual(p.arguments, {});
      assert.equal(liveEl().textContent, "Loading…", "Loading… announced via #live during fetch");
      assert.equal(statusEl().textContent, "", "no #status announcement during fetch");
      loadingChecked = true;
      return { structuredContent: structuredClone(f.agendaFixture) };
    }
    assert.equal(p.name, "status");
    assert.deepEqual(p.arguments, {});
    return { structuredContent: structuredClone(f.mailFixture) };
  };
  const agendaBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="nav:agenda"]')!;
  agendaBtn.focus();
  agendaBtn.click();
  await tick();
  await tick();
  assert.ok(loadingChecked, "agenda tool called by switchTo");
  assert.ok(calls.some((c) => c.context && JSON.stringify(c.context.selected_mail) === "[]"), "selected_mail cleared to []");
  assert.equal(root.querySelector('[data-focus-key="nav:agenda"]')?.getAttribute("aria-current"), "page");
  assert.equal((document.activeElement as HTMLElement)?.dataset.focusKey, "nav:agenda");
  assert.equal(liveEl().textContent, "Agenda", "Agenda announced via #live");
  assert.equal(statusEl().textContent, "", "#status stays empty on switch");
  assert.equal(root.querySelector(".notice"), null, "no visible notice banner on switch");

  const decisionsBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!;
  decisionsBtn.focus();
  decisionsBtn.click();
  await tick();
  await tick();
  assert.ok(calls.some((c) => c.name === "status" && JSON.stringify(c.arguments) === "{}"));
  assert.equal(root.querySelector('[data-focus-key="nav:decisions"]')?.getAttribute("aria-current"), "page");
  assert.equal((document.activeElement as HTMLElement)?.dataset.focusKey, "nav:decisions");
  assert.equal(liveEl().textContent, "Decisions");

  // Clicking the already-active Decisions button is a no-op (no status call).
  const statusCalls = calls.filter((c) => c.name === "status").length;
  root.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!.click();
  await tick();
  assert.equal(calls.filter((c) => c.name === "status").length, statusCalls);
});

test("fullscreen Agenda with calendar not configured still renders nav and returns to Decisions", async () => {
  await show({ ...structuredClone(f.agendaFixture), configured: false });
  assert.ok(root.querySelector('nav.nav[aria-label="Views"]'), "unconfigured agenda keeps top-level nav");
  assert.match(root.textContent!, /Calendar not configured/);
  answer = (p) => ({ structuredContent: p.name === "status" ? structuredClone(f.mailFixture) : {} });
  const decisionsBtn = root.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!;
  decisionsBtn.focus();
  decisionsBtn.click();
  await tick();
  await tick();
  assert.equal(root.querySelector('[data-focus-key="nav:decisions"]')?.getAttribute("aria-current"), "page");
});

test("empty fullscreen Decisions offers View agenda and View activity while inline empty, search, reading and change sets omit nav", async () => {
  const emptyGroups = { todos: f.page([]), event_reviews: f.page([]), unsure: f.page([]), unjudgeable: f.page([]) };
  const emptyStatus = { view: "status", groups: emptyGroups, needs_you: 0, counts: {}, decisions: {} };
  const questionOnly = { ...emptyStatus, needs_you: 1, decisions: { open_questions: 1 } };

  for (const data of [emptyStatus, questionOnly]) {
    await show(data);
    assert.equal(root.querySelector('[data-focus-key="nav:decisions"]')?.getAttribute("aria-current"), "page");
    const viewAgenda = root.querySelector<HTMLButtonElement>('[data-focus-key="mail:view-agenda"]')!;
    const viewActivity = root.querySelector<HTMLButtonElement>('[data-focus-key="mail:view-activity"]')!;
    assert.ok(viewAgenda && viewActivity, "empty fullscreen deck offers both ways on");
    assert.equal(viewAgenda.textContent, "View agenda");
    assert.equal(viewActivity.textContent, "View activity");
    assert.ok(viewAgenda.classList.contains("tonal") && viewActivity.classList.contains("tonal"));
    answer = (p) => ({ structuredContent: p.name === "agenda" ? structuredClone(f.agendaFixture) : p.name === "changes" ? structuredClone(f.recentFixture) : {} });
    viewActivity.click();
    await tick();
    await tick();
    assert.deepEqual(tools().at(-1), { name: "changes", arguments: {} });
    assert.equal(root.querySelector('[data-focus-key="nav:activity"]')?.getAttribute("aria-current"), "page");
    // From the Activity tab, Decisions is one tap back.
    answer = (p) => ({ structuredContent: p.name === "status" ? structuredClone(data) : {} });
    root.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!.click();
    await tick();
    await tick();
    assert.equal(root.querySelector('[data-focus-key="nav:decisions"]')?.getAttribute("aria-current"), "page");
    answer = (p) => ({ structuredContent: p.name === "agenda" ? structuredClone(f.agendaFixture) : {} });
    root.querySelector<HTMLButtonElement>('[data-focus-key="mail:view-agenda"]')!.click();
    await tick();
    await tick();
    assert.equal(root.querySelector('[data-focus-key="nav:agenda"]')?.getAttribute("aria-current"), "page");
  }

  inline();
  for (const data of [emptyStatus, { ...emptyStatus, decisions: { open_questions: 1 } }]) {
    await show(data);
    assert.equal(buttons().length, 0, `inline empty status keeps 0 buttons: ${JSON.stringify(data.decisions)}`);
    assert.equal(root.querySelector("nav"), null);
  }

  host.displayMode = "fullscreen";
  await show({ view: "search", items: [f.envelope] });
  assert.equal(root.querySelector("nav"), null, "search card renders no top-level nav");
  await show(f.readFixture);
  assert.equal(root.querySelector("nav"), null, "single-mail reading card renders no top-level nav");
  await show(f.moveFixture);
  assert.equal(root.querySelector("nav"), null, "single change set renders no top-level nav");
  await show(f.pendingFixture);
  assert.equal(root.querySelector("nav"), null, "single pending confirmation renders no top-level nav");
  // The recent sets list is the Activity tab itself.
  await show(f.recentFixture);
  assert.ok(root.querySelector('nav.nav[aria-label="Views"]'), "the Activity list is a top-level surface");
  assert.equal(root.querySelector('[data-focus-key="nav:activity"]')?.getAttribute("aria-current"), "page");
  assert.equal(root.querySelector('[data-focus-key="nav:activity"]')!.textContent, "Activity");
  assert.equal(root.querySelector('[data-focus-key="nav:decisions"] .count'), null, "no count on Activity: Decisions is not pre-fetched");
  inline();
  await show(f.recentFixture);
  assert.equal(root.querySelector("nav"), null, "inline Activity card renders no nav");

  host.locale = "zh-CN";
  host.displayMode = "fullscreen";
  await show(f.mailFixture);
  const zhNav = root.querySelector('nav.nav')!;
  assert.equal(zhNav.getAttribute("aria-label"), "视图");
  assert.match(zhNav.textContent!, /待处理/);
  assert.match(zhNav.textContent!, /日程/);
  assert.match(zhNav.textContent!, /动态/);
  await show(questionOnly);
  assert.equal(root.querySelector('[data-focus-key="mail:view-agenda"]')?.textContent, "查看日程");
  assert.equal(root.querySelector('[data-focus-key="mail:view-activity"]')?.textContent, "查看动态");
});


// ---- MCP-native UX v2: three tabs, one way back, one model context, questions answered in place
test("three tabs: Activity is a top-level surface beside Decisions and Agenda, reached with a fresh changes({}) call", async () => {
  await show(f.mailFixture);
  const nav = root.querySelector<HTMLElement>('nav.nav[aria-label="Views"]')!;
  assert.ok(nav);
  assert.deepEqual([...nav.querySelectorAll("button")].map((b) => b.textContent), ["Decisions7", "Agenda", "Activity"]);
  assert.deepEqual([...nav.querySelectorAll("button")].map((b) => b.dataset.focusKey), ["nav:decisions", "nav:agenda", "nav:activity"]);
  assert.equal(root.querySelector('[data-focus-key="nav:activity"]')!.classList.contains("tonal"), false, "tabs are not buttons of the hierarchy");
  answer = (p) => ({ structuredContent: p.name === "changes" ? structuredClone(f.recentFixture) : structuredClone(f.mailFixture) });
  const activity = root.querySelector<HTMLButtonElement>('[data-focus-key="nav:activity"]')!;
  activity.focus();
  activity.click();
  await tick();
  await tick();
  assert.deepEqual(tools().at(-1), { name: "changes", arguments: {} });
  assert.equal(root.querySelector('[data-focus-key="nav:activity"]')?.getAttribute("aria-current"), "page");
  assert.equal(root.querySelector('[data-focus-key="nav:activity"]')?.classList.contains("on"), true);
  assert.equal((document.activeElement as HTMLElement)?.dataset.focusKey, "nav:activity");
  assert.equal(liveEl().textContent, "Activity");
  assert.match(root.querySelector("h1")!.textContent!, /Recent changes/);
  assert.equal(root.querySelector('[data-focus-key="changes:back"]'), null, "a top-level surface has no Back");
  // Back to Decisions by tab, with a fresh status.
  answer = (p) => ({ structuredContent: p.name === "status" ? structuredClone(f.mailFixture) : {} });
  root.querySelector<HTMLButtonElement>('[data-focus-key="nav:decisions"]')!.click();
  await tick();
  await tick();
  assert.deepEqual(tools().at(-1), { name: "status", arguments: {} });
  assert.equal(root.querySelector('[data-focus-key="nav:decisions"]')?.getAttribute("aria-current"), "page");
});

test("zero navigation dead-ends: Back from a confirmation or change set returns to a fresh Decisions, Activity or Agenda, and never shows inline", async () => {
  // Decisions → a pending confirmation → Back reloads status: what was just confirmed is gone from it.
  show(f.mailFixture);
  answer = () => ({ structuredContent: f.pendingFixture });
  await click("Review");
  assert.deepEqual(tools().at(-1), { name: "changes", arguments: { set_id: "draft-1", pending_id: "pending-1" } });
  assert.equal(root.querySelector("nav"), null, "the confirmation is not a top-level surface");
  const back = root.querySelector<HTMLButtonElement>('[data-focus-key="changes:back"]')!;
  assert.ok(back, "the confirmation reached from Decisions has a way back");
  assert.equal(back.textContent, "Back");
  assert.equal(back.parentElement!.nextElementSibling?.tagName, "H1", "Back sits above the heading, as on a reading view");
  assert.equal(root.firstElementChild, back.parentElement, "Back is the first control of the view");
  // Confirming, then refreshing the set, keeps the way back.
  answer = (p) => ({ structuredContent: p.name === "apply" ? {} : { ...f.pendingFixture, state: "confirmed" } });
  await click("Send");
  assert.ok(root.querySelector('[data-focus-key="changes:back"]'), "the refreshed set keeps Back");
  const confirmed = { ...structuredClone(f.mailFixture), pending: [] };
  answer = (p) => ({ structuredContent: p.name === "status" ? confirmed : {} });
  await click("Back");
  assert.deepEqual(tools().at(-1), { name: "status", arguments: {} });
  assert.equal(root.querySelector('[data-focus-key="nav:decisions"]')?.getAttribute("aria-current"), "page");
  assert.equal(root.querySelector('[data-focus-key="changes:back"]'), null);
  assert.match(root.textContent!, /Nothing needs you|Needs you/);
  assert.ok(!root.textContent!.includes("Waiting for your confirmation"), "the confirmed item is gone from the fresh status");

  // Activity → a change set → Back returns to a fresh Activity list.
  answer = (p) => ({ structuredContent: p.name === "changes" ? (p.arguments.set_id ? structuredClone(f.moveFixture) : structuredClone(f.recentFixture)) : {} });
  await show(f.recentFixture);
  const reviews = buttons().filter((b) => b.textContent === "Review");
  assert.ok(reviews.length >= 2);
  reviews[1].click(); // the first change set
  await tick();
  assert.deepEqual(tools().at(-1), { name: "changes", arguments: { set_id: "local-01jd5q" } });
  assert.ok(root.querySelector('[data-focus-key="changes:back"]'), "a change set reached from Activity has a way back");
  await click("Back");
  assert.deepEqual(tools().at(-1), { name: "changes", arguments: {} });
  assert.equal(root.querySelector('[data-focus-key="nav:activity"]')?.getAttribute("aria-current"), "page");
  assert.equal(root.querySelector('[data-focus-key="changes:back"]'), null);
  // Undo all refreshes the set in place and keeps the way back.
  await click("Review");
  await tick();
  assert.ok(root.querySelector('[data-focus-key="changes:back"]'));
  answer = (p) => ({ structuredContent: p.name === "act" ? { incomplete: false, changes: f.page([]) } : p.name === "changes" ? { ...structuredClone(f.moveFixture), changes: f.page([]) } : {} });
  await click("Undo all");
  assert.ok(root.querySelector('[data-focus-key="changes:back"]'), "a refreshed set keeps Back");
  assert.match(statusEl().textContent!, /Undone\./);

  // Agenda → a to-do completion that needs a confirmation → Back returns to the agenda it came from.
  const receipt = { view: "changes", set_id: "cal:9", incomplete: true, changes: f.page([]), calendar: f.page([]), items: f.page([]) };
  show(f.todoFixture);
  answer = (p) => ({ structuredContent: p.name === "act" ? structuredClone(receipt) : p.name === "changes" ? { ...structuredClone(receipt), incomplete: false } : { ...structuredClone(f.agendaFixture), todos: structuredClone(f.todoFixture.todos) } });
  await click("Done");
  assert.deepEqual(tools().at(-1), { name: "act", arguments: { action: "complete_todo", calendar: "todo", id: "todo-1.ics", expected_revision: '"r1"' } });
  assert.match(alertEl().textContent!, /did not finish/);
  assert.ok(root.querySelector('[data-focus-key="changes:back"]'), "the receipt reached from the agenda has a way back");
  button("Back").focus();
  await click("Back");
  assert.deepEqual(tools().at(-1), { name: "agenda", arguments: { date: "2026-11-16", view: "day" } });
  assert.equal(root.querySelector('[data-focus-key="nav:agenda"]')?.getAttribute("aria-current"), "page");
  assert.equal((document.activeElement as HTMLElement)?.dataset.focusKey, "agenda:todo:todo-1.ics", "focus returns to the to-do row");

  // Inline cards never show Back, and a card opened without a way back has none either.
  inline();
  await renderCard(root, structuredClone(f.pendingFixture), bridge, undefined, { back: () => {} });
  assert.equal(root.querySelector('[data-focus-key="changes:back"]'), null);
  host.displayMode = "fullscreen";
  await show(f.moveFixture);
  assert.equal(root.querySelector('[data-focus-key="changes:back"]'), null, "a change set opened by the host has nothing to go back to");
});

test("answering an open question in Decisions records the answer and reloads status; a receipt opens with the way back", async () => {
  show(f.deckFixture);
  const q = f.question;
  assert.match(root.textContent!, /Open questions1/);
  const card = root.querySelector<HTMLElement>("article.card")!;
  assert.ok(card.classList.contains("card"));
  assert.equal(root.querySelectorAll("article.card").length, 2, "the question and the focused mail each have a card");
  assert.ok(button(q.mail.sender), "the mail it is about is one tap away without duplicating the title");
  assert.ok(button("Move to waiting").classList.contains("tonal") && button("Keep open").classList.contains("tonal"));
  assert.equal(button("Not doing it"), undefined, "only the offered answers are shown");
  // The linked mail opens in place, and Back returns to the deck with the question still there.
  answer = () => ({ structuredContent: f.readFixture });
  button(q.mail.sender).focus();
  await click(q.mail.sender);
  assert.deepEqual(tools().at(-1), { name: "read", arguments: { key: q.mail.key, folder: q.mail.folder } });
  assert.match(root.textContent!, /Could you confirm/);
  await click("Back");
  assert.match(root.textContent!, /Open questions1/, "Back returns to the deck");
  assert.equal((document.activeElement as HTMLElement)?.dataset.focusKey, `mail:question-mail:${q.uid}`);
  assert.ok(!tools().some((c) => c.name === "status"), "without a server round trip");
  // Answering: the act, then a fresh status without the question, said in the message line.
  calls = [];
  answer = (p) => {
    if (p.name === "act") { assert.deepEqual(p.arguments, { action: "answer_matter", uid: q.uid, question_id: q.question.id, answer: "wait" }); return { structuredContent: { incomplete: false, changes: f.page([]) } }; }
    const fresh = structuredClone(f.deckFixture);
    fresh.open_questions = [];
    fresh.decisions.open_questions = 0;
    fresh.needs_you -= 1;
    return { structuredContent: p.name === "status" ? fresh : {} };
  };
  await click("Move to waiting");
  assert.deepEqual(tools().map((c) => c.name), ["act", "status"]);
  assert.equal(statusEl().textContent, "Answer recorded.");
  assert.equal(alertEl().textContent, "");
  assert.equal(root.textContent!.includes("Open questions"), false);
  assert.equal(root.textContent!.includes("Invoice for November"), false);
  assert.match(root.textContent!, /Decisions8/, "one decision fewer in the tab's count");
  assert.doesNotMatch(root.textContent!, /Decisions9/);
  assert.equal(root.querySelector('[data-focus-key="nav:decisions"]')?.getAttribute("aria-current"), "page");
  // A receipt that is a change set (a decision the next sync records) opens on its own, with the way back.
  const receipt = { view: "changes", set_id: "matters:1", memory_pending: true, incomplete: false, changes: f.page([]), calendar: f.page([]), items: f.page([]) };
  show(f.deckFixture);
  answer = (p) => ({ structuredContent: p.name === "act" ? structuredClone(receipt) : p.name === "changes" ? structuredClone(receipt) : structuredClone(f.deckFixture) });
  await click("Keep open");
  assert.deepEqual(tools().at(-1), { name: "act", arguments: { action: "answer_matter", uid: q.uid, question_id: q.question.id, answer: "keep_open" } });
  assert.match(statusEl().textContent!, /Answer saved\. The next sync will record your decision\./);
  assert.equal(root.querySelector("h1")!.textContent, "Changes", "the receipt opened as its own change set");
  assert.ok(root.querySelector('[data-focus-key="changes:back"]'));
  await click("Back");
  assert.deepEqual(tools().at(-1), { name: "status", arguments: {} });
  assert.match(root.textContent!, /Open questions1/, "Back from the receipt reloads status");
  // The list view answers in place too, and stays on the list.
  show({ ...structuredClone(f.deckFixture), open_questions: [q] });
  await list();
  assert.match(root.textContent!, /Open questions1/);
  assert.equal(root.querySelectorAll("article.card").length, 1, "the list has no focused-mail card, only the question's");
  answer = (p) => ({ structuredContent: p.name === "act" ? { incomplete: false } : p.name === "status" ? { ...structuredClone(f.mailFixture) } : {} });
  calls = [];
  await click("Keep open");
  assert.deepEqual(tools().map((c) => c.name), ["act", "status"]);
  assert.equal(button("One at a time").getAttribute("aria-pressed"), "false");
  assert.equal(button("List").getAttribute("aria-pressed"), "true", "the list stays a list");
});

test("the deck's Previous steps back to a skipped mail, and the drawer closes on the next mail", async () => {
  show(f.deckFixture);
  assert.equal(button("Previous"), undefined, "nothing to step back to at the start");
  await click("Skip");
  assert.ok(root.textContent!.includes("Lease renewal") && !root.textContent!.includes("A quick decision on Friday"));
  assert.equal(button("Previous").dataset.focusKey, "mail:prev");
  assert.ok(button("Previous").classList.contains("apart"), "Previous and Skip sit apart at the end");
  assert.equal(button("Skip").classList.contains("apart"), false);
  button("Previous").focus();
  await click("Previous");
  assert.ok(root.textContent!.includes("A quick decision on Friday"), "the skipped mail is back in focus");
  assert.equal((document.activeElement as HTMLElement)?.dataset.focusKey, "mail:primary", "focus lands on the recommended action");
  assert.deepEqual(contexts().at(-1).selected_mail.map((m: Data) => m.id), ["<msg-1@example.test>"], "the model hears the mail in focus again");
  // Skipping to the end and starting over keeps the drawer closed.
  await click("Move…");
  assert.ok(root.querySelector('.chips[role="group"]'));
  const g = f.deckFixture.groups;
  const queue = ["todos", "event_reviews", "unsure", "unjudgeable"].reduce((n, name) => n + (g as Record<string, { items: unknown[] }>)[name].items.length, 0);
  for (let i = 0; i < queue; i++) await click("Skip");
  assert.match(root.textContent!, /Nothing left to review/);
  assert.equal(root.querySelector('.chips[role="group"]'), null);
  assert.equal(button("Previous"), undefined, "no Previous once the deck is empty: Start over is the way back");
  await click("Start over");
  assert.ok(root.textContent!.includes("A quick decision on Friday"));
  assert.equal(root.querySelector('[data-focus-key="mail:move-toggle"]')!.getAttribute("aria-expanded"), "false");
});

test("the agenda's day stepper moves by the calendar's own dates in UTC, whatever the browser's zone", async () => {
  assert.equal(shiftDate("2026-11-16", 1), "2026-11-17");
  assert.equal(shiftDate("2026-11-16", -1), "2026-11-15");
  assert.equal(shiftDate("2026-11-30", 1), "2026-12-01", "month end");
  assert.equal(shiftDate("2026-12-31", 1), "2027-01-01", "year end");
  assert.equal(shiftDate("2028-02-28", 1), "2028-02-29", "leap year");
  assert.equal(shiftDate("2027-02-28", 1), "2027-03-01");
  assert.equal(shiftDate("2026-03-01", -1), "2026-02-28");
  assert.equal(shiftDate("2026-01-01", -365), "2025-01-01");
  show(f.agendaFixture);
  const prev = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:day:prev"]')!;
  const today = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:day:today"]')!;
  const next = root.querySelector<HTMLButtonElement>('[data-focus-key="agenda:day:next"]')!;
  assert.ok(prev && today && next, "a day view has the stepper");
  assert.equal(prev.textContent, "←");
  assert.equal(prev.getAttribute("aria-label"), "Previous day");
  assert.equal(next.textContent, "→");
  assert.equal(next.getAttribute("aria-label"), "Next day");
  assert.equal(today.textContent, "Today");
  const group = prev.parentElement!;
  assert.equal(group.getAttribute("role"), "group");
  assert.equal(group.getAttribute("aria-label"), "Monday, November 16", "the stepper is named after the day it steps");
  assert.ok(group.classList.contains("segmented") && group.classList.contains("apart"));
  assert.equal(root.querySelector('[data-focus-key="agenda:view:day"]')!.parentElement, root.querySelector('[data-focus-key="agenda:view:week"]')!.parentElement, "Day/Week stays its own joined control");
  answer = (p) => ({ structuredContent: { ...structuredClone(p.arguments.view === "week" ? f.weekFixture : f.agendaFixture), date: p.arguments.date ?? f.agendaFixture.date } });
  const stepper = (k: "prev" | "today" | "next") => root.querySelector<HTMLButtonElement>(`[data-focus-key="agenda:day:${k}"]`)!;
  stepper("next").click();
  await tick();
  assert.deepEqual(tools().at(-1), { name: "agenda", arguments: { date: "2026-11-17", view: "day" } });
  assert.equal(stepper("next").parentElement!.getAttribute("aria-label"), "Tuesday, November 17");
  stepper("prev").click();
  await tick();
  assert.deepEqual(tools().at(-1), { name: "agenda", arguments: { date: "2026-11-16", view: "day" } });
  assert.equal(stepper("prev").parentElement!.getAttribute("aria-label"), "Monday, November 16");
  stepper("today").click();
  await tick();
  assert.deepEqual(tools().at(-1), { name: "agenda", arguments: { view: "day" } }, "Today names no date: the server uses its own");
  assert.equal(contexts().at(-1).date, "2026-11-16");
  // A week has no stepper; the inline card has neither.
  await click("Week");
  assert.equal(root.querySelector('[data-focus-key="agenda:day:next"]'), null);
  inline();
  show(f.agendaFixture);
  assert.equal(root.querySelector('[data-focus-key="agenda:day:next"]'), null);
  assert.equal(root.querySelector('[data-focus-key="agenda:view:day"]'), null);
  // Chinese chrome.
  host.displayMode = "fullscreen";
  host.locale = "zh-CN";
  show(f.agendaFixture);
  const zh = root.querySelector('[data-focus-key="agenda:day:prev"]')!;
  assert.equal(zh.getAttribute("aria-label"), "前一天");
  assert.equal(root.querySelector('[data-focus-key="agenda:day:next"]')!.getAttribute("aria-label"), "后一天");
  assert.equal(root.querySelector('[data-focus-key="agenda:day:today"]')!.textContent, "今天");
  // A day view without a date on the wire shows no stepper rather than inventing one.
  host.locale = "en";
  show({ ...structuredClone(f.agendaFixture), date: null });
  assert.equal(root.querySelector('[data-focus-key="agenda:day:next"]'), null);
});

test("Agenda and Changes tell the model their surface and what it holds, once per change, never from a stale card", async () => {
  show(f.todoFixture);
  assert.deepEqual(contexts().at(-1), { view: "agenda", date: "2026-11-16", range: "day", overdue_count: 1, open_questions: [], selected_mail: [] });
  // Marking a to-do done redraws the agenda: the context is unchanged, so nothing is sent.
  answer = () => ({ structuredContent: { set_id: "cal-9", incomplete: false, calendar: f.page([{ set_id: "cal:9", state: "executed", operation: "update" }]) } });
  const n = contexts().length;
  await click("Done");
  assert.equal(contexts().length, n, "a redraw of the same agenda is not news");
  show(f.matterFixture);
  assert.deepEqual(contexts().at(-1), { view: "agenda", date: "2026-11-16", range: "day", overdue_count: 0, open_questions: ["matter-1"], selected_mail: [] });
  show(f.weekFixture);
  assert.deepEqual(contexts().at(-1), { view: "agenda", date: "2026-11-16", range: "week", overdue_count: 0, open_questions: [], selected_mail: [] });
  // Changes: the list, a set, an item.
  show(f.recentFixture);
  assert.deepEqual(contexts().at(-1), { view: "activity", selected_mail: [] });
  show(f.moveFixture);
  assert.deepEqual(contexts().at(-1), { view: "changes", set_id: "moves:01JD5Q", selected_mail: [] });
  show(f.pendingFixture);
  assert.deepEqual(contexts().at(-1), { view: "changes", set_id: "draft-1", pending_id: "pending-1", selected_mail: [] });
  // A nested section of a multi-item set reports nothing on its own: the set already did.
  calls = [];
  show({
    view: "changes", set_id: "multi-1", incomplete: false, changes: f.page([]), calendar: f.page([]),
    items: f.page([{ ...f.pendingFixture, pending_id: "p1" }, { ...f.pendingFixture, pending_id: "p2" }]),
  });
  assert.deepEqual(contexts(), [{ view: "changes", set_id: "multi-1", selected_mail: [] }]);
  // Stale cards stop telling the model.
  show(f.recentFixture);
  root.dataset.stale = "1";
  calls = [];
  show(f.todoFixture);
  assert.deepEqual(contexts(), [], "a record tells the model nothing");
  delete root.dataset.stale;
  // Inline cards never speak to the model.
  inline();
  calls = [];
  show(f.todoFixture);
  show(f.recentFixture);
  show(f.pendingFixture);
  assert.deepEqual(contexts(), []);
});

test("the M3 deck's callout keeps Stagecoach's words apart from the mail's, and the suggested move stays the primary action", async () => {
  const focusedCard = () => [...root.querySelectorAll<HTMLElement>("article.card")].at(-1)!;
  show(f.deckFixture);
  const card = focusedCard();
  const callout = card.querySelector<HTMLElement>(".callout")!;
  assert.equal(card.querySelector(".subject")!.textContent, "A quick decision on Friday");
  assert.equal(card.querySelector(".meta")!.textContent, "Alex Chen");
  assert.match(card.querySelector(".date")!.textContent!, /^Nov 15(, 2026)?$/);
  assert.equal(card.querySelector(".tag")!.textContent, "to-do");
  assert.equal(callout.textContent, "Asks you to choose a date");
  // An event candidate: the review reason is Stagecoach's reading, the appointment is the mail's.
  await click("Skip");
  await click("Skip");
  await click("Skip");
  const review = focusedCard().querySelector<HTMLElement>(".callout")!;
  assert.match(review.textContent!, /^DentistNov 18(, 2026)?Rescheduled event$/);
  assert.ok(focusedCard().querySelector(".subject")!.textContent!.includes("Your appointment on Thursday"));
  // A move suggestion: the folder is on the filled button; the drawer offers the rest.
  const moveSuggested = structuredClone(f.mailFixture);
  moveSuggested.groups.todos.items[0].suggestion = { action: "move", folder: "Work", reason: "Project mail" };
  show(moveSuggested);
  assert.equal(button("Move to Work").classList.contains("primary"), true);
  assert.equal(root.querySelector("article.card .callout")!.textContent, "Asks you to choose a date");
  await click("Move…");
  assert.deepEqual([...root.querySelectorAll('.chips[role="group"] button.chip')].map((b) => b.textContent), ["Receipts", "Travel"]);
});

test("clicking an item highlights it and sends focused context without adding banners, and clicking again clears it", async () => {
  // Decisions: clicking an Open question card highlights it and updates model context; clicking its button does not toggle focus.
  show(f.deckFixture);
  const questionCard = root.querySelectorAll<HTMLElement>("article.card")[0];
  const mailCard = root.querySelectorAll<HTMLElement>("article.card")[1];
  assert.ok(questionCard.classList.contains("selectable"));
  assert.equal(questionCard.classList.contains("selected"), false);
  questionCard.click();
  await tick();
  assert.equal(questionCard.classList.contains("selected"), true);
  assert.equal(questionCard.getAttribute("aria-current"), "true");
  assert.equal(contexts().at(-1).focused?.kind, "question");
  assert.equal(contexts().at(-1).focused?.id, f.deckFixture.open_questions[0].uid);
  // Clicking the deck mail card clears the question highlight.
  mailCard.click();
  await tick();
  assert.equal(questionCard.classList.contains("selected"), false);
  assert.equal(questionCard.getAttribute("aria-current"), null);
  assert.equal(contexts().at(-1).focused, undefined);

  // List mode: checking/clicking a mail row highlights it too.
  await list();
  const mailRow = [...root.querySelectorAll<HTMLElement>("article.row")].find((r) => r.querySelector('input[type="checkbox"]'))!;
  assert.ok(mailRow.classList.contains("selectable"));
  mailRow.click();
  await tick();
  assert.equal(mailRow.classList.contains("selected"), true);
  assert.equal(mailRow.getAttribute("aria-current"), "true");
  mailRow.click();
  await tick();
  assert.equal(mailRow.classList.contains("selected"), false);

  // Agenda (fullscreen): clicking event and to-do rows moves the highlight cleanly and updates focused context.
  show(f.todoFixture);
  const rows = [...root.querySelectorAll<HTMLElement>("article.row")];
  assert.ok(rows.length >= 2);
  rows[0].click();
  await tick();
  assert.equal(rows[0].classList.contains("selected"), true);
  assert.equal(contexts().at(-1).focused?.kind, "event");
  const todoRow = rows.find((r) => r.textContent!.includes("Pay the invoice"))!;
  todoRow.click();
  await tick();
  assert.equal(rows[0].classList.contains("selected"), false);
  assert.equal(todoRow.classList.contains("selected"), true);
  assert.equal(contexts().at(-1).focused?.kind, "todo");
  // Clicking again clears highlight and removes focused.
  todoRow.click();
  await tick();
  assert.equal(todoRow.classList.contains("selected"), false);
  assert.equal(contexts().at(-1).focused, undefined);

  // Activity: clicking a recent change set highlights it and sends focused context.
  show(f.recentFixture);
  const setRow = [...root.querySelectorAll<HTMLElement>("article.row")].find((r) => r.textContent!.includes("3 mails archived"))!;
  setRow.click();
  await tick();
  assert.equal(setRow.classList.contains("selected"), true);
  assert.equal(contexts().at(-1).focused?.kind, "change_set");

  // Inline card: clicking an item also highlights and sends focused context (initial render still sends nothing).
  inline();
  calls = [];
  show(f.agendaFixture);
  assert.deepEqual(contexts(), []);
  const inlineRow = root.querySelector<HTMLElement>("article.row")!;
  inlineRow.click();
  await tick();
  assert.equal(inlineRow.classList.contains("selected"), true);
  assert.equal(contexts().at(-1).focused?.kind, "event");

  // Stale card: items are not selectable and clicks do nothing.
  host.displayMode = "fullscreen";
  root.dataset.stale = "1";
  calls = [];
  show(f.agendaFixture);
  const staleRow = root.querySelector<HTMLElement>("article.row")!;
  assert.equal(staleRow.classList.contains("selectable"), false);
  staleRow.click();
  await tick();
  assert.equal(staleRow.classList.contains("selected"), false);
  assert.deepEqual(contexts(), []);
  delete root.dataset.stale;
});
