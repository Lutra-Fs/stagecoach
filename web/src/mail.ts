import { View, Notice, text, items, type Data, type Bridge } from "./ui";
import type { Key } from "./i18n";
const GROUPS: [string, Key][] = [
  ["todos", "to-do"], ["waiting", "waiting"], ["unsure", "unsure"], ["unjudgeable", "can't be judged"],
];
/** Mail that needs the person (status), a search result, or one opened mail (read). */
export function mail(root: HTMLElement, data: Data, bridge: Bridge) {
  const groups = GROUPS.map(([field, label]) => ({
    field, label: label as Key | undefined, rows: items(data.groups?.[field]),
    next: data.groups?.[field]?.next as Data | undefined, count: data.counts?.[field] as number | undefined,
  })).filter((g) => g.rows.length || g.count);
  if (!data.groups && data.items)
    groups.push({ field: "", label: undefined, rows: items(data), next: data.next as Data | undefined, count: undefined });
  const selected = new Set<string>();
  let reading: Data | undefined = data.untrusted_mail ? data : undefined;
  let moved: { text: string; set_id?: string; back?: Key } | undefined;
  let context = Promise.resolve<unknown>(undefined);
  const rows = () => groups.flatMap((g) => g.rows);
  const targets = (): Data[] =>
    reading ? [reading.untrusted_mail.headers] : rows().filter((r) => selected.has(r.key));
  const tell = (v: View) => {
    if (v.stale) return;
    const chosen = targets().map((e) => ({ id: e.key, folder: e.folder, subject: e.subject }));
    context = context.catch(() => {}).then(() => bridge.updateModelContext({ content: text(JSON.stringify({ selected_mail: chosen })) }));
    context.catch(() => {});
  };

  const draw = () => {
    const v = new View(root, bridge, data), t = v.t;
    if (!v.full) return compact(v);
    if (moved) {
      const bar = v.actions();
      v.add(bar, "span", moved.text);
      const set_id = moved.set_id;
      if (set_id)
        v.button(bar, t("Undo"), async () => {
          const r = await v.call("act", { action: "undo", set_id });
          if (r.incomplete) throw new Notice(t("Some of this did not finish. Check the changes before trying again."));
          const back = moved?.back;
          moved = undefined;
          if (back) { draw(); return v.say(t(back)); }
          if (data.untrusted_mail || !data.groups) { draw(); v.say(t("Moved back")); }
          else mail(root, await v.call("status", {}), bridge);
        });
    }
    reading ? open(v) : list(v);
  };

  const compact = (v: View) => {
    const t = v.t;
    if (reading) {
      const m = reading.untrusted_mail;
      v.heading(m.headers.subject);
      v.add(root, "p", `${m.headers.from_name || m.headers.from_addr} · ${v.when(m.headers.date)}`, "meta");
      v.add(root, "p", m.body_text, "clamp");
    } else {
      const all = rows(), total = data.total ?? all.length;
      v.heading(all.length || total ? t("Needs you") : t("Nothing needs you"), total ? String(total) : "");
      const counts = groups.filter((g) => g.label).map((g) => `${t(g.label!)} ${g.count ?? g.rows.length}`);
      if (counts.length) v.add(root, "p", counts.join(" · "), "meta");
      for (const r of all.slice(0, 4)) {
        const row = v.add(root, "article", "", "row");
        v.add(row, "span", r.subject, "subject");
        v.add(row, "span", r.from_name || r.from_addr, "meta");
      }
      if (total > 4) v.add(root, "p", t("{0} more", total - Math.min(4, all.length)), "meta");
      if (!all.length && !total) return;
    }
    v.expand(v.actions(), draw);
  };

  const list = (v: View) => {
    const t = v.t, all = rows();
    v.heading(all.length ? t("Needs you") : t("Nothing needs you"), all.length ? t("{0} of {1}", all.length, data.total ?? all.length) : "");
    const hint = { node: undefined as HTMLElement | undefined };
    const controls: (() => void)[] = [];
    for (const g of groups) {
      if (g.label) v.add(root, "h3", t(g.label)).append(Object.assign(document.createElement("span"), { className: "count", textContent: String(g.count ?? g.rows.length) }));
      for (const r of g.rows) {
        const e = r, row = v.add(root, "article", "", "row");
        const pick = v.add(v.add(row, "label", "", "pick"), "input");
        pick.type = "checkbox";
        pick.checked = selected.has(e.key);
        pick.setAttribute("aria-label", e.subject);
        const main = v.add(row, "div", "", "grow");
        v.button(main, e.subject, async () => {
          reading = await v.call("read", { key: e.key, folder: e.folder });
          if (!reading?.untrusted_mail) { reading = undefined; throw Error("Missing mail"); }
          draw();
          tell(v);
        }, "link subject");
        v.add(main, "p", [e.from_name || e.from_addr, v.when(e.date), e.reason].filter(Boolean).join(" · "), "meta");
        pick.onchange = () => {
          pick.checked ? selected.add(e.key) : selected.delete(e.key);
          controls.forEach((f) => f());
          tell(v);
        };
        row.onclick = (event) => {
          if ((event.target as HTMLElement).closest("button,input,label")) return;
          pick.checked = !pick.checked;
          pick.onchange!(event);
        };
      }
      const next = g.next;
      if (next)
        v.button(root, `${t("More")} · ${g.label ? t(g.label) : ""}`, async () => {
          const page = await v.call(next.tool, next.args), part = (g.field && page.groups?.[g.field]) || page;
          g.rows.push(...(page.view === "row" ? [page.value] : items(part)));
          g.next = part.next;
          draw();
        }, "more");
    }
    if (all.length) actions(v, controls, hint);
  };

  const open = (v: View) => {
    const t = v.t, m = reading!.untrusted_mail, e = m.headers;
    v.button(v.actions(), t("Back"), () => { reading = undefined; draw(); tell(v); });
    v.heading(e.subject);
    v.add(root, "p", `${e.from_name} <${e.from_addr}> · ${v.when(e.date)}`, "meta");
    v.add(root, "pre", m.body_text, "body");
    const next = reading!.next;
    if (next)
      v.button(root, t("Next part"), async () => {
        const r = await v.call(next.tool, next.args);
        reading = r.untrusted_mail ? r : { ...reading, untrusted_mail: { ...m, body_text: m.body_text + (r.value ?? "") }, next: r.next };
        draw();
      }, "more");
    if (m.attachment_names?.length) {
      v.add(root, "h3", t("Attachments"));
      const ul = v.add(root, "ul");
      for (const name of m.attachment_names) v.add(ul, "li", name);
    }
    actions(v, [], {});
  };

  /** Archive, Move to and Reply for whatever is selected or open. A choice that cannot work is disabled and says why. */
  const actions = (v: View, controls: (() => void)[], hint: { node?: HTMLElement }) => {
    const t = v.t, bar = v.actions();
    bar.classList.add("sticky");
    const move = async (to?: string) => {
      const chosen = targets();
      const r = await v.call("act", {
        action: to ? "move" : "archive", keys: chosen.map((e) => e.key), folder: chosen[0].folder, ...(to ? { to } : {}),
      });
      const done = items(r.changes).filter((c: Data) => c.state === "executed");
      const gone = new Set(done.map((c: Data) => c.key));
      for (const g of groups) g.rows = g.rows.filter((row) => !gone.has(row.key));
      gone.forEach((k) => selected.delete(k as string));
      // the server answers an unfinished batch with its typed outcome: what moved, what did not, and the set to undo
      if (done.length && reading) reading = undefined;
      const skipped = items(r.changes).length - done.length;
      moved = done.length
        ? { text: [t("{0} moved to {1}", done.length, done[0].to), skipped ? t("{0} skipped", skipped) : ""].filter(Boolean).join(" · "), set_id: done[0].set_id ?? r.set_id }
        : undefined;
      draw();
      tell(v);
      if (r.incomplete || (!done.length && skipped))
        throw new Notice(r.incomplete ? t("Some of this did not finish. Check the changes before trying again.") : t("{0} skipped", skipped));
      v.failure(r);
    };
    const movers = [v.button(bar, t("Archive"), () => move(), "primary")];
    if (data.folders?.length) {
      v.add(bar, "span", t("Move to"), "meta");
      for (const f of data.folders as string[]) movers.push(v.button(bar, f, () => move(f), "chip"));
    }
    const reply = v.button(bar, t("Reply"), async () => {
      const e = targets()[0];
      await context.catch(() => {});
      const r = await bridge.sendMessage({ role: "user", content: text(t("Draft a reply to “{0}” from {1}.", e.subject, e.from_name || e.from_addr)) });
      if (r?.isError) throw new Notice(t("The request was not accepted. Ask in the conversation instead."));
      v.say(t("Asked in the conversation: draft a reply."));
    }, "apart");
    // Mail that needs doing later becomes a to-do in the configured list; undone like any other change.
    const later = data.todo_available ? v.button(bar, t("Add to to-dos"), async () => {
      const e = targets()[0];
      const r = await v.call("act", { action: "todo", key: e.key, folder: e.folder });
      const c = items(r.calendar)[0] ?? {};
      if (r.incomplete || c.state !== "executed") throw new Notice(t("Some of this did not finish. Check the changes before trying again."));
      moved = { text: t("Added to to-dos"), set_id: c.set_id ?? r.set_id, back: "Removed from to-dos" };
      draw();
      v.failure(r);
    }) : undefined;
    const why = (hint.node = v.add(root, "p", "", "meta hint"));
    const refresh = () => {
      const chosen = targets(), movable = chosen.length > 0 && chosen.length <= 20 && new Set(chosen.map((e) => e.folder)).size === 1;
      movers.forEach((b) => (b.disabled = !movable));
      reply.disabled = chosen.length !== 1;
      if (later) later.disabled = chosen.length !== 1;
      why.textContent = !chosen.length ? t("Select mail first.") : !movable ? t("Select at most 20 mails from one folder.") : chosen.length > 1 ? t("Select one mail to reply.") : "";
    };
    controls.push(refresh);
    refresh();
  };
  draw();
}
