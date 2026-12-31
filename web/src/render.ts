import { mail } from "./mail";
import { changes } from "./changes";
import { agenda } from "./agenda";
import { whole, text, el, type Data, type Bridge, type Navigator, type NavOptions, type View } from "./ui";
export type Kind = "mail" | "agenda" | "changes";
export const kindOf = (data: Data): Kind =>
  data.view === "agenda" ? "agenda" : data.view === "changes" ? "changes" : data.view ? "mail"
    : "events" in data || "configured" in data ? "agenda"
    : "sets" in data || "changes" in data || "pending_id" in data || "state" in data || "change_id" in data ? "changes"
      : "mail";
const assembled = new WeakMap<Data, Promise<Data>>();
const latest = new WeakMap<HTMLElement, object>();
/** Invalidate any in-flight async render targeting `root` so it cannot overwrite newer content. */
export const cancelRender = (root: HTMLElement) => { latest.delete(root); };
function assemble(bridge: Bridge, data: Data): Promise<Data> {
  const cached = assembled.get(data);
  if (cached) return cached;
  const pending = whole(bridge, data).catch((error) => {
    if (assembled.get(data) === pending) assembled.delete(data);
    throw error;
  });
  assembled.set(data, pending);
  return pending;
}
/** Render one tool result; a result that arrived in parts (`fragment`, `row`, `rows`) is made whole first. */
export function renderCard(
  root: HTMLElement,
  data: Data,
  bridge: Bridge,
  onNavigate?: (next: Data, opts?: NavOptions) => void,
  opts?: NavOptions,
): Promise<void> {
  const show = (next: Data, navOpts?: NavOptions) => {
    if (onNavigate) onNavigate(next, navOpts);
    else void renderCard(root, next, bridge, undefined, navOpts);
  };
  const switchTo = async (target: "decisions" | "agenda", fromView: View) => {
    fromView.sayInline(fromView.t("Loading…"));
    if (target === "agenda" && !fromView.stale)
      void bridge.updateModelContext({ content: text(JSON.stringify({ selected_mail: [] })) }).catch(() => {});
    const next = await fromView.call(target === "agenda" ? "agenda" : "status", {});
    const label = target === "agenda" ? fromView.t("Agenda") : fromView.t("Decisions");
    show(next, { focusKey: target === "agenda" ? "nav:agenda" : "nav:decisions" });
    if (!next.tool_error) fromView.sayInline(label);
  };
  const nav: Navigator = {
    show,
    switchTo,
    chrome(v, active, decisionsCount) {
      const bar = v.add(v.root, "nav", "", "nav");
      bar.setAttribute("aria-label", v.t("Views"));
      for (const [target, label] of [["decisions", v.t("Decisions")], ["agenda", v.t("Agenda")]] as const) {
        const on = active === target;
        const button = v.button(bar, label, async () => { if (!on) await switchTo(target, v); }, on ? "on" : "", `nav:${target}`);
        if (on) button.setAttribute("aria-current", "page");
        if (target === "decisions" && decisionsCount && decisionsCount > 0)
          button.append(el("span", String(decisionsCount), "count"));
      }
    },
  };
  const token = {};
  latest.set(root, token);
  const draw = (view: Data) => {
    if (latest.get(root) !== token) return;
    ({ mail, agenda, changes })[kindOf(view)](root, view, bridge, nav, opts);
  };
  if (data.view === "fragment" || data.view === "row" || data.view === "rows") return assemble(bridge, data).then(draw);
  try { draw(data); return Promise.resolve(); } catch (error) { return Promise.reject(error); }
}
