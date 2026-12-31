import { App } from "./bridge";
import { renderCard, cancelRender, kindOf } from "./render";
import { theme } from "./theme";
import { announce, clearHeldFocus, el, holdFocus, toolData, disableControl, type Data, type NavOptions } from "./ui";
import { translator } from "./i18n";
export function disableStaleControls(root: HTMLElement) {
  if (root.dataset.stale !== "1") return;
  for (const control of root.querySelectorAll<HTMLButtonElement | HTMLInputElement | HTMLTextAreaElement>("button, input, textarea"))
    disableControl(control);
}
/** Only these host context fields affect the DOM; theme, variables, insets and dimensions apply in place. */
export const hostKey = (context?: Data): string =>
  JSON.stringify([
    context?.locale ?? "en",
    context?.displayMode ?? "inline",
    Array.isArray(context?.availableDisplayModes) ? [...context.availableDisplayModes].sort() : [],
  ]);
export function mount(
  root: HTMLElement,
  app: App = new App({ name: "Stagecoach", version: "2.0.0" }, { availableDisplayModes: ["inline", "fullscreen"] }),
) {
  let current: Data | undefined, renderedKey: string | undefined;
  let currentRoute: Pick<NavOptions, "back" | "asList"> | undefined;
  const t = () => translator(app.getHostContext()?.locale);
  const say = (message: string, warn = true) => {
    clearHeldFocus(root);
    root.replaceChildren();
    root.removeAttribute("aria-busy");
    if (!announce(message, warn)) root.replaceChildren(el("p", message, warn ? "notice warning" : "notice"));
  };
  const skeleton = () => {
    holdFocus(root);
    // The skeleton is the visible cue; "Loading…" only needs to reach screen readers, without a visible notice above it.
    if (!announce(t()("Loading…"), false, true)) announce(t()("Loading…"), false);
    root.replaceChildren(...[0, 1, 2].map(() => el("div", "", "skeleton")));
    root.setAttribute("aria-busy", "true");
  };
  const onNavigate = (next: Data, navOpts?: NavOptions) => {
    current = next;
    currentRoute = navOpts ? { back: navOpts.back, asList: navOpts.asList } : undefined;
    compete(current);
    render(navOpts);
  };
  const render = (routeOpts?: NavOptions) => {
    if (!current) return;
    const data = current;
    renderedKey = hostKey(app.getHostContext());
    renderCard(root, data, app, onNavigate, routeOpts).then(
      () => {
        if (current === data) {
          root.removeAttribute("aria-busy");
          disableStaleControls(root);
        }
      },
      () => { if (current === data) say(t()("The request did not go through. Try again; if it keeps failing, ask in the conversation.")); },
    );
  };
  const maybeRender = () => {
    if (current && hostKey(app.getHostContext()) !== renderedKey) render(currentRoute);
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
        const msg = t()("A newer version of this card is further down. This one is read-only.");
        let notice: HTMLElement | null;
        if (announce(msg, false)) {
          notice = document.getElementById("status");
        } else {
          notice = el("p", msg, "notice");
          notice.setAttribute("role", "status");
          root.before(notice);
        }
        root.dataset.stale = "1";
        disableStaleControls(root);
        if (notice) {
          notice.tabIndex = -1;
          if (active && root.contains(active)) notice.focus();
        }
      } else if (peer.seq < seq && peer.hello) channel!.postMessage({ id, seq });
    };
    channel.postMessage({ id, seq, hello: true });
  }
  const reset = () => {
    current = undefined;
    currentRoute = undefined;
    renderedKey = undefined;
    cancelRender(root);
  };
  const close = app.close.bind(app);
  app.close = () => {
    channel?.close();
    channel = undefined;
    close();
  };
  app.ontoolinput = () => {
    reset();
    skeleton();
  };
  app.ontoolresult = (result) => {
    try {
      current = toolData(result);
      currentRoute = undefined;
      compete(current);
      render();
    } catch {
      reset();
      say(t()("The request did not go through. Try again; if it keeps failing, ask in the conversation."));
    }
  };
  app.onhostcontextchanged = () => {
    theme(app.getHostContext());
    maybeRender(); // only display mode, available modes and language decide the DOM
  };
  app.ontoolcancelled = () => {
    reset();
    say(t()("Request cancelled."), false);
  };
  theme();
  skeleton();
  void app.connect().then(
    () => { theme(app.getHostContext()); maybeRender(); },
    () => { reset(); say(t()("Could not connect to the host. Reopen this card.")); },
  );
  return app;
}
if (typeof document !== "undefined") {
  const root = document.getElementById("app");
  if (root) mount(root);
}
