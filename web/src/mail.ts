import { View, Notice, Focus, text, items, more, tellModel, disableControl, reviewLabel, reviewRequest, pendingContext, type Data, type Bridge, type Navigator, type NavOptions } from "./ui";
import { questionText, answerLabels, offered, type Key, type T } from "./i18n";

interface Group {
  field: string;
  label?: Key;
  /** True for the groups that ask something of the person: they make up the triage deck. */
  decision: boolean;
  rows: Data[];
  next?: Data;
  count?: number;
}
/** Status groups in the order a person meets them; the four that ask something come first. */
const GROUPS: [field: string, label: Key, decision: boolean][] = [
  ["todos", "to-do", true], ["event_reviews", "Events to review", true],
  ["unsure", "unsure", true], ["unjudgeable", "can't be judged", true],
  ["waiting", "waiting", false], ["pending_classification", "Not sorted yet", false],
];
/** What waits for the person, counted in one calm line; the odd one out has its own words. */
const DECISIONS: [name: string, many: Key, one?: Key][] = [
  ["todos", "{0} to-dos", "1 to-do"],
  ["event_reviews", "{0} events to review", "1 event to review"],
  ["unsure", "{0} unsure mails", "1 unsure mail"],
  ["unjudgeable", "{0} unjudgeable mails", "1 unjudgeable mail"],
  ["pending_confirmations", "{0} waiting for your confirmation"],
  ["open_questions", "{0} open questions"],
];
interface Suggestion { action: "archive" | "trash" | "move" | "todo"; folder?: string | null; reason?: string | null }
interface Review { title: string; start: string; end?: string | null; reason: string; more?: number }
/** A suggestion the card can act on: a to-do only where the server says mail can become one. */
const actionable = (row: Data, data: Data): Suggestion | undefined =>
  row.suggestion && (row.suggestion.action !== "todo" || data.todo_available) ? row.suggestion : undefined;
/** A suggestion as the call that carries it out and the words on its button. */
const suggested = (s: Suggestion, t: T): { label: string; args: (e: Data) => Data } => {
  switch (s.action) {
    case "trash": return { label: t("Trash"), args: (e) => ({ action: "trash", keys: [e.key], folder: e.folder }) };
    case "move": return { label: t("Move to {0}", String(s.folder ?? "")), args: (e) => ({ action: "move", keys: [e.key], folder: e.folder, to: s.folder }) };
    case "todo": return { label: t("Add to to-dos"), args: (e) => ({ action: "todo", key: e.key, folder: e.folder }) };
    default: return { label: t("Archive"), args: (e) => ({ action: "archive", keys: [e.key], folder: e.folder }) };
  }
};
const unfinished = (t: T) => t("Some of this did not finish. Check the changes before trying again.");
let chipGroupId = 0;

/** Renders folder move chips inside a labeled `role="group"` container. */
function folderChips(
  v: View,
  parent: HTMLElement,
  folders: readonly string[],
  onMove: (folder: string) => Promise<void> | void,
  labelledBy?: string,
  id?: string,
): HTMLButtonElement[] {
  const group = v.add(parent, "div", "", "chips");
  group.setAttribute("role", "group");
  if (id) group.id = id;
  if (labelledBy) group.setAttribute("aria-labelledby", labelledBy);
  else group.setAttribute("aria-label", v.t("Move to"));
  return folders.map((f) => v.button(group, f, () => onMove(f), "chip", undefined, v.t("Move to {0}", f)));
}

/**
 * Mail that needs the person (status), a search result, or one opened mail (read).
 * Full screen, a status is a triage deck: one mail at a time on its own card, what its verdict
 * recommends as the way forward, and a list for whoever wants the whole picture; the open
 * matter questions are answered where they stand. `onBack` is where an opened mail returns to
 * (the agenda it was opened from); acting on it keeps that way back. `asList` opens on the whole
 * list instead of the deck, for whoever chose it.
 */
