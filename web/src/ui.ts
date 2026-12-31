import { translator, type Key, type T } from "./i18n";
import type { ItemState } from "./wire";
export type Data = Record<string, any>;
export interface Bridge {
  callServerTool(p: { name: string; arguments: Data }): Promise<any>;
  updateModelContext(p: { content: { type: "text"; text: string }[] }): Promise<any>;
  sendMessage(p: { role: "user"; content: { type: "text"; text: string }[] }): Promise<any>;
  getHostContext(): any;
  requestDisplayMode(p: { mode: "inline" | "fullscreen" }): Promise<any>;
}
export interface NavOptions {
  focusKey?: string;
  status?: string;
  back?: () => void;
  asList?: boolean;
}
/** The three fullscreen top-level surfaces, each one tool call away. */
export type Tab = "decisions" | "agenda" | "activity";
export interface Navigator {
  /** Render a new payload through the central router (updating current + BroadcastChannel when mounted). */
  show(data: Data, opts?: NavOptions): void;
  /** Switch top-level fullscreen surface, fetching fresh data. */
  switchTo(target: Tab, from: View): Promise<void>;
  /** Render the shared top-level <nav> inside a fullscreen top-level View. */
  chrome(v: View, active: Tab, decisionsCount?: number): void;
}
/** A list on the wire is a page `{items, next}`; `next` is a ready-to-use call `{tool, args}`. */
export const items = <T = Data>(page: T[] | { items?: T[] } | null | undefined): T[] => [...(Array.isArray(page) ? page : page?.items ?? [])];
/** Something the person should read as-is (already translated). Anything else thrown is a transport failure. */
export class Notice extends Error {}
const bytes = (s: string) => new TextEncoder().encode(s).length;
/**
 * The one continuation rule. A `fragment` is part of a text that did not fit: follow `next` until all `total` bytes
 * have arrived, then the text is either a whole view (JSON) or plain text such as a mail body. A `row` is one list
 * item delivered after its page; a `rows` is several, packed by the server up to its item budget. Anything else is
 * already whole. `next` left on the result continues the list.
 */
export async function whole(bridge: Bridge, data: Data): Promise<Data> {
  if (data.view === "row") return { ...data.value, card_tokens: data.card_tokens, list_next: data.next };
  // Several packed rows become a list of their own: a mail list when rendered directly, the rows when appended.
  if (data.view === "rows") return { ...data, items: data.values ?? [], card_tokens: data.card_tokens, list_next: data.next };
  if (data.view !== "fragment") return data;
  let text = data.value ?? "", page = data, guard = 0;
  while (page.next && (page.total === undefined || bytes(text) < page.total)) {
    if (++guard > 400) throw Error("Continuation does not end");
    page = toolData(await bridge.callServerTool({ name: page.next.tool, arguments: page.next.args }));
    if (page.view !== "fragment") throw Error("Continuation changed shape");
    text += page.value ?? "";
  }
  const after = page.total !== undefined && bytes(text) >= page.total ? page.next : undefined;
  try {
    const view = JSON.parse(text);
    if (view && typeof view === "object" && !Array.isArray(view))
      return { ...view, card_tokens: data.card_tokens ?? page.card_tokens, tool_error: data.tool_error, list_next: after };
  } catch { /* plain text */ }
  return { view: "text", value: text, list_next: after };
}
/** The next items of one paged list: follow its `next` call and take what came back for that list. */
export async function more(bridge: Bridge, next: Data, field?: string | readonly string[]): Promise<{ rows: Data[]; next?: Data }> {
  const r = await whole(bridge, toolData(await bridge.callServerTool({ name: next.tool, arguments: next.args })));
  if (r.tool_error && !r.view) throw new Notice(typeof r.tool_error === "string" ? r.tool_error : "");
  // Several rows packed on one continuation page: all of them belong to the list the call continued.
  if (r.view === "rows") return { rows: Array.isArray(r.values) ? [...r.values] : items(r), next: r.list_next };
  const part = field ? (typeof field === "string" ? [field] : field).reduce((value, key) => value?.[key], r) : r;
  if (Array.isArray(part) || Array.isArray(part?.items))
    return { rows: items(part), next: (Array.isArray(part) ? undefined : part.next) ?? r.list_next };
  return { rows: [r], next: r.list_next };
}
export function el<K extends keyof HTMLElementTagNameMap>(tag: K, text = "", cls = "") {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  if (cls) node.className = cls;
  return node;
}
export function disableControl(control: HTMLButtonElement | HTMLInputElement | HTMLTextAreaElement) {
  control.disabled = true;
  control.setAttribute("aria-disabled", "true");
  control.tabIndex = -1;
}
export const text = (s: string) => [{ type: "text" as const, text: s }];
/** A tool result as the views use it: the typed outcome, the card-only tokens, and the server's own error text. */
export function toolData(result: Data): Data {
  const data = result?.structuredContent;
  if (!data || typeof data !== "object" || Array.isArray(data)) throw Error("Missing tool outcome");
  const said = (result.content ?? []).filter((c: Data) => c.type === "text").map((c: Data) => c.text).join("\n");
  return { ...data, card_tokens: result._meta?.card_tokens, tool_error: result.isError ? said || true : undefined };
}
// Every typed state the server reports, mapped once to a label and a tone.
type StateLabel = [Key, "ok" | "wait" | "warn" | "off"];
const states = {
  done: ["done", "ok"], refused: ["not done", "off"], skipped: ["skipped", "off"], uncertain: ["uncertain", "warn"],
  executed: ["done", "ok"], confirmed: ["sent", "ok"], saved: ["saved", "ok"], applied: ["done", "ok"],
  pending: ["waiting for you", "wait"], intent: ["in progress", "wait"],
  sending: ["uncertain", "warn"], saving: ["uncertain", "warn"], deleting: ["uncertain", "warn"],
  unverified: ["uncertain", "warn"],
  rejected: ["not done", "off"], discarded: ["discarded", "off"], deleted: ["discarded", "off"],
  expired: ["expired", "off"], undone: ["undone", "off"],
} satisfies Record<ItemState | "applied" | "undone", StateLabel>;
const stateLabel = (state: string): StateLabel =>
  Object.hasOwn(states, state) ? states[state as keyof typeof states] : states.uncertain;
