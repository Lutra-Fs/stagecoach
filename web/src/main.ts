import { App } from "./bridge";
import { renderCard, kindOf } from "./render";
import { theme } from "./theme";
import { el, toolData, type Data } from "./ui";
import { translator } from "./i18n";
export function disableStaleControls(root: HTMLElement) {
  if (root.dataset.stale !== "1") return;
  for (const control of root.querySelectorAll<HTMLButtonElement | HTMLInputElement | HTMLTextAreaElement>("button, input, textarea")) {
    control.disabled = true;
    control.setAttribute("aria-disabled", "true");
    control.tabIndex = -1;
  }
}
export function mount(
  root: HTMLElement,
  app: App = new App({ name: "Stagecoach", version: "2.0.0" }, { availableDisplayModes: ["inline", "fullscreen"] }),
) {
  let current: Data | undefined;
  const t = () => translator(app.getHostContext()?.locale);
  const say = (message: string) => root.replaceChildren(el("p", message, "notice warning"));
  const skeleton = () => {
    root.replaceChildren(...[0, 1, 2].map(() => el("div", "", "skeleton")));
    root.setAttribute("aria-busy", "true");
  };
  const render = () => {
    if (!current) return;
    renderCard(root, current, app).then(
      () => {
        root.removeAttribute("aria-busy");
        disableStaleControls(root);
      },
      () => say(t()("The request did not go through. Try again; if it keeps failing, ask in the conversation.")),
    );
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
        const active = document.activeElement;
        const notice = el("p", t()("A newer version of this card is further down. This one is read-only."), "notice");
        notice.setAttribute("role", "status");
        notice.tabIndex = -1;
        root.dataset.stale = "1";
        root.before(notice);
        disableStaleControls(root);
        if (active && root.contains(active)) {
          (active as HTMLElement).blur?.();
          notice.focus();
        }
      } else if (peer.seq < seq && peer.hello) channel!.postMessage({ id, seq });
    };
    channel.postMessage({ id, seq, hello: true });
  }
  app.ontoolinput = skeleton;
  app.ontoolresult = (result) => {
    try {
      current = toolData(result);
      compete(current);
      render();
    } catch {
      say(t()("The request did not go through. Try again; if it keeps failing, ask in the conversation."));
    }
  };
  app.onhostcontextchanged = () => {
    theme(app.getHostContext());
    render(); // display mode, size and language decide the layout
  };
  app.ontoolcancelled = () => say(t()("Request cancelled."));
  theme();
  skeleton();
  void app.connect().then(
    () => { theme(app.getHostContext()); render(); },
    () => say(t()("Could not connect to the host. Reopen this card.")),
  );
  return { app, close: () => channel?.close() };
}
if (typeof document !== "undefined") {
  const root = document.getElementById("app");
  if (root) mount(root);
}