export function mail(root: HTMLElement, data: Data, bridge: Bridge, nav: Navigator, opts?: NavOptions) {
  const onBack = opts?.back, initialFocus = opts?.focusKey, initialStatus = opts?.status;
  const status = !!data.groups;
  const groups: Group[] = GROUPS.map(([field, label, decision]) => ({
    field, label, decision, rows: items(data.groups?.[field]),
    next: data.groups?.[field]?.next as Data | undefined, count: data.counts?.[field] as number | undefined,
  }));
  if (!status && data.items)
    groups.push({ field: "", decision: true, rows: items(data), next: data.next as Data | undefined });
  const deckGroups = () => groups.filter((g) => g.decision);
  /** The deck's queue: the mail that asks something, in group order, each newest first. */
  const queue = () => deckGroups().flatMap((g) => g.rows);
  const selected = new Set<string>();
  let reading: Data | undefined = data.untrusted_mail ? data : undefined;
  let lastOpenedKey: string | undefined;
  let moved: { text: string; set_id?: string; back?: Key } | undefined;
  /** What the last action took out of the deck, put back if that action is undone. */
  let removed: { group: Group; rows: Data[] }[] = [];
  /** The deck's position. */
  let at = 0;
  let mode: "deck" | "list" = opts?.asList ? "list" : "deck";
  /** The focused mail's body, once asked for. */
  let preview: Data | undefined;
  /** The folder drawer of the focused mail: open on request, closed again on the next mail. */
  let moveOpen = false, drawerFor: string | undefined;
  let context = Promise.resolve<unknown>(undefined);
  const focus = new Focus((v) => tell(v));
  const rows = () => groups.flatMap((g) => g.rows);
  const focused = (): Data | undefined => (mode === "deck" ? queue()[at] : undefined);
  const targets = (): Data[] =>
    reading ? [reading.untrusted_mail.headers] : focused() ? [focused()!] : rows().filter((r) => selected.has(r.key));
  /** The mail in front of the person: the one open, the one in focus, or the rows selected in the list. */
  const inView = (): Data[] =>
    reading ? [reading.untrusted_mail.headers]
    : status && mode === "deck" ? (focused() ? [focused()!] : [])
    : rows().filter((r) => selected.has(r.key));
  const tell = (v: View) => {
    // One request at a time, in order: a reply is asked for only once the model knows what it is about.
    const payload = {
      view: reading ? "reading" : status ? "decisions" : "search",
      ...(status && !reading ? { mode } : {}),
      selected_mail: inView().map((e) => ({ id: e.key, folder: e.folder, subject: e.subject })),
      ...(focus.current ? { focused: focus.current } : {}),
    };
    context = context.catch(() => {}).then(() => tellModel(v, payload));
    context.catch(() => {});
  };
  /** What waits for the person as breathable M3 tags, never a wall of middle dots. */
  const renderSummary = (v: View) => {
    const parts = DECISIONS.filter(([name]) => (data.decisions?.[name] ?? 0) > 0)
      .map(([name, many, one]) => v.t(data.decisions[name] === 1 && one ? one : many, data.decisions[name]));
    if (!parts.length) return;
    const bar = v.add(root, "div", "", "tags");
    for (const label of parts) v.add(bar, "span", label, "tag");
  };
  /** Take acted-on mail out of its group; the deck keeps it for the undo of that one action. */
  const drop = (gone: Set<string>) => {
    removed = [];
    for (const g of groups) {
      const keep = g.rows.filter((row) => !gone.has(row.key));
      if (keep.length !== g.rows.length) {
        removed.push({ group: g, rows: g.rows });
        g.rows = keep;
      }
    }
  };
  const restore = () => {
    for (const { group, rows: back } of removed) group.rows = back;
    removed = [];
  };
  /** Back from a confirmation or a receipt reached from here: a fresh status, so what was just confirmed is gone. */
  const backToDecisions = (v: View) => async () => nav.show(await v.call("status", {}), { asList: mode === "list" });

  const draw = (focusKey?: string, statusMsg?: string) => {
    focus.begin();
    const v = new View(root, bridge, data, focusKey, statusMsg);
    try {
      if (!v.full) return compact(v);
      const t = v.t;
      if (status && !reading) nav.chrome(v, "decisions", typeof data.needs_you === "number" ? data.needs_you : undefined);
      // What just happened sits above everything, out of the way: an offer, never a gate.
      if (moved) {
        const bar = v.actions();
        v.add(bar, "span", moved.text);
        v.button(bar, t("Undo"), async () => {
          const r = await v.call("act", { action: "undo", set_id: moved?.set_id });
          if (r.incomplete) throw new Notice(unfinished(t));
          const back = moved?.back;
          moved = undefined;
          if (back) { restore(); return draw(mode === "deck" && !reading ? "mail:primary" : undefined, t(back)); }
          // The list reloads from the server; the deck and an opened mail keep their place.
          // The deck's index is where the undone mail returns to: it had moved on to the next one.
          if (!status || mode === "deck" || reading) {
            restore();
            return draw(mode === "deck" && !reading ? "mail:primary" : undefined, t("Moved back"));
          }
          nav.show(await v.call("status", {}), { back: onBack, asList: mode === "list", status: t("Moved back") });
        }, "", "mail:undo");
      }
      if (reading) return open(v);
      if (!status) return void v.heading(t("Nothing needs you"));
      if (mode === "deck") return deck(v);
      list(v);
    } finally {
      v.restoreFocus();
    }
  };

  /** The outcome of one filing, in every mode: what moved leaves, what did not stays, and the set to undo. */
  const settled = (v: View, r: Data) => {
    const t = v.t;
    const done = items(r.changes).filter((c: Data) => c.state === "executed");
    const gone = new Set(done.map((c: Data) => c.key));
    drop(gone);
    gone.forEach((k) => selected.delete(k as string));
    if (done.length && reading && status) reading = undefined;
    // the server answers an unfinished batch with its typed outcome: what moved, what did not, and the set to undo
    const skipped = items(r.changes).length - done.length;
    moved = done.length
      ? { text: [t("{0} moved to {1}", done.length, done[0].to), skipped ? t("{0} skipped", skipped) : ""].filter(Boolean).join(" · "), set_id: done[0].set_id ?? r.set_id }
      : undefined;
    preview = undefined;
    draw(mode === "deck" && !reading ? (queue()[at] ? "mail:primary" : "mail:start-over") : moved ? "mail:undo" : undefined);
    // the deck and the list report what is in front of the person as they redraw
    if (r.incomplete || (!done.length && skipped))
      throw new Notice(r.incomplete ? unfinished(t) : t("{0} skipped", skipped));
    v.failure(r);
    if (moved) v.sayInline(moved.text);
  };
  const file = async (v: View, chosen: Data[], action: "archive" | "move" | "trash", to?: string) => {
    if (!chosen.length) return;
    const r = await v.call("act", { action, keys: chosen.map((e) => e.key), folder: chosen[0].folder, ...(to ? { to } : {}) });
    settled(v, r);
  };
  // Mail that needs doing later becomes a to-do in the configured list; undone like any other change.
  const later = async (v: View, e: Data) => {
    const t = v.t;
    const r = await v.call("act", { action: "todo", key: e.key, folder: e.folder });
    const c = items(r.calendar)[0] ?? {};
    if (r.incomplete || c.state !== "executed") throw new Notice(unfinished(t));
    if (mode === "deck" && !reading) drop(new Set([e.key as string]));
    moved = { text: t("Added to to-dos"), set_id: c.set_id ?? r.set_id, back: "Removed from to-dos" };
    draw(mode === "deck" && !reading ? (queue()[at] ? "mail:primary" : "mail:start-over") : "mail:undo");
    v.failure(r);
    v.sayInline(moved.text);
  };
  /** Do what the verdict recommends, for the one mail in front of the person. */
  const accept = async (v: View, item: Data, args: Data) =>
    args.action === "todo" ? later(v, item) : settled(v, await v.call("act", args));
  const reply = async (v: View, e: Data) => {
    const t = v.t;
    await context.catch(() => {});
    const r = await bridge.sendMessage({ role: "user", content: text(t("Draft a reply to “{0}” from {1}.", e.subject, e.from_name || e.from_addr)) });
    if (r?.isError) throw new Notice(t("The request was not accepted. Ask in the conversation instead."));
    v.say(t("Asked in the conversation: draft a reply."));
  };
  /** An event candidate is settled in the conversation: created, corrected, or dropped as the person says. */
  const converse = async (v: View, item: Data, review: Review) => {
    const t = v.t;
    await context.catch(() => {});
    const r = await bridge.sendMessage({ role: "user", content: text(reviewRequest(t, review.title, review.start, item.subject, item.from_name || item.from_addr)) });
    if (r?.isError) throw new Notice(t("The request was not accepted. Ask in the conversation instead."));
    v.say(t("Asked in the conversation: review the event."));
  };
  const show = async (v: View, item: Data) => {
    preview = await v.call("read", { key: item.key, folder: item.folder });
    if (!preview?.untrusted_mail) throw Error("Missing mail");
    draw();
  };
  /** A matter question is answered where it stands; the status reloads so the question is gone, and a receipt opens on its own with the way back. */
  const answer = async (v: View, q: Data, choice: string) => {
    const t = v.t;
    const result = await v.call("act", { action: "answer_matter", uid: q.uid, question_id: q.question.id, answer: choice });
    if (result.incomplete || result.memory_pending) return nav.show(result, { back: backToDecisions(v) });
    v.failure(result);
    nav.show(await v.call("status", {}), { asList: mode === "list", status: t("Answer recorded.") });
  };

  const compact = (v: View) => {
    const t = v.t;
    if (reading) {
      const m = reading.untrusted_mail;
      v.heading(m.headers.subject);
      const head = v.add(root, "div", "", "card-head");
      v.add(head, "span", m.headers.from_name || m.headers.from_addr, "meta");
      v.add(head, "span", v.when(m.headers.date), "date");
      v.add(root, "p", m.body_text, "clamp");
    } else {
      const all = queue(), need = typeof data.needs_you === "number" ? data.needs_you : all.length;
      // What needs the person, never the size of the Inbox.
      v.heading(need ? t("Needs you") : t("Nothing needs you"), need ? String(need) : "");
      renderSummary(v);
      if (moved) v.add(root, "p", moved.text, "meta"); // its undo is one Open away
      // One mail and what its verdict recommends: the whole decision in two buttons.
      const top = status ? all.find((r) => actionable(r, data)) : undefined;
      if (top) {
        const row = v.add(root, "article", "", "row"), main = v.add(row, "div", "", "grow");
        v.add(main, "span", top.subject, "subject");
        v.add(main, "p", top.from_name || top.from_addr, "meta");
        focus.bind(v, row, `mail:${top.key}`, { kind: "mail", id: top.key, folder: top.folder, subject: top.subject });
        const plan = suggested(top.suggestion, t);
        v.add(root, "p", t("Suggested: {0}", plan.label), "meta");
        const bar = v.actions();
        v.button(bar, plan.label, () => accept(v, top, plan.args(top)), "primary");
        return void v.expand(bar, draw, "tonal");
      } else {
        for (const r of all.slice(0, 4)) {
          const row = v.add(root, "article", "", "row");
          v.add(row, "span", r.subject, "subject");
          v.add(row, "span", r.from_name || r.from_addr, "meta");
          focus.bind(v, row, `mail:${r.key}`, { kind: "mail", id: r.key, folder: r.folder, subject: r.subject });
        }
        if (need > 4) v.add(root, "p", t("{0} more", need - Math.min(4, all.length)), "meta");
        if (!all.length && !need) return;
      }
    }
    v.expand(v.actions(), draw);
  };

  /** Prepared sends and event changes wait here; reviewing one opens it with the way back to a fresh status. */
  const renderPending = (v: View) => {
    const t = v.t, waiting = items(data.pending);
    for (const [i, p] of waiting.entries()) {
      const row = v.add(root, "article", "", "row"), main = v.add(row, "div", "", "grow");
      v.add(main, "span", t("Waiting for your confirmation"), "subject");
      const expiry = p.expires_at ? t("Expires in {0} min", Math.max(0, Math.ceil((p.expires_at * 1000 - Date.now()) / 60000))) : "";
      if (expiry) v.add(main, "p", expiry, "meta");
      v.button(row, t("Review"), async () => nav.show(await v.call("changes", { set_id: p.set_id, pending_id: p.pending_id }), { back: backToDecisions(v) }), "primary", undefined, t("{0}: {1}", t("Review"), pendingContext(t, p, i, waiting.length, expiry)));
      focus.bind(v, row, `pending:${p.pending_id}`, { kind: "pending", id: p.pending_id, set_id: p.set_id, ...(p.subject ? { subject: p.subject } : {}) });
    }
  };
  /** Open matter questions, each on its own card with the mail it is about and the answers it takes. */
  const renderQuestions = (v: View) => {
    const t = v.t, open = items<Data>(data.open_questions);
    if (!open.length) return;
    v.add(root, "h2", t("Open questions")).append(Object.assign(document.createElement("span"), { className: "count", textContent: String(data.decisions?.open_questions ?? open.length) }));
    for (const q of open) {
      const card = v.add(root, "article", "", "card");
      const head = v.add(card, "div", "", "card-head");
      if (q.title) v.add(head, "span", q.title, "subject");
      const m = q.mail;
      // Avoid repeating the matter title when the linked mail shares it: show sender alone, or subject when distinct.
      const linkLabel = m ? (m.subject && m.subject !== q.title ? m.subject : m.sender || m.subject || "") : "";
      if (m?.folder && linkLabel) {
        const openKey = `mail:question-mail:${q.uid}`;
        v.button(head, linkLabel, async () => {
          lastOpenedKey = openKey;
          reading = await v.call("read", { key: m.key, folder: m.folder });
          if (!reading?.untrusted_mail) { reading = undefined; throw Error("Missing mail"); }
          draw();
        }, "text", openKey);
      } else if (linkLabel) v.add(head, "span", linkLabel, "meta");
      if (q.next_step) v.add(card, "p", q.next_step, "sub");
      v.add(card, "p", questionText(q.question.text, t), "callout");
      const bar = v.actions(card);
      for (const choice of offered(q.question))
        v.button(bar, t(answerLabels[choice]), () => answer(v, q, choice), "tonal", `mail:answer:${q.uid}:${choice}`);
      focus.bind(v, card, `question:${q.uid}`, {
        kind: "question",
        id: q.uid,
        title: q.title,
        question_id: q.question.id,
        ...(m?.key ? { mail_id: m.key, mail_folder: m.folder } : {}),
      });
    }
  };

  /** The triage deck: one mail at a time on its card. No running total: the summary says what waits, the rest is this mail. */
  const deck = (v: View) => {
    const t = v.t, all = queue(), item = all[at];
    if (item?.key !== drawerFor) { moveOpen = false; drawerFor = item?.key; }
    v.heading(t("Needs you"));
    renderSummary(v);
    const bar = v.actions();
    bar.classList.add("segmented");
    for (const [label, value, on] of [[t("One at a time"), "deck", mode === "deck"], [t("List"), "list", mode === "list"]] as const)
      v.button(bar, label, () => { mode = value; draw(); }, on ? "on" : "", `mail:mode:${value}`).setAttribute("aria-pressed", String(on));
    // A prepared send or an event change is brief: its way in stays in sight; a question is answered here.
    renderPending(v);
    renderQuestions(v);
    if (!item) {
      v.add(root, "p", t(at ? "Nothing left to review" : "Nothing needs you"), "meta");
      if (at) v.button(v.actions(), t("Start over"), () => { at = 0; draw("mail:primary"); }, "", "mail:start-over");
      else {
        const away = v.actions();
        v.button(away, t("View agenda"), () => nav.switchTo("agenda", v), "tonal", "mail:view-agenda");
        v.button(away, t("View activity"), () => nav.switchTo("activity", v), "tonal", "mail:view-activity");
      }
      return tell(v);
    }
    const group = deckGroups().find((g) => g.rows.includes(item))!;
    const review = item.review as Review | undefined;
    const s = actionable(item, data);
    const plan = s ? suggested(s, t) : undefined;
    // The recommended action is the one filled button, pinned cleanly to the top beside step controls so a host's bottom composer never covers it.
    const actions = v.stickyActions();
    if (plan) v.button(actions, plan.label, () => accept(v, item, plan.args(item)), "primary", "mail:primary");
    else if (review) v.button(actions, t("Review in conversation"), () => converse(v, item, review), "primary", "mail:primary");
    else v.button(actions, t("Show message"), () => show(v, item), "primary", "mail:primary");
    // Skipping is reversible: the previous mail is one step back.
    if (at > 0) v.button(actions, t("Previous"), () => { at--; preview = undefined; draw("mail:primary"); }, "apart", "mail:prev");
    v.button(actions, t("Skip"), () => { at++; preview = undefined; draw(queue()[at] ? "mail:primary" : "mail:start-over"); }, at > 0 ? "" : "apart", "mail:skip");
    // What the mail is, on a card of its own: title + date on top, sender + category tag below, zero middle-dot chains.
    const card = v.add(root, "article", "", "card");
    card.onclick = (event) => {
      if (v.stale || (event.target as HTMLElement | null)?.closest("button,input,label,a,textarea")) return;
      focus.clear(v);
    };
    const head = v.add(card, "div", "", "card-head");
    v.add(head, "span", item.subject, "subject");
    v.add(head, "span", v.when(item.date), "date");
    const byline = v.add(card, "div", "", "card-head");
    v.add(byline, "span", item.from_name || item.from_addr, "meta");
    if (group.label) v.add(byline, "span", t(group.label), "tag");
    // Stagecoach's own words sit in a clean tonal callout without repeating the bottom primary button.
    if (review) {
      const callout = v.add(card, "div", "", "callout");
      const rh = v.add(callout, "div", "", "card-head");
      v.add(rh, "span", review.title, "subject");
      v.add(rh, "span", v.when(review.start), "date");
      const tags = v.add(callout, "div", "", "tags");
      v.add(tags, "span", reviewLabel(review.reason, t), "tag");
      if (review.more) v.add(tags, "span", t("{0} more", review.more), "tag");
    } else if (item.reason) {
      v.add(card, "p", item.reason, "callout");
    }
    // The body opens in place when wanted; never a wall of text by default.
    const body = preview && preview.untrusted_mail?.headers?.key === item.key ? preview.untrusted_mail : undefined;
    if (body) {
      v.add(card, "pre", body.body_text, "body");
      const next = preview?.next;
      if (next)
        v.button(card, t("Next part"), async () => {
          const r = await v.call(next.tool, next.args);
          preview = r.untrusted_mail ? r : { ...(preview ?? {}), untrusted_mail: { ...body, body_text: body.body_text + (r.value ?? "") }, next: r.next };
          draw();
        }, "more", "mail:next-part");
    }
    // Filing and the to-do are tonal: at hand, never competing with the recommendation.
    const chips = v.actions();
    if (s?.action !== "archive") v.button(chips, t("Archive"), () => file(v, [item], "archive"), "tonal");
    if (s?.action !== "trash") v.button(chips, t("Trash"), () => file(v, [item], "trash"), "tonal");
    // Business folders wait behind one toggle: the drawer opens on request and closes again on the next mail.
    const folders = (data.folders as string[] | undefined) ?? [];
    const others = s?.action === "move" ? folders.filter((f) => f !== s.folder) : folders;
    if (others.length) {
      const toggle = v.button(chips, t("Move…"), () => { moveOpen = !moveOpen; draw("mail:move-toggle"); }, "tonal", "mail:move-toggle");
      toggle.setAttribute("aria-expanded", String(moveOpen));
      if (moveOpen) {
        const id = `mail-folders-${++chipGroupId}`;
        folderChips(v, chips, others, (f) => file(v, [item], "move", f), undefined, id);
        toggle.setAttribute("aria-controls", id);
      }
    }
    const side = v.actions();
    if (data.todo_available && s?.action !== "todo") v.button(side, t("Add to to-dos"), () => later(v, item), "tonal");
    v.button(side, t("Reply"), () => reply(v, item), "tonal");
    if (plan || review) v.button(side, t("Show message"), () => show(v, item), "text", "mail:show-message");
    tell(v);
  };

  const list = (v: View) => {
    const t = v.t, all = rows();
    v.heading(all.length ? t("Needs you") : t("Nothing needs you"));
    renderSummary(v);
    renderPending(v);
    renderQuestions(v);
    const bar = v.actions();
    bar.classList.add("segmented");
    for (const [label, value, on] of [[t("One at a time"), "deck", false], [t("List"), "list", true]] as const)
      v.button(bar, label, () => { mode = value; draw(); }, on ? "on" : "", `mail:mode:${value}`).setAttribute("aria-pressed", String(on));
    const hint = { node: undefined as HTMLElement | undefined };
    const controls: (() => void)[] = [];
    // Batch toolbar sits above the list and docks to the top on scroll, staying clear of any floating bottom composer.
    if (all.length) actions(v, controls, hint);
    for (const g of groups) {
      if (g.label) v.add(root, "h2", t(g.label)).append(Object.assign(document.createElement("span"), { className: "count", textContent: String(g.count ?? g.rows.length) }));
      for (const r of g.rows) {
        const e = r, row = v.add(root, "article", "", "row");
        if (!v.stale) row.classList.add("selectable");
        const syncSelected = () => {
          const on = selected.has(e.key);
          row.classList.toggle("selected", on);
          if (on) row.setAttribute("aria-current", "true");
          else row.removeAttribute("aria-current");
        };
        syncSelected();
        const pick = v.add(v.add(row, "label", "", "pick"), "input");
        pick.type = "checkbox";
        pick.checked = selected.has(e.key);
        pick.setAttribute("aria-label", e.subject);
        if (v.stale) disableControl(pick);
        const main = v.add(row, "div", "", "grow");
        const openKey = `mail:open:${e.key}`;
        const rh = v.add(main, "div", "", "card-head");
        v.button(rh, e.subject, async () => {
          lastOpenedKey = openKey;
          reading = await v.call("read", { key: e.key, folder: e.folder });
          if (!reading?.untrusted_mail) { reading = undefined; throw Error("Missing mail"); }
          draw();
        }, "link subject", openKey);
        v.add(rh, "span", v.when(e.date), "date");
        v.add(main, "p", e.from_name || e.from_addr, "meta");
        if (e.reason) v.add(main, "p", e.reason, "sub");
        pick.onchange = () => {
          if (v.stale || pick.disabled) return;
          pick.checked ? selected.add(e.key) : selected.delete(e.key);
          syncSelected();
          controls.forEach((f) => f());
          tell(v);
        };
        row.onclick = (event) => {
          if (v.stale || pick.disabled || (event.target as HTMLElement).closest("button,input,label")) return;
          if (typeof window !== "undefined" && window.getSelection?.()?.toString()) return;
          pick.checked = !pick.checked;
          pick.onchange!(event);
        };
      }
      const next = g.next;
      if (next)
        v.button(root, `${t("More")} · ${g.label ? t(g.label) : ""}`, async () => {
          const page = await more(bridge, next, g.field ? ["groups", g.field] : undefined);
          g.rows.push(...page.rows);
          g.next = page.next;
          draw(!page.next && page.rows[0]?.key ? `mail:open:${page.rows[0].key}` : undefined);
        }, "more", `mail:more:${g.field || "items"}`);
    }
    if (!all.length) v.button(v.actions(), t("One at a time"), () => { mode = "deck"; draw("mail:mode:deck"); });
    tell(v);
  };

  const open = (v: View) => {
    const t = v.t, m = reading!.untrusted_mail, e = m.headers;
    // Back returns where this mail was opened from: the list, or the agenda it is linked from.
    v.button(v.actions(), t("Back"), onBack ?? (() => { reading = undefined; draw(lastOpenedKey); }), "", "mail:back");
    v.heading(e.subject);
    const meta = v.add(root, "div", "", "card-head");
    v.add(meta, "span", e.from_name ? `${e.from_name} <${e.from_addr}>` : e.from_addr, "meta");
    v.add(meta, "span", v.when(e.date), "date");
    actions(v, [], {});
    v.add(root, "pre", m.body_text, "body");
    const next = reading!.next;
    if (next)
      v.button(root, t("Next part"), async () => {
        const r = await v.call(next.tool, next.args);
        reading = r.untrusted_mail ? r : { ...reading, untrusted_mail: { ...m, body_text: m.body_text + (r.value ?? "") }, next: r.next };
        draw();
      }, "more", "mail:next-part");
    if (m.attachment_names?.length) {
      v.add(root, "h2", t("Attachments"));
      const ul = v.add(root, "ul");
      for (const name of m.attachment_names) v.add(ul, "li", name);
    }
    tell(v);
  };

  /** Archive, Trash, Move to, Reply and Add to to-dos for whatever is selected or open. A choice that cannot work is disabled and says why. */
  const actions = (v: View, controls: (() => void)[], hint: { node?: HTMLElement }) => {
    const t = v.t, bar = v.stickyActions();
    const movers = [
      v.button(bar, t("Archive"), () => file(v, targets(), "archive"), "primary"),
      v.button(bar, t("Trash"), () => file(v, targets(), "trash")),
    ];
    if (data.folders?.length) {
      const moveLabel = v.add(bar, "span", t("Move to"), "meta");
      moveLabel.id = `mail-move-to-${++chipGroupId}`;
      movers.push(...folderChips(v, bar, data.folders as string[], (f) => file(v, targets(), "move", f), moveLabel.id));
    }
    const replyOne = v.button(bar, t("Reply"), async () => {
      const e = targets()[0];
      await context.catch(() => {});
      const r = await bridge.sendMessage({ role: "user", content: text(t("Draft a reply to “{0}” from {1}.", e.subject, e.from_name || e.from_addr)) });
      if (r?.isError) throw new Notice(t("The request was not accepted. Ask in the conversation instead."));
      v.say(t("Asked in the conversation: draft a reply."));
    }, "apart");
    // Mail that needs doing later becomes a to-do in the configured list; undone like any other change.
    const laterOne = data.todo_available ? v.button(bar, t("Add to to-dos"), async () => later(v, targets()[0]), "apart") : undefined;
    const why = (hint.node = v.add(root, "p", "", "meta hint"));
    let lastHint = "";
    const refresh = (announceChange = false) => {
      if (v.stale) {
        [...movers, replyOne, ...(laterOne ? [laterOne] : [])].forEach(disableControl);
        why.textContent = "";
        lastHint = "";
        return;
      }
      // The opened mail may have just been filed: its row above says so, and nothing more is offered on it.
      const filed = !!reading && !!moved && !moved.back;
      const chosen = targets(), movable = !filed && chosen.length > 0 && new Set(chosen.map((e) => e.folder)).size === 1;
      movers.forEach((b) => (b.disabled = !movable));
      replyOne.disabled = filed || chosen.length !== 1;
      if (laterOne) laterOne.disabled = filed || chosen.length !== 1;
      const nextHint = filed ? "" : !chosen.length ? t("Select mail first.") : !movable ? t("Select mail from one folder.") : chosen.length > 1 ? t("Select one mail to reply.") : "";
      why.textContent = nextHint;
      if (announceChange && nextHint !== lastHint) v.sayInline(nextHint);
      lastHint = nextHint;
    };
    controls.push(() => refresh(true));
    refresh(false);
  };
  draw(initialFocus, initialStatus);
}