export const uncertain = (state: string) => stateLabel(state)[1] === "warn";

/** Why an event candidate waits for review, in words; the code itself is never shown. */
const REVIEWS: Record<string, Key> = {
  unconfirmed: "Event not confirmed", attendees: "Event with attendees", reschedule: "Rescheduled event",
  cancellation: "Cancelled event", invalid_time: "Event time missing or invalid",
};
export const reviewLabel = (reason: string, t: T): string => t(Object.hasOwn(REVIEWS, reason) ? REVIEWS[reason] : "Event to review");
/** The request that settles an event candidate in the conversation. */
export const reviewRequest = (t: T, title: string, start: string, subject: string, sender: string): string =>
  t("Review the event “{0}” at {1} from the mail “{2}” ({3}): create it, update the calendar, or tell me it is not ready.", title, start, subject, sender);
export const pendingContext = (t: T, p: Data, index: number, total: number, expiry = "") => {
  if (p.subject) return p.subject;
  const base = t("Waiting for your confirmation");
  const extra = [total > 1 ? t("{0} of {1}", index + 1, total) : "", expiry].filter(Boolean).join(" · ");
  return extra ? `${base} · ${extra}` : base;
};

const stickyObservers = new WeakMap<HTMLElement, ResizeObserver>();
const stickyBars = new WeakMap<HTMLElement, HTMLElement>();
const stickyHeights = new WeakMap<HTMLElement, number>();
const stickyRoots = new Set<HTMLElement>();

function syncStickyHeight(doc: Document, keep?: HTMLElement) {
  let max = 0;
  for (const r of stickyRoots) {
    if (r !== keep && (!r.isConnected || r.ownerDocument !== doc)) {
      stickyObservers.get(r)?.disconnect();
      stickyObservers.delete(r);
      stickyBars.delete(r);
      stickyHeights.delete(r);
      stickyRoots.delete(r);
      continue;
    }
    max = Math.max(max, stickyHeights.get(r) ?? 0);
  }
  const next = `${Math.ceil(max)}px`;
  const style = doc.documentElement.style;
  if (style.getPropertyValue("--sticky-h") !== next) style.setProperty("--sticky-h", next);
}

function clearSticky(root: HTMLElement) {
  if (!stickyRoots.has(root)) return;
  stickyObservers.get(root)?.disconnect();
  stickyObservers.delete(root);
  stickyBars.delete(root);
  stickyHeights.delete(root);
  stickyRoots.delete(root);
  syncStickyHeight(root.ownerDocument);
}

