import { el, type Bridge, type Data } from "./ui";
import { renderCard } from "./render";
import { theme } from "./theme";
import * as f from "./fixtures";
// Local preview with fake data: each view as the inline card and as the working view. Query: ?theme=dark&locale=zh-CN
const root = document.getElementById("app")!, params = new URLSearchParams(location.search);
const locale = params.get("locale") ?? "en", log = el("pre", "", "body");
const bridge: Bridge = {
  getHostContext: () => ({ locale, displayMode: "inline" }),
  requestDisplayMode: async () => ({ mode: "inline" }),
  updateModelContext: async (p) => void (log.textContent = JSON.stringify(p)),
  sendMessage: async (p) => { log.textContent = JSON.stringify(p); return {}; },
  callServerTool: async (p) => {
    log.textContent = JSON.stringify(p);
    const a = p.arguments;
    const data: Data =
      p.name === "read" ? f.readFixture
      : p.name === "status" ? (a._page ? { view: "rows", values: [{ ...f.envelope, key: "more-1", subject: "One more from the next page", reason: "" }, { ...f.envelope, key: "more-2", subject: "And a second one, packed on the same page", reason: "" }], shown: 2, total: 2, truncated: false } : f.deckFixture)
      : p.name === "agenda" ? { ...(a.view === "week" ? f.weekFixture : f.agendaFixture), date: a.date ?? f.agendaFixture.date }
      : p.name === "changes" ? (a.pending_id ? f.pendingFixture : a.set_id ? f.moveFixture : f.recentFixture)
      : p.name === "apply" ? { ...f.pendingFixture, state: a.action === "confirm" ? "confirmed" : a.action === "discard" ? "discarded" : "pending", body: a.body ?? f.pendingFixture.body }
      : a.action === "answer_matter" ? { incomplete: false }
      : a.action === "undo" ? { set_id: "undo:1", incomplete: false, changes: f.page([]) }
      : { set_id: "moves:9", incomplete: false, changes: f.page(a.keys.map((key: string, id: number) => ({ id, key, set_id: "moves:9", from: a.folder, to: a.to ?? "Archive", state: "executed" }))) };
    return { structuredContent: structuredClone(data), _meta: { card_tokens: { "pending-1": "test-card-token" } } };
  },
};
theme({ theme: params.get("theme") === "dark" ? "dark" : "light", locale });
root.replaceChildren();
const error = { ...f.mailFixture, tool_error: "The mail server did not answer. Nothing was changed." };
for (const [name, data, open, asList] of [
  ["Decisions · inline", f.mailFixture, 0, 0], ["Decisions · M3 deck with an open question", f.deckFixture, 1, 0], ["Decisions · list", f.mailFixture, 1, 1],
  ["Reading", f.readFixture, 1, 0],
  ["Activity · inline", f.recentFixture, 0, 0], ["Activity · tab", f.recentFixture, 1, 0], ["Change set", f.moveFixture, 1, 0],
  ["Confirm a reply · inline", { ...f.pendingFixture, inline_ok: true }, 0, 0], ["Confirm a reply · open (Edit shows To, Subject and Message)", f.pendingFixture, 1, 0], ["Uncertain outcome", f.uncertainFixture, 0, 0],
  ["Agenda · inline", f.agendaFixture, 0, 0], ["Agenda · day with the day stepper", f.agendaFixture, 1, 0], ["Agenda · week", f.weekFixture, 1, 0],
  ["Matter question", f.matterFixture, 1, 0], ["Event to review", f.reviewFixture, 1, 0],
  ["Server error", error, 0, 0],
] as const) {
  root.append(el("p", name, "preview-label"));
  const card = el("div", "", "preview-card");
  if (open) card.dataset.open = "1";
  root.append(card);
  renderCard(card, structuredClone(data), bridge, undefined, asList ? { asList: true } : undefined);
}
root.append(el("p", "Last bridge call", "preview-label"), log);
const style = el("style", ".preview-label{margin:28px 0 6px;font-size:11px;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}.preview-card{border:1px solid var(--line);border-radius:12px;padding:12px 16px}.preview-card.full{padding-bottom:12px}.preview-card .sticky{position:static}body{background:var(--surface)}");
document.head.append(style);
