import { items, View, Notice, Focus, text, tellModel, reviewLabel, reviewRequest, type Data, type Bridge, type Navigator, type NavOptions } from "./ui";
import { questionText, answerLabels, offered } from "./i18n";
import type { MatterQuestion, AgendaEvent, AgendaTodo, EventReview, LinkedMail } from "./wire";
type Todo = AgendaTodo & { done?: string };
/** The answers a card can offer for a question. */
const HOUR = 3600000;
/** The shortest free gap worth a line: the server already dropped anything shorter. */
const FREE_GAP = 30 * 60_000;
/** `YYYY-MM-DD` moved by whole days, in UTC: the calendar's own date, whatever zone the browser is in. */
export const shiftDate = (iso: string, days: number): string => {
  const [y, m, d] = iso.split("-").map(Number);
  return new Date(Date.UTC(y, m - 1, d + days)).toISOString().slice(0, 10);
};
/** A day or a week of events. Times are shown in the calendar's own zone; days are that zone's days. */
export function agenda(root: HTMLElement, data: Data, bridge: Bridge, nav: Navigator, opts?: NavOptions) {
  let baseContext: Data = { view: "agenda", date: data.date, selected_mail: [] };
  const report = (v: View) => tellModel(v, { ...baseContext, ...(focus.current ? { focused: focus.current } : {}) });
  const focus = new Focus((v) => { void report(v); });
  const draw = (focusKey?: string, statusMsg?: string) => {
    focus.begin();
    const v = new View(root, bridge, data, focusKey, statusMsg), t = v.t, zone = data.time_zone ?? "UTC";
    try {
    if (v.full) nav.chrome(v, "agenda");
    if (data.configured === false) return void v.heading(t("Calendar not configured"));
    if (data.message) v.add(root, "p", t("Some matter links need review. Ask to inspect the conflicting to-dos."), "warning");
    const allDay = (e: AgendaEvent) => typeof e.start === "string" && e.start.length <= 10;
    const stamp = (s: string) => Date.parse(s.length <= 10 ? `${s}T00:00:00` : s);
    const day = (s: string) => s.length <= 10 ? s : new Date(s).toLocaleDateString("en-CA", { timeZone: zone });
    const clock = (s: string) => new Date(s).toLocaleTimeString(v.locale, { hour: "2-digit", minute: "2-digit", hour12: false, timeZone: zone });
    const title = (d: string) => new Date(`${d}T12:00:00Z`).toLocaleDateString(v.locale, { weekday: "long", month: "long", day: "numeric", timeZone: "UTC" });
    const events = items<AgendaEvent>(data.events).sort((a, b) => stamp(a.start) - stamp(b.start));
    const calendars = new Set(events.map((e) => e.calendar).filter(Boolean)).size > 1;
    const days = new Map<string, AgendaEvent[]>();
    for (const e of events) days.set(day(e.start), [...(days.get(day(e.start)) ?? []), e]);
    const week = days.size > 1 || stamp(data.day_end ?? "") - stamp(data.day_start ?? "") > 36 * HOUR;
    const row = (e: AgendaEvent) => {
      const r = v.add(root, "article", "", "row");
      v.add(r, "time", allDay(e) ? t("All day") : `${clock(e.start)}–${clock(e.end)}`);
      const main = v.add(r, "div", "", "grow");
      const head = v.add(main, "div", "", "card-head");
      v.add(head, "span", e.title, "subject");
      if (calendars && e.calendar) v.add(head, "span", e.calendar, "tag");
      if (e.place) v.add(main, "p", e.place, "meta");
      focus.bind(v, r, `event:${e.id ?? `${e.start}:${e.title}`}`, {
        kind: "event",
        ...(e.id ? { id: e.id } : {}),
        title: e.title,
        start: e.start,
        end: e.end,
        ...(e.calendar ? { calendar: e.calendar } : {}),
      });
    };
    // To-dos are their own list: never busy time, so never mixed into the day's events.
    // Later pages can hold earlier rows, so the order is made here: overdue, by deadline, then undated.
    const at = (d: AgendaTodo) => (d.due ? stamp(d.due) : Infinity);
    const todos = items<Todo>(data.todos).sort((a, b) =>
      Number(b.overdue) - Number(a.overdue) || (at(a) === at(b) ? 0 : at(a) - at(b)) || String(a.title).localeCompare(String(b.title)));
    const lists = new Set(todos.map((d) => d.calendar).filter(Boolean)).size > 1;
    // The model knows which day or week is in view and what on it asks something: identities, never texts.
    baseContext = {
      view: "agenda", date: data.date, range: week ? "week" : "day",
      overdue_count: todos.filter((d) => d.overdue).length,
      open_questions: todos.flatMap((d) => (d.matter?.question ? [d.matter.uid] : [])),
      selected_mail: [],
    };
    if (v.full) void report(v);
    // Deadlines are the calendar zone's, like the events. A date-only one arrives as that zone's midnight.
    const deadline = (s: string) => {
      const date = new Date(`${day(s)}T12:00:00Z`).toLocaleDateString(v.locale, { month: "short", day: "numeric", timeZone: "UTC" });
      const time = s.length <= 10 ? "" : new Date(s).toLocaleTimeString(v.locale, { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: zone });
      return time && time !== "00:00" ? `${date} ${time}` : date;
    };
    /** The agenda as it stands now: the way back from a receipt or confirmation reached from here. */
    const again = (focusKey?: string) => async () => nav.show(await v.call("agenda", { date: data.date, view: week ? "week" : "day" }), { focusKey });
    /** A question with its answers as buttons; answering refreshes the agenda it belongs to. */
    const ask = (v: View, parent: HTMLElement, d: Todo, q: MatterQuestion) => {
      const matter = d.matter!;
      v.add(parent, "p", questionText(q.text, t));
      for (const answer of offered(q)) {
        const key = `agenda:answer:${matter.uid}:${answer}`;
        v.button(parent, t(answerLabels[answer]), async () => {
          const result = await v.call("act", { action:"answer_matter", uid:matter.uid, question_id:q.id, answer });
          if (result.incomplete || result.memory_pending) return nav.show(result, { back: again(key) });
          v.failure(result);
          nav.show(await v.call("agenda", { date:data.date, view:week ? "week" : "day" }), { status: t("Answer recorded.") });
        }, "", key);
      }
    };
    // Event candidates from mail wait here: open the mail, or settle it in the conversation.
    const reviews = () => {
      const waiting = items<EventReview>(data.event_reviews);
      if (!waiting.length) return;
      v.add(root, "h2", t("Events to review")).append(Object.assign(document.createElement("span"), { className: "count", textContent: String(data.event_reviews?.total ?? waiting.length) }));
      for (const r of waiting) {
        const row = v.add(root, "article", "", "row"), main = v.add(row, "div", "", "grow");
        v.add(main, "span", r.title, "subject");
        const why = reviewLabel(r.reason, t);
        v.add(main, "p", [why, v.when(r.start)].filter(Boolean).join(" · "), "meta");
        const label = [r.subject, r.sender].filter(Boolean).join(" · ");
        const reviewMailKey = `agenda:review-mail:${r.key}`;
        v.button(main, label, () => open(r.key, r.folder, reviewMailKey), "link", reviewMailKey);
        v.button(row, t("Review in conversation"), async () => {
          const said = reviewRequest(t, r.title, r.start, r.subject, r.sender);
          const x = await bridge.sendMessage({ role: "user", content: text(said) });
          if (x?.isError) throw new Notice(t("The request was not accepted. Ask in the conversation instead."));
          v.say(t("Asked in the conversation: review the event."));
        }, "apart", undefined, t("{0}: {1}", t("Review in conversation"), r.title || t("Event to review")));
        focus.bind(v, row, `review:${r.key}`, {
          kind: "event_review",
          id: r.key,
          folder: r.folder,
          title: r.title,
          start: r.start,
          reason: r.reason,
        });
      }
      v.more(root, data.event_reviews, t("More"), "event_reviews", draw, "agenda:more:event_reviews");
    };
    /** Open a linked mail with this agenda as the way back; a mail that cannot be read is said, never a blank list. */
    const open = async (key: string, folder: string, returnKey?: string) => {
      const read = await v.call("read", { key, folder });
      if (!read?.untrusted_mail) throw Error("Missing mail");
      nav.show(read, { back: () => nav.show(data, { focusKey: returnKey }) });
    };
    const todo = (d: Todo) => {
      const r = v.add(root, "article", "", "row"), main = v.add(r, "div", "", "grow");
      focus.bind(v, r, `todo:${d.id}`, {
        kind: "todo",
        id: d.id,
        title: d.title,
        ...(d.due ? { due: d.due } : {}),
        ...(d.overdue ? { overdue: true } : {}),
        ...(d.calendar ? { calendar: d.calendar } : {}),
        ...(d.matter?.uid ? { matter_uid: d.matter.uid } : {}),
      });
      const head = v.add(main, "div", "", "card-head");
      v.add(head, "span", d.title, "subject");
      if (lists && d.calendar) v.add(head, "span", d.calendar, "tag");
      const due = d.due ? t(d.overdue ? "Overdue since {0}" : "Due {0}", deadline(d.due)) : "";
      if (due) {
        const tags = v.add(main, "div", "", "tags");
        v.add(tags, "span", due, d.overdue ? "tag warn" : "tag");
      }
      if (d.matter && v.full && !d.done) {
        const matter = d.matter;
        if (matter.next_step) v.add(main, "p", matter.next_step);
        for (const m of items<LinkedMail>(matter.mails)) {
          const label = [m.subject, m.sender].filter(Boolean).join(" · ");
          if (!m.folder) v.add(main, "p", label + " · " + t("Mail location unknown"));
          // Back from the mail returns here; acting on it there keeps this agenda as the way back.
          else {
            const matterMailKey = `agenda:matter-mail:${m.key}`;
            v.button(main, label, () => open(m.key, m.folder!, matterMailKey), "", matterMailKey);
          }
        }
        v.more(main, matter.mails, t("More"), undefined, draw, `agenda:more:matter:${matter.uid}`);
        const q: MatterQuestion | null | undefined = matter.question;
        if (q) ask(v, main, d, q);
      }
      const todoKey = `agenda:todo:${d.id}`;
      const todoLabel = d.title || t("to-do");
      if (d.done) {
        v.state(r, "executed");
        return void v.button(r, t("Undo"), async () => {
          const x = await v.call("act", { action: "undo", set_id: d.done });
          if (x.incomplete) throw new Notice(t("Some of this did not finish. Check the changes before trying again."));
          // the restored to-do has a new revision: the row is only a control again once it is read again
          d.done = d.revision = undefined;
          draw();
          v.failure(x);
          nav.show(await v.call("agenda", { date: data.date, view: week ? "week" : "day" }), { focusKey: todoKey, status: t("To-do restored.") });
        }, "", todoKey, t("{0}: {1}", t("Undo"), todoLabel));
      }
      if (!v.full || d.completable === false || !d.revision) return;
      v.button(r, t("Done"), async () => {
        const x = await v.call("act", { action: "complete_todo", calendar: d.calendar, id: d.id, expected_revision: d.revision });
        // Done only when the server says this change was executed; anything else (a confirmation to give, an
        // unverified outcome) is shown as the change set it is, with the way back to this agenda.
        const c = items(x.calendar)[0];
        if (x.incomplete || c?.state !== "executed") {
          nav.show(x, { back: again(todoKey) });
          return v.failure(x);
        }
        d.done = c.set_id ?? x.set_id;
        draw(undefined, x.tool_error ? undefined : t("To-do marked done."));
        v.failure(x);
      }, "", todoKey, t("{0}: {1}", t("Done"), todoLabel));
    };
    // To-dos the server could not read are counted, never hidden.
    const unreadable = () => {
      if (data.unreadable > 0) v.add(root, "p", t("{0} to-dos could not be read; check the calendar.", data.unreadable), "meta warning");
    };
    const todoList = () => {
      if (!todos.length) return unreadable();
      v.add(root, "h2", t("To-do list")).append(Object.assign(document.createElement("span"), { className: "count", textContent: String(data.todos?.total ?? todos.length) }));
      todos.forEach(todo);
      unreadable();
      v.more(root, data.todos, t("More"), "todos", draw, "agenda:more:todos");
    };
    if (!v.full) {
      v.heading(week ? t("Week") : title(data.date), String(events.length || ""));
      if (!events.length) v.add(root, "p", t("Nothing scheduled"), "meta");
      events.slice(0, 4).forEach(row);
      if (events.length > 4) v.add(root, "p", t("{0} more", events.length - 4), "meta");
      const late = todos.filter((d) => d.overdue).length;
      if (todos.length) {
        const tags = v.add(root, "div", "", "tags");
        v.add(tags, "span", t("{0} to-dos", data.todos?.total ?? todos.length), "tag");
        if (late) v.add(tags, "span", t("{0} overdue", late), "tag warn");
      }
      unreadable();
      // A question with one or two answers is answered where it stands; anything else opens.
      const top = todos.find((d) => !d.done && d.matter?.question && offered(d.matter.question).length > 0 && offered(d.matter.question).length <= 2);
      if (!top) return void v.expand(v.actions(), draw);
      v.add(root, "p", top.title, "subject");
      if (top.matter!.next_step) v.add(root, "p", top.matter!.next_step, "meta");
      return ask(v, root, top, top.matter!.question!);
    }
    // Day or week, and in a day the step to the day before, today or the day after: the calendar's own dates.
    const date = data.date;
    const step = !week && typeof date === "string";
    if (data.week_available || step) {
      const bar = v.actions();
      if (data.week_available) {
        const modes = v.add(bar, "div", "", "segmented");
        for (const [label, view, on] of [[t("Day"), "day", !week], [t("Week"), "week", week]] as const)
          v.button(modes, label, async () => nav.show(await v.call("agenda", { date: data.date, view })), on ? "on" : "", `agenda:view:${view}`)
            .setAttribute("aria-pressed", String(on));
      }
      if (step) {
        const stepper = v.add(bar, "div", "", "segmented apart");
        stepper.setAttribute("role", "group");
        stepper.setAttribute("aria-label", title(date));
        v.button(stepper, "←", async () => nav.show(await v.call("agenda", { date: shiftDate(date, -1), view: "day" })), "", "agenda:day:prev", t("Previous day"));
        v.button(stepper, t("Today"), async () => nav.show(await v.call("agenda", { view: "day" })), "", "agenda:day:today");
        v.button(stepper, "→", async () => nav.show(await v.call("agenda", { date: shiftDate(date, 1), view: "day" })), "", "agenda:day:next", t("Next day"));
      }
    }
    if (!week) {
      v.heading(title(data.date));
      const gaps: Data[] = items(data.free_gaps).sort((a, b) => stamp(a.start) - stamp(b.start));
      const free = (until: number) => {
        while (gaps.length && stamp(gaps[0].start) <= until) {
          const g = gaps.shift()!;
          if (stamp(g.end) - stamp(g.start) >= FREE_GAP) {
            const gap = v.add(root, "div", "", "free");
            v.add(gap, "time", clock(g.start));
            v.add(gap, "span", t("Free until {0}", clock(g.end)), "meta");
          }
        }
      };
      for (const e of events) { if (!allDay(e)) free(stamp(e.start)); row(e); }
      free(Infinity);
      if (!events.length) v.add(root, "p", t("Nothing scheduled"), "meta");
      v.more(root, data.events, t("More"), "events", draw, "agenda:more:events");
      todoList();
      reviews();
      return;
    }
    v.heading(t("Week"));
    for (const [d, list] of days) {
      v.add(root, "h2", title(d));
      list.forEach(row);
    }
    v.more(root, data.events, t("More"), "events", draw, "agenda:more:events");
    todoList();
    reviews();
    } finally {
      v.restoreFocus();
    }
  };
  draw(opts?.focusKey, opts?.status);
}