function observeSticky(root: HTMLElement, bar: HTMLElement) {
  stickyObservers.get(root)?.disconnect();
  stickyObservers.delete(root);
  stickyBars.set(root, bar);
  stickyRoots.add(root);
  const update = (entry?: ResizeObserverEntry) => {
    if (stickyBars.get(root) !== bar) return;
    const box = entry?.borderBoxSize;
    const size = Array.isArray(box) ? box[0]?.blockSize : (box as ResizeObserverSize | undefined)?.blockSize;
    stickyHeights.set(root, Math.ceil(size ?? bar.offsetHeight ?? 0));
    syncStickyHeight(root.ownerDocument, root);
  };
  if (typeof ResizeObserver !== "undefined") {
    const ro = new ResizeObserver((entries) => update(entries[0]));
    ro.observe(bar, { box: "border-box" });
    stickyObservers.set(root, ro);
  } else {
    queueMicrotask(() => update());
  }
}

/** Write to the document's pre-mounted live regions, clearing the inactive ones. */
export function announce(message = "", warn = false, inline = false): boolean {
  const status = document.getElementById("status");
  const alert = document.getElementById("alert");
  const live = document.getElementById("live");
  if (inline && !warn) {
    if (!live) return false;
    if (status) status.textContent = "";
    if (alert) alert.textContent = "";
    if (message && live.textContent === message) live.textContent = "";
    live.textContent = message;
    return true;
  }
  if (!status || !alert) return false;
  status.textContent = warn ? "" : message;
  alert.textContent = warn ? message : "";
  if (live) live.textContent = "";
  return true;
}

const heldFocus = new WeakMap<HTMLElement, string | undefined>();

/** Keep keyboard focus anchored on `root` and remember the focused control's key across a skeleton redraw. */
export function holdFocus(root: HTMLElement) {
  const active = document.activeElement as HTMLElement | null;
  // Focus left #app: there is no control to return to, so forget the key held before this redraw.
  if (!active || !root.contains(active)) return clearHeldFocus(root);
  if (active !== root) heldFocus.set(root, active.dataset.focusKey);
  root.tabIndex = -1;
  root.focus({ preventScroll: true });
}

/** Forget any held focus key when loading ends without rendering a View. */
export function clearHeldFocus(root: HTMLElement) {
  heldFocus.delete(root);
}

