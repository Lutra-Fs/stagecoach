import { App } from "./bridge";
import { renderCard, kindOf } from "./render";
import { theme } from "./theme";
import { el, toolData, type Data } from "./ui";
import { translator } from "./i18n";
export const layoutKey = (context?: Data | null) => {
  const host = context ?? {};
  const modes = Array.isArray(host.availableDisplayModes) ? [...host.availableDisplayModes].sort() : [];
  return JSON.stringify([host.locale ?? "", host.displayMode ?? "", modes]);
};
export function mount(root: HTMLElement, app: App) {
  let current: Data | undefined;
  let renderedKey: string | undefined;
  const t = () => translator(app.getHostContext()?.locale);
  const say = (message: string) => root.replaceChildren(el("p", message, "notice warning"));
  const skeleton = () => {
    root.replaceChildren(...[0, 1, 2].map(() => el("div", "", "skeleton")));
    root.setAttribute("aria-busy", "true");
  };
  const render = () => {
    if (!current) return;
    const payload = current;
    renderedKey = layoutKey(app.getHostContext());
    renderCard(root, payload, app, () => current === payload).then(
      () => { if (current === payload) root.removeAttribute("aria-busy"); },
      () => { if (current === payload) say(t()("The request did not go through. Try again; if it keeps failing, ask in the conversation.")); },
    );
  };
  const syncHost = () => {
    const host = app.getHostContext();
    theme(host);
    if (current && layoutKey(host) !== renderedKey) render();
  };
  // An older card of the same kind is a record, not a control. The server stamps results with `seq`; cards that share
  // an origin compare it. Where they do not, every card stays live, which is safe: the server checks each write.
  const id = Math.random().toString(36).slice(2);
  let channel: BroadcastChannel | undefined, seq: number | undefined;
  function compete(data: Data) {
    if (typeof data.seq !== "number" || typeof BroadcastChannel === "undefined") return;
    seq = data.seq;
    channel?.close();
    channel = new BroadcastChannel(`stagecoach-${kindOf(data)}`);
    channel.onmessage = ({ data: peer }) => {
      if (!peer || peer.id === id || typeof peer.seq !== "number" || seq === undefined) return;
      if (peer.seq > seq && !root.dataset.stale) {
        root.dataset.stale = "1";
        root.before(el("p", t()("A newer version of this card is further down. This one is read-only."), "notice"));
      } else if (peer.seq < seq && peer.hello) channel!.postMessage({ id, seq });
    };
    channel.postMessage({ id, seq, hello: true });
  }
  app.ontoolinput = () => { current = undefined; renderedKey = undefined; skeleton(); };
  app.ontoolresult = (result) => {
    try {
      current = toolData(result);
      compete(current);
      render();
    } catch {
      current = undefined;
      renderedKey = undefined;
      say(t()("The request did not go through. Try again; if it keeps failing, ask in the conversation."));
    }
  };
  app.onhostcontextchanged = syncHost;
  app.ontoolcancelled = () => { current = undefined; renderedKey = undefined; say(t()("Request cancelled.")); };
  theme();
  skeleton();
  void app.connect().then(
    syncHost,
    () => say(t()("Could not connect to the host. Reopen this card.")),
  );
  return { close: () => { channel?.close(); app.close(); } };
}
const root = typeof document !== "undefined" ? document.getElementById("app") : null;
if (root) mount(root, new App({ name: "Stagecoach", version: "2.0.0" }, { availableDisplayModes: ["inline", "fullscreen"] }));
