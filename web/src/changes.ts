import { items, View, Notice, Focus, uncertain, tellModel, pendingContext, type Data, type Bridge, type Navigator, type NavOptions } from "./ui";
import type { ChangeSetRef } from "./wire";
import type { Key } from "./i18n";
/** Each confirmation names the action and requires the snapshots the action changes. */
const PROPOSALS: Record<string, { label: Key; needs: ("before" | "proposed")[] }> = {
  create: { label: "Add this event", needs: ["proposed"] },
  update: { label: "Change this event", needs: ["before", "proposed"] },
  delete: { label: "Delete this event", needs: ["before"] },
  rsvp: { label: "Answer this invitation", needs: ["before"] },
};
const OPERATIONS: Record<string, Key> = {
  create: "created", update: "updated", delete: "deleted", rsvp: "updated",
  matter: "Matter updated", undo_matter: "Matter restored",
  restore_delete: "restored", restore_update: "restored", undo_create: "undone",
};
/** What a change set is, in words, when the server sent no label: read from the id's kind prefix (the ids the backend
 * mints: `local-` for sync and cli sets, `move-` for a move on its own, `matters-`/`events-` for a sync's matter and
 * event records). Sets carry their durable id, display label and timestamp. */
const kind = (id: string): Key =>
  id.startsWith("matters-") ? "Matter updated" : id.startsWith("events-") ? "Calendar change"
  : id.startsWith("local-") || id.startsWith("move-") ? "Mail moves" : "Change";
let editIds = 0;
/**
 * Recent change sets (the Activity tab), one change set, or one item waiting for confirmation.
 * A view reached from elsewhere carries `opts.back`, shown as its way back; every refresh of
 * that view keeps the way back, so nothing opened from the tabs is a dead end.
 */