/** One view of one tool result: where it renders, how it talks to the host, and the only way it shows messages. */
export class View {
  t: T;
  locale: string;
  /** Room to work: full screen or side panel, or the person opened the card in place on a host without them. */
  full: boolean;
  /** An older card than another one of the same kind: a record, not a control. */
  get stale() { return this.root.closest("[data-stale]") !== null; }
  private busy = false;
  private readonly hadFocus: boolean;
  private readonly focusTarget?: string;
  private readonly explicitFocus: boolean;
  private restored = false;
  constructor(public root: HTMLElement, public bridge: Bridge, public data: Data, focusTarget?: string, status?: string) {
    const active = document.activeElement as HTMLElement | null;
    const held = heldFocus.get(root);
    heldFocus.delete(root);
    this.hadFocus = !!active && root.contains(active);
    this.explicitFocus = focusTarget !== undefined;
    this.focusTarget = focusTarget ?? (this.hadFocus ? active?.dataset.focusKey ?? held : undefined);
    const host = bridge.getHostContext() ?? {};
    this.locale = host.locale ?? "en";
    this.t = translator(this.locale);
    this.full = host.displayMode === "fullscreen" || root.dataset.open === "1";
    clearSticky(root);
    root.replaceChildren();
    root.classList.toggle("full", this.full);
    if (data.tool_error) this.say(typeof data.tool_error === "string" ? data.tool_error : this.failed(), true);
    else if (!this.stale && (root.tagName !== "SECTION" || status)) this.say(status ?? "");
  }
  /** Tag an interactive control or fallback heading with a stable focus key across redraws. */
  focusKey<E extends HTMLElement>(node: E, key: string): E {
    node.dataset.focusKey = key;
    return node;
  }
  /** Restore keyboard focus inside this view's root if focus was owned before the redraw. */
  restoreFocus(fallbackTarget?: string) {
    if (this.restored || !this.hadFocus || this.stale) return;
    this.restored = true;
    const preserved = !this.explicitFocus && this.focusTarget ? this.findFocus(this.focusTarget) : undefined;
    const explicit = this.explicitFocus && this.focusTarget ? this.findFocus(this.focusTarget) : undefined;
    const target =
      preserved ||
      explicit ||
      (fallbackTarget && fallbackTarget !== this.focusTarget ? this.findFocus(fallbackTarget) : undefined) ||
      this.root.querySelector<HTMLElement>('h1[tabindex="-1"], h2[tabindex="-1"]') ||
      this.root.querySelector<HTMLElement>("button:not(:disabled), input:not(:disabled), textarea:not(:disabled)");
    if (preserved && target === preserved) target.focus({ preventScroll: true });
    else target?.focus();
  }
  private findFocus(key: string): HTMLElement | undefined {
    for (const node of this.root.querySelectorAll<HTMLElement>("[data-focus-key]")) {
      if (node.dataset.focusKey === key && !(node as HTMLButtonElement).disabled) return node;
    }
    return undefined;
  }
  failed() {
    return this.t("The request did not go through. Try again; if it keeps failing, ask in the conversation.");
  }
  /** The card's single message line; each call replaces the last, whichever redraw of the view makes it. */
  say(message = "", warn = false) {
    const scope = this.root.closest<HTMLElement>(".preview-card");
    if (!scope && announce(message, warn)) return;
    const host = scope ?? this.root;
    const live = host.querySelector<HTMLElement>(":scope > .sr-only[role='status']");
    if (live) live.textContent = "";
    let line = host.querySelector<HTMLElement>(":scope > .notice");
    if (!line) {
      if (!message) return;
      line = el("p", "", "notice");
      host.prepend(line);
    }
    line.setAttribute("role", warn ? "alert" : "status");
    line.setAttribute("aria-live", warn ? "assertive" : "polite");
    line.setAttribute("aria-atomic", "true");
    line.textContent = message;
    line.className = warn ? "notice warning" : "notice";
  }
  /** Announce an outcome already visible inside `<main>` through the SR-only polite live region. */
  sayInline(message = "") {
    if (this.stale) return;
    const scope = this.root.closest<HTMLElement>(".preview-card");
    if (!scope && announce(message, false, true)) return;
    const host = scope ?? this.root;
    const notice = host.querySelector<HTMLElement>(":scope > .notice");
    if (notice) notice.textContent = "";
    let line = host.querySelector<HTMLElement>(":scope > .sr-only[role='status']");
    if (!line) {
      if (!message) return;
      line = el("p", "", "sr-only");
      line.setAttribute("role", "status");
      line.setAttribute("aria-live", "polite");
      line.setAttribute("aria-atomic", "true");
      host.prepend(line);
    }
    if (message && line.textContent === message) line.textContent = "";
    line.textContent = message;
  }
  add<K extends keyof HTMLElementTagNameMap>(parent: HTMLElement, tag: K, textContent = "", cls = "") {
    const node = el(tag, textContent, cls);
    parent.append(node);
    return node;
  }
  heading(textContent: string, detail = "", focusKey?: string) {
    const h = this.add(this.root, this.root.tagName === "SECTION" ? "h2" : "h1", textContent);
    h.tabIndex = -1;
    if (focusKey) this.focusKey(h, focusKey);
    if (detail) h.append(el("span", detail, "count"));
    return h;
  }
  state(parent: HTMLElement, state: string) {
    const [label, tone] = stateLabel(state);
    return this.add(parent, "span", this.t(label), `state ${tone}`);
  }
  actions(parent: HTMLElement = this.root) {
    return this.add(parent, "div", "", "actions");
  }
  /** An action bar pinned to the viewport bottom whose rendered height is synced to `--sticky-h`. */
  stickyActions(parent: HTMLElement = this.root) {
    const bar = this.add(parent, "div", "", "actions sticky");
    observeSticky(this.root, bar);
    return bar;
  }
  /** A button that runs one request at a time for the whole card and reports the outcome in the message line. */
  button(parent: HTMLElement, label: string, work: () => Promise<void> | void, cls = "", focusKey?: string, ariaLabel?: string) {
    const button = this.add(parent, "button", label, cls);
    button.type = "button";
    if (ariaLabel) button.setAttribute("aria-label", ariaLabel);
    if (focusKey) this.focusKey(button, focusKey);
    if (this.stale) disableControl(button);
    button.onclick = async () => {
      if (this.busy || this.stale || button.disabled) return;
      this.busy = true;
      this.root.setAttribute("aria-busy", "true");
      this.say();
      try {
        await work();
      } catch (error) {
        this.say(error instanceof Notice ? error.message : this.failed(), true);
      } finally {
        this.busy = false;
        this.root.removeAttribute("aria-busy");
      }
    };
    return button;
  }
  /**
   * A tool call as the views use it: continuations already followed. A typed outcome comes back even when the server
   * marks the call as an error (a batch that did not finish still names what moved and how to undo it); the view
   * renders it, and `tool_error` carries the server's words. Only a failure with no outcome throws.
   */
  async call(name: string, args: Data): Promise<Data> {
    const data = await whole(this.bridge, toolData(await this.bridge.callServerTool({ name, arguments: args })));
    if (data.tool_error && !data.view) throw new Notice(typeof data.tool_error === "string" ? data.tool_error : this.failed());
    return data;
  }
  /** Say the server's error words for a typed outcome that is also an error, after the view has rendered it. */
  failure(data: Data) {
    if (data.tool_error && !data.incomplete) throw new Notice(typeof data.tool_error === "string" ? data.tool_error : this.failed());
  }
  /** A "More" button under a paged list: appends what the list's `next` call returns, then redraws. */
  more(parent: HTMLElement, page: Data | undefined, label: string, field: string | undefined, redraw: () => void, focusKey?: string) {
    if (!page?.next) return;
    this.button(parent, label, async () => {
      const r = await more(this.bridge, page.next, field);
      page.items = [...(page.items ?? []), ...r.rows];
      page.next = r.next;
      redraw();
    }, "more", focusKey);
  }
  /** The inline card's way into the working view. */
  expand(parent: HTMLElement, render: () => void, cls = "primary") {
    const host = this.bridge.getHostContext() ?? {};
    return this.button(parent, this.t("Open"), async () => {
      if (host.availableDisplayModes?.includes("fullscreen")) {
        const r = await this.bridge.requestDisplayMode({ mode: "fullscreen" });
        if (r?.mode === "fullscreen") return; // the host re-renders through its context change
      }
      this.root.dataset.open = "1";
      render();
    }, cls);
  }
  when(value: string | number, withTime = true) {
    const d = new Date(typeof value === "number" ? value * 1000 : value);
    if (Number.isNaN(+d)) return String(value);
    const now = new Date(), same = d.toDateString() === now.toDateString();
    const dateOnly = typeof value === "string" && value.length <= 10;
    if (same && withTime && !dateOnly) return d.toLocaleTimeString(this.locale, { hour: "2-digit", minute: "2-digit", hour12: false });
    return d.toLocaleDateString(this.locale, {
      month: "short", day: "numeric", ...(d.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }),
    });
  }
}

