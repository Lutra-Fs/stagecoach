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
const assembled = new WeakMap<Data, Promise<Data>>();
const latest = new WeakMap<HTMLElement, object>();
const isPartial = (data: Data) => data.view === "fragment" || data.view === "row" || data.view === "rows";
function assemble(bridge: Bridge, data: Data): Promise<Data> {
  let pending = assembled.get(data);
  if (!pending) {
    pending = whole(bridge, data).catch((error) => {
      if (assembled.get(data) === pending) assembled.delete(data);
      throw error;
    });
    assembled.set(data, pending);
  }
  return pending;
}
/** Render one tool result; a result that arrived in parts (`fragment`, `row`, `rows`) is made whole first. */
export function renderCard(root: HTMLElement, data: Data, bridge: Bridge, isCurrent?: () => boolean): Promise<void> {
  const token = {};
  latest.set(root, token);
  const draw = (view: Data) => {
    if (latest.get(root) !== token || (isCurrent && !isCurrent())) return;
    ({ mail, agenda, changes })[kindOf(view)](root, view, bridge);
  };
  if (isPartial(data)) return assemble(bridge, data).then(draw);
  try { draw(data); return Promise.resolve(); } catch (error) { return Promise.reject(error); }
}