export function changes(root: HTMLElement, data: Data, bridge: Bridge, nav: Navigator, opts?: NavOptions): void {
  const baseContext = () => ({ view: data.sets ? "activity" : "changes", set_id: data.set_id ?? undefined, pending_id: data.pending_id ?? undefined, selected_mail: [] });
  const report = (v: View) => tellModel(v, { ...baseContext(), ...(focus.current ? { focused: focus.current } : {}) });
  const focus = new Focus((v) => { if (v.root.tagName !== "SECTION") void report(v); });
  const draw = (focusKey?: string, statusMsg?: string): void => {
  focus.begin();
  const show = async (v: View, args: Data, nextFocus?: string, nextStatus?: string, back?: () => void): Promise<void> => {
    nav.show(await v.call("changes", args), { focusKey: nextFocus, status: nextStatus, back: back ?? opts?.back });
  };
  const v = new View(root, bridge, data, focusKey, statusMsg), t = v.t;
  const minutes = (epoch: number) => Math.max(0, Math.ceil((epoch * 1000 - Date.now()) / 60000));
  try {
  // A card (never a section nested in one) tells the model which surface is in view: the activity, one change set, or one item.
  const card = v.root.tagName !== "SECTION";
  if (v.full && card) void report(v);
  if (data.sets) {
    if (v.full) nav.chrome(v, "activity");
    const waiting = items(data.pending), sets = items<ChangeSetRef>(data.sets);
    v.heading(sets.length || waiting.length ? t("Recent changes") : t("No recent changes"));
    // Reviewing opens the item with the way back to a fresh Activity: what was just confirmed is gone from it.
    const backToActivity = (v: View) => async () => nav.show(await v.call("changes", {}));
    for (const [i, p] of waiting.entries()) {
      const row = v.add(root, "article", "", "row");
      const main = v.add(row, "div", "", "grow");
      v.add(main, "span", t("Waiting for your confirmation"), "subject");
      const expiry = p.expires_at ? t("Expires in {0} min", minutes(p.expires_at)) : "";
      if (expiry) v.add(main, "p", expiry, "meta");
      v.button(row, t("Review"), () => show(v, { set_id: p.set_id, pending_id: p.pending_id }, undefined, undefined, backToActivity(v)), "primary", undefined, t("{0}: {1}", t("Review"), pendingContext(t, p, i, waiting.length, expiry)));
      if (card) focus.bind(v, row, `pending:${p.pending_id}`, { kind: "pending", id: p.pending_id, set_id: p.set_id, ...(p.subject ? { subject: p.subject } : {}) });
    }
    for (const set of v.full ? sets : sets.slice(0, 4)) {
      const id = set.set_id, row = v.add(root, "article", "", "row");
      const main = v.add(row, "div", "", "grow");
      const subject = set.label || t(kind(id));
      v.add(main, "span", subject, "subject");
      const when = set.at ? v.when(set.at) : "";
      if (when) v.add(main, "p", when, "meta");
      const reviewContext = !set.label && when ? `${subject} · ${when}` : subject;
      if (v.full) v.button(row, t("Review"), () => show(v, { set_id: id }, undefined, undefined, backToActivity(v)), "", undefined, t("{0}: {1}", t("Review"), reviewContext));
      if (card) focus.bind(v, row, `set:${id}`, { kind: "change_set", id, label: subject });
    }
    if (v.full) {
      v.more(root, data.pending, t("More"), "pending", () => draw(), "changes:more:pending");
      v.more(root, data.sets, t("More"), "sets", () => draw(), "changes:more:sets");
    }
    if (!v.full && sets.length) v.expand(v.actions(), () => draw());
    return;
  }
  // The way back sits where the reading view keeps it: above everything, first of the controls.
  if (v.full && card && opts?.back) v.button(v.actions(), t("Back"), opts.back, "", "changes:back");

  if (data.state) return item(v, data, (nextFocus, nextStatus) => show(v, { set_id: data.set_id }, nextFocus, nextStatus));
  // A single-item set (as `send` returns directly on the wire) renders that item without an
  // outer "Changes" heading or extra "Refresh" button, keeping inline confirmations <= 2 buttons.
  const only =
    !data.memory_pending && !data.undo_note && !data.incomplete && !data.next &&
    !items(data.pending).length && !items(data.changes).length && !items(data.calendar).length &&
    !data.items?.next && items(data.items).length === 1
      ? items(data.items)[0] : undefined;
  if (only) {
    const single: Data = { ...only, card_tokens: only.card_tokens ?? data.card_tokens, inline_ok: only.inline_ok === true && !data.next };
    return item(v, single, (nextFocus, nextStatus) => show(v, { set_id: single.set_id ?? data.set_id }, nextFocus, nextStatus));
  }
  const redraw = () => draw();

  v.heading(t("Changes"));
  if (data.memory_pending) v.say(t("Answer saved. The next sync will record your decision."));
  if (data.undo_note) {
    v.say(data.undo_note, true);
    if (data.details && data.undo_note.endsWith("…")) {
      v.button(root, t("Show all"), async () => {
        const detail = await v.call(data.details.tool, data.details.args);
        nav.show({ ...data, undo_note: detail.undo_note ?? detail.value, details: undefined }, { back: opts?.back });
      });
    }
  } else if (data.incomplete) v.say(t("Some of this did not finish. Check the changes before trying again."), true);
  const pending = items(data.pending);
  for (const [i, p] of pending.entries()) {
    const row = v.add(root, "article", "", "row");
    v.add(v.add(row, "div", "", "grow"), "span", t("Waiting for your confirmation"), "subject");
    const expiry = p.expires_at ? t("Expires in {0} min", minutes(p.expires_at)) : "";
    v.button(row, t("Review"), () => show(v, { set_id: p.set_id, pending_id: p.pending_id }), "primary", undefined, t("{0}: {1}", t("Review"), pendingContext(t, p, i, pending.length, expiry)));
  }
  const runUndo = async (args: Data) => {
    const r = await v.call("act", args);
    if (r.undo_note || items(r.calendar).some(c => c.operation === "undo_matter"))
      return void nav.show(r, { back: opts?.back });
    await show(v, { set_id: data.set_id }, undefined, r.incomplete || r.tool_error ? undefined : t("Undone."));
    if (r.incomplete) throw new Notice(t("Some of this did not finish. Check the changes before trying again."));
    v.failure(r);
  };
  for (const m of items(data.changes)) {
    const row = v.add(root, "article", "", "row"), main = v.add(row, "div", "", "grow");
    const subject = m.label || m.subject || t("Mail moves");
    v.add(main, "span", subject, "subject");
    v.add(main, "p", `${m.from} → ${m.to}`, "meta");
    v.state(row, m.undone_by ? "undone" : m.state);
    if (v.full && m.id && m.state === "executed" && !m.undone_by && !m.reverses)
      v.button(row, t("Undo"), () => runUndo({ action: "undo_item", move_id: m.id }), "", undefined, t("{0}: {1}", t("Undo"), subject));
    if (card && m.id) focus.bind(v, row, `move:${m.id}`, { kind: "mail_move", id: m.id, subject, from: m.from, to: m.to, state: m.undone_by ? "undone" : m.state });
  }
  v.more(root, data.changes, t("More"), "changes", redraw, "changes:more:changes");
  for (const c of items(data.calendar)) {
    const row = v.add(root, "article", "", "row"), main = v.add(row, "div", "", "grow");
    const subject = c.subject || t("Calendar change");
    const head = v.add(main, "div", "", "card-head");
    v.add(head, "span", subject, "subject");
    if (c.calendar) v.add(head, "span", c.calendar, "tag");
    v.add(main, "p", t(OPERATIONS[c.operation] ?? "updated"), "meta");
    v.state(row, c.undone_by ? "undone" : c.state);
    if (v.full && c.change_id && c.undo_available)
      v.button(row, t("Undo"), () => runUndo({ action: "undo_item", change_id: c.change_id }), "", undefined, t("{0}: {1}", t("Undo"), subject));
    if (card && c.change_id) focus.bind(v, row, `cal:${c.change_id}`, { kind: "calendar_change", id: c.change_id, subject, operation: c.operation, state: c.undone_by ? "undone" : c.state });
  }
  v.more(root, data.calendar, t("More"), "calendar", redraw, "changes:more:calendar");
  // A proposal too large for its page arrives as a shell first and whole later; the whole row replaces the shell.
  const rows = new Map<string, Data>();
  for (const it of items(data.items)) rows.set(it.pending_id ?? Math.random().toString(36), it);
  for (const it of rows.values()) {
    const section = v.add(root, "section");
    // A whole page: an item may be confirmed inline only when nothing of this response was left out.
    changes(section, { ...it, card_tokens: it.card_tokens ?? data.card_tokens, inline_ok: it.inline_ok === true && !data.next }, bridge, nav);
  }
  v.more(root, data.items, t("More"), "items", redraw, "changes:more:items");
  if (!data.set_id) return;
  const bar = v.actions(), undoable =
    items(data.changes).some((m: Data) => m.state === "executed" && !m.undone_by && !m.reverses) ||
    items(data.calendar).some((c: Data) => c.undo_available) ||
    items(data.items).some((i: Data) => i.state === "saved");
  if (undoable)
    v.button(bar, t("Undo all"), () => runUndo({ action: "undo", set_id: data.set_id }));
  v.button(bar, t("Refresh"), () => show(v, { set_id: data.set_id }), "", "changes:refresh");
  } finally {
    v.restoreFocus();
  }
  };
  draw(opts?.focusKey, opts?.status);
}