const reported = new WeakMap<HTMLElement, string>();
/**
 * What the person is looking at, for the model: sent once per change, never from a card that is
 * a record now. `context` names views, identities and subjects only: a body, a token or anything
 * the person has not opened is never the model's to read from here.
 */
export function tellModel(v: View, context: Data): Promise<void> {
  const payload = JSON.stringify(context);
  if (v.stale || reported.get(v.root) === payload) return Promise.resolve();
  reported.set(v.root, payload);
  return v.bridge.updateModelContext({ content: text(payload) }).catch(() => {});
}

/**
 * Click-to-highlight for one item at a time inside a view: the highlight itself is the cue, with
 * no extra banner or button. Tapping an item marks it as the conversation's focus and calls
 * `onChange`; tapping it again clears focus. Taps on controls or text selections pass through.
 */
export class Focus {
  private id?: string;
  private value?: Data;
  private nodes = new Map<string, HTMLElement>();
  constructor(private onChange: (v: View, focused: Data | undefined) => void) {}
  get current(): Data | undefined { return this.value; }
  /** Reset the DOM map on each redraw while keeping the active highlight if it is still rendered. */
  begin() { this.nodes.clear(); }
  clear(v: View) {
    if (!this.id) return;
    this.apply(undefined, undefined);
    this.onChange(v, undefined);
  }
  bind(v: View, node: HTMLElement, id: string, value: Data) {
    if (v.stale) return;
    this.nodes.set(id, node);
    node.classList.add("selectable");
    const on = this.id === id;
    node.classList.toggle("selected", on);
    if (on) node.setAttribute("aria-current", "true");
    else node.removeAttribute("aria-current");
    node.onclick = (event) => {
      if (v.stale) return;
      if ((event.target as HTMLElement | null)?.closest("button,input,label,a,textarea")) return;
      if (typeof window !== "undefined" && window.getSelection?.()?.toString()) return;
      if (this.id === id) this.apply(undefined, undefined);
      else this.apply(id, value);
      this.onChange(v, this.value);
    };
  }
  private apply(id: string | undefined, value: Data | undefined) {
    if (this.id) {
      const prev = this.nodes.get(this.id);
      prev?.classList.remove("selected");
      prev?.removeAttribute("aria-current");
    }
    this.id = id;
    this.value = value;
    if (id) {
      const next = this.nodes.get(id);
      next?.classList.add("selected");
      next?.setAttribute("aria-current", "true");
    }
  }
}
