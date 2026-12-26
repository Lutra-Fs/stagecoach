import { mail } from "./mail";
import { changes } from "./changes";
import { agenda } from "./agenda";
import { whole, type Data, type Bridge } from "./ui";
export type Kind = "mail" | "agenda" | "changes";
export const kindOf = (data: Data): Kind =>
  data.view === "agenda" ? "agenda" : data.view === "changes" ? "changes" : data.view ? "mail"
    : "events" in data || "configured" in data ? "agenda"
    : "sets" in data || "changes" in data || "pending_id" in data || "state" in data || "change_id" in data ? "changes"
      : "mail";
/** Render one tool result; a result that arrived in parts (`fragment`, `row`, `rows`) is made whole first. */
export function renderCard(root: HTMLElement, data: Data, bridge: Bridge): Promise<void> {
  const draw = (view: Data) => ({ mail, agenda, changes })[kindOf(view)](root, view, bridge);
  if (data.view === "fragment" || data.view === "row" || data.view === "rows") return whole(bridge, data).then(draw);
  try { draw(data); return Promise.resolve(); } catch (error) { return Promise.reject(error); }
}