/** One draft, outgoing mail or calendar change: what it is, its state, and the confirmation when it waits for one. */
function item(v: View, data: Data, refresh: (focusKey?: string, statusMsg?: string) => Promise<void>): void {
  const t = v.t, root = v.root;
  try {
  const head = v.heading(data.subject || t(data.kind === "event" ? "Calendar change" : "Draft"));
  v.state(head, data.state);
  const event = data.kind === "event";
  // The server says when the whole item is here and short enough to confirm where it stands.
  const inline = !v.full && data.state === "pending" && data.inline_ok === true;
  const proposal = Object.hasOwn(PROPOSALS, data.operation) ? PROPOSALS[data.operation] : undefined;
  const needs = event ? proposal?.needs ?? ["before", "proposed"] : [];
  const todo = (data.proposed ?? data.before)?.component === "todo";
  if (event && proposal) v.add(root, "p", t(todo ? "Change this to-do" : proposal.label), "subject");
  const invited = (data.proposed ?? data.before)?.attendees?.length ?? 0;
  if (event && invited) v.add(root, "p", t("Invitations go to {0} people.", invited), "meta");
  if (data.result?.error) v.say(String(data.result.error), true);
  if (data.kind === "event") {
    for (const [label, e] of [[t("Before"), data.before], [t("Proposed"), data.proposed]] as const) {
      if (!e) continue;
      v.add(root, root.tagName === "SECTION" ? "h3" : "h2", label);
      const dl = v.add(root, "dl");
      const pair = (k: string, val?: string) => { if (val) { v.add(dl, "dt", k); v.add(dl, "dd", val); } };
      pair(e.title, todo
        ? [e.due ? t("Due {0}", e.due.value) : "", t(e.status === "COMPLETED" ? "completed" : "not completed")].filter(Boolean).join(" · ")
        : [e.start?.value, e.end?.value].filter(Boolean).join(" → "));
      pair(t("Calendar"), e.calendar);
      pair(t("Where"), e.location);
      pair(t("Attendees"), (e.attendees ?? []).map((a: Data) => a.address.replace(/^mailto:/i, "")).join(", "));
      pair(t("Repeats"), e.recurrence);
      if (e.description) v.add(root, "p", e.description, v.full ? "prose" : "clamp");
    }
  } else {
    if (data.to) v.add(root, "p", `${t("To")}: ${data.to}`, "meta");
    // Never a clamped preview where a tap could send it.
    v.add(root, "p", data.body ?? "", v.full || inline ? "prose" : "clamp");
  }
  if (uncertain(data.state))
    v.say(t("The outcome is uncertain. Check the mailbox or calendar; do not repeat it."), true);
  if (data.state === "saved")
    v.button(v.actions(), t("Undo"), async () => {
      const r = await v.call(
        "act",
        data.pending_id
          ? { action: "undo_item", pending_id: data.pending_id }
          : { action: "undo", set_id: data.set_id },
      );
      await refresh(undefined, r.incomplete || r.tool_error ? undefined : t("Undone."));
      if (r.incomplete) throw new Notice(t("Some of this did not finish. Check the changes before trying again."));
      v.failure(r);
    }, "", undefined, t("{0}: {1}", t("Undo"), data.subject || t(data.kind === "event" ? "Calendar change" : "Draft")));
  if (data.state !== "pending") return;
  // Nothing irreversible is confirmed from a part of it: the complete To, Subject, body and event details first.
  const missing = needs.filter((k) => !data[k]);
  if (data.next || data.body_next || missing.length) {
    v.add(root, "p", t("Part of this is not shown yet. Load all of it before confirming."), "meta");
    v.button(v.actions(), t("Show all"), async () => {
      let full: Data = { ...data };
      if (data.next) {
        const r = await v.call(data.next.tool, data.next.args);
        full = { ...full, ...(r.view === "text" ? {} : r), next: undefined };
      }
      if (data.body_next) {
        const r = await v.call(data.body_next.tool, data.body_next.args);
        if (r.view !== "text") throw new Notice(t("The full text could not be loaded. Ask in the conversation instead."));
        full = { ...full, body: r.value, body_next: undefined };
      }
      if (needs.some((k) => !full[k])) throw new Notice(t("The full text could not be loaded. Ask in the conversation instead."));
      item(new View(root, v.bridge, full), full, refresh);
    }, "primary");
    return;
  }
  const token = data.card_token ?? data.card_tokens?.[data.pending_id];
  const apply = async (action: string, body?: string, nextFocus?: string, nextStatus?: string, fields: Data = {}) => {
    const r = await v.call("apply", { pending_id: data.pending_id, card_token: token, action, ...(body === undefined ? {} : { body }), ...fields });
    await refresh(nextFocus, r.tool_error ? undefined : nextStatus);
    v.failure(r);
  };
  if (!data.confirmation_available) {
    v.add(root, "p", t("Confirmation is not available here."), "meta");
    v.button(v.actions(), t("Discard"), () => apply("discard", undefined, undefined, t("Discarded.")));
    return;
  }
  if (inline) {
    // The whole item is in view, so it can be confirmed here: two taps. The first only arms and says
    // what the next one does; the arm has no time limit (nothing here depends on how fast the person
    // reacts) and stands down only when they tap Cancel, which brings Discard back.
    if (!token) return void v.add(root, "p", t("Confirmation is not available here."), "meta");
    const expiry = data.expires_at ? t("Expires in {0} min", Math.max(0, Math.ceil((data.expires_at * 1000 - Date.now()) / 60000))) : "";
    v.add(root, "p", [t("This cannot be undone."), expiry].filter(Boolean).join(" "), "meta");
    const bar = v.actions();
    const label = t(event ? "Confirm" : "Send"), again = t(event ? "Tap again to confirm" : "Tap again to send");
    const discard = t("Discard"), cancel = t("Cancel");
    let armed = false;
    const standDown = () => { armed = false; primary.textContent = label; secondary.textContent = discard; v.say(); };
    const primary = v.button(bar, label, async () => {
      if (!armed) {
        armed = true;
        primary.textContent = again;
        secondary.textContent = cancel;
        v.say(again);
        return;
      }
      await apply("confirm", undefined, undefined, t(event ? "Confirmed." : "Sent."));
    }, "primary");
    const secondary = v.button(bar, discard, () => (armed ? standDown() : apply("discard", undefined, undefined, t("Discarded."))));
    return;
  }
  if (!v.full) return void v.expand(v.actions(), () => item(new View(root, v.bridge, data), data, refresh));
  if (!token) return void v.add(root, "p", t("Confirmation is not available here."), "meta");
  v.add(root, "p", [t("This cannot be undone."), data.expires_at ? t("Expires in {0} min", Math.max(0, Math.ceil((data.expires_at * 1000 - Date.now()) / 60000))) : ""].filter(Boolean).join(" "), "meta");
  const bar = v.actions();
  v.button(bar, t(data.kind === "event" ? "Confirm" : "Send"), () => apply("confirm", undefined, undefined, t(event ? "Confirmed." : "Sent.")), "primary", "changes:confirm");
  v.button(bar, t("Discard"), () => apply("discard", undefined, undefined, t("Discarded.")), "", "changes:discard");
  // A quick correction of the whole To, Subject and message, each only when it changes: a clipped preview is never saved.
  if (v.full && data.editable !== false && data.kind !== "event" && !data.truncated && !data.body_next)
    v.button(bar, t("Edit"), () => {
      bar.replaceChildren();
      const n = ++editIds;
      // A visible label bound to its control, both unique across the cards on screen.
      const field = (name: string, text: string, tag: "input" | "textarea", value: string) => {
        const label = document.createElement("label");
        label.className = "field-label";
        label.htmlFor = `edit-${name}-${n}`;
        label.textContent = text;
        const control = document.createElement(tag);
        if (tag === "input") control.setAttribute("type", "text");
        control.id = label.htmlFor;
        control.value = value;
        bar.before(label, control);
        return control;
      };
      const to = field("to", t("To"), "input", data.to ?? "");
      const subject = field("subject", t("Subject"), "input", data.subject ?? "");
      const box = field("message", t("Message"), "textarea", data.body ?? "");
      v.focusKey(box, "changes:edit-box");
      box.focus();
      v.button(bar, t("Save"), () => {
        const changed: Data = {};
        if (to.value !== (data.to ?? "")) changed.to = to.value;
        if (subject.value !== (data.subject ?? "")) changed.subject = subject.value;
        apply("edit", box.value, "changes:edit", t("Draft saved."), changed);
      }, "primary", "changes:save");
      v.button(bar, t("Cancel"), () => refresh("changes:edit"), "", "changes:cancel");
    }, "apart", "changes:edit");
  } finally {
    v.restoreFocus();
  }
}
