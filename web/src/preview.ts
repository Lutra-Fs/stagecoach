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
      : p.name === "status" ? (a._page ? { view: "rows", values: [{ ...f.envelope, key: "more-1", subject: "One more from the next page", reason: "" }, { ...f.envelope, key: "more-2", subject: "And a second one, packed on the same page", reason: "" }], shown: 2, total: 2, truncated: false } : f.mailFixture)
      : p.name === "agenda" ? (a.view === "week" ? f.weekFixture : f.agendaFixture)
      : p.name === "changes" ? (a.pending_id ? f.pendingFixture : f.moveFixture)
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
for (const [name, data, open] of [
  ["Decisions · inline", f.mailFixture, 0], ["Decisions · deck", f.deckFixture, 1], ["Decisions · list", f.mailFixture, 1],
  ["Reading", f.readFixture, 1],
  ["Recent changes · inline", f.recentFixture, 0], ["Change set", f.moveFixture, 1],
  ["Confirm a reply · inline", { ...f.pendingFixture, inline_ok: true }, 0], ["Confirm a reply · open", f.pendingFixture, 1], ["Uncertain outcome", f.uncertainFixture, 0],
  ["Agenda · inline", f.agendaFixture, 0], ["Agenda · day", f.agendaFixture, 1], ["Agenda · week", f.weekFixture, 1],
  ["Matter question", f.matterFixture, 1], ["Event to review", f.reviewFixture, 1],
  ["Server error", error, 0],
] as const) {
  root.append(el("p", name, "preview-label"));
  const card = el("div", "", "preview-card");
  if (open) card.dataset.open = "1";
  root.append(card);
  renderCard(card, structuredClone(data), bridge);
}
root.append(el("p", "Last bridge call", "preview-label"), log);
const style = el("style", ".preview-label{margin:28px 0 6px;font-size:11px;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}.preview-card{border:1px solid var(--line);border-radius:12px;padding:12px 16px}body{background:var(--surface)}");
document.head.append(style);
