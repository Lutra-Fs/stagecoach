import type { AgendaEvent } from "./wire";
/** Wire shapes follow crates/mcp/src/output: a list is a page, `next` is a ready call. */
export const page = (items: unknown[], next?: unknown) => ({ items, shown: items.length, truncated: !!next, ...(next ? { next } : {}) });
const env = (n: number, subject: string, from_name: string, date: string, folder = "INBOX") => ({
  key: `<msg-${n}@example.test>`, folder, subject, from_name,
  from_addr: `${from_name.toLowerCase().replace(/\W+/g, ".")}@example.test`, date, seen: false, flagged: false, has_attachment: n % 2 === 0,
});
export const envelope = env(1, "A quick decision on Friday", "Alex Chen", "2026-11-15T09:12:00Z");
export const mailFixture = {
  view: "status", inbox_total: 14, needs_you: 7,
  counts: { todos: 3, waiting: 2, unsure: 8, unjudgeable: 1 },
  decisions: { todos: 3, unsure: 2, unjudgeable: 1, pending_confirmations: 1 },
  folders: ["Work", "Receipts", "Travel"],
  pending: [{ pending_id: "pending-1", set_id: "draft-1", expires_at: Math.floor(Date.now() / 1000) + 600 }],
  groups: {
  todos: page([
    { ...envelope, reason: "Asks you to choose a date" },
    { ...env(2, "Lease renewal: signature needed by 30 November", "Harbour Property", "2026-11-14T02:30:00Z"), reason: "Needs a signature" },
    { ...env(3, "Parent-teacher interview booking closes Wednesday", "Northside High", "2026-11-13T22:05:00Z"), reason: "Deadline this week" },
  ]),
  waiting: page([
    { ...env(4, "Re: Quote for the kitchen bench", "Mika Joinery", "2026-11-12T05:00:00Z"), reason: "You asked; no answer yet" },
    { ...env(5, "Re: Refund for order 88213", "Parcel Support", "2026-11-10T05:00:00Z"), reason: "" },
  ]),
  unsure: page([
    { ...env(6, "Your statement is ready", "Community Bank", "2026-11-15T19:00:00Z"), reason: "", suggestion: { action: "archive" } },
    { ...env(7, "Changes to our terms from 1 December and what they mean for your account", "Streamly", "2026-11-11T19:00:00Z"), reason: "" },
  ], { tool: "status", args: { _page: "fixture-unsure" } }),
  unjudgeable: page([{ ...env(8, "November statement", "Alex Chen", "2025-11-09T19:00:00Z"), reason: "The attachment could not be read" }]),
  },
};
/** A status with an event candidate to review: the deck's second stop, and an open matter question answered where it stands. */
export const question = {
  uid: "matter-1", title: "Invoice for November", next_step: "Check the amount before paying.",
  question: { id: "q1", text: "You replied: is this step done?", answers: ["wait", "keep_open"] },
  mail: { key: "invoice@example.test", folder: "Inbox", subject: "Invoice for November", sender: "billing@example.test" },
};
export const deckFixture = {
  ...mailFixture, inbox_total: 30, needs_you: 9, todo_available: true,
  counts: { todos: 3, event_reviews: 1, waiting: 2, unsure: 8, unjudgeable: 1, pending_classification: 5 },
  decisions: { todos: 3, event_reviews: 1, unsure: 2, unjudgeable: 1, pending_confirmations: 1, open_questions: 1 },
  open_questions: [question],
  groups: {
    ...mailFixture.groups,
    todos: page([
      { ...envelope, reason: "Asks you to choose a date", suggestion: { action: "todo", reason: "Asks you to choose a date" } },
      ...mailFixture.groups.todos.items.slice(1),
    ]),
    event_reviews: page([{
      ...env(9, "Your appointment on Thursday", "Clinic", "2026-11-15T08:00:00Z"),
      reason: "Rescheduled event: Dentist at 2026-11-18T03:00:00Z",
      review: { title: "Dentist", start: "2026-11-18T03:00:00Z", reason: "reschedule", more: 0 },
    }]),
  },
};
export const readFixture = {
  view: "read",
  untrusted_mail: {
    headers: envelope,
    body_text: "Hi,\n\nCould you confirm whether Friday or Monday suits you better for the review? Either works on our side, we only need to book the room by Wednesday.\n\nIf Friday, 10:00 would be ideal.\n\nThanks,\nAlex",
    attachment_names: ["agenda.pdf", "floor-plan.png"],
  },
};
export const moveFixture = {
  set_id: "moves:01JD5Q",
  incomplete: false,
  view: "changes",
  changes: page([1, 2, 3].map((id) => ({
    id, set_id: "moves:01JD5Q", key: `<msg-${id}@example.test>`, label: ["A quick decision on Friday", "Lease renewal: signature needed by 30 November", "Your statement is ready"][id - 1],
    from: "INBOX", to: "Archive", via: "act", state: id === 3 ? "unverified" : "executed", undone_by: null, reverses: null, at: 1794800000,
  }))),
  calendar: page([{
    set_id: "moves:01JD5Q", kind: "calendar_change", subject: "Review with Alex", change_id: 9, calendar: "Work", operation: "create",
    mutation: null, rejected: false, undone_by: null, undo_available: true, incomplete: false, undo_instructions: "",
  }]),
  items: page([]),
};
export const recentFixture = {
  view: "changes", changes: page([]), calendar: page([]), items: page([]),
  sets: page([
    { set_id: "local-01jd5q", label: "3 mails archived", at: 1794800000 },
    { set_id: "events-01jd4a", label: "Review with Alex added", at: 1794700000 },
    { set_id: "matters-01jd3z", label: null, at: null },
  ]),
  pending: page([{ pending_id: "pending-1", set_id: "draft-1", expires_at: Math.floor(Date.now() / 1000) + 600 }]),
  instructions: "",
};
export const pendingFixture = {
  state: "pending", kind: "mail", set_id: "draft-1", pending_id: "pending-1", card_token: "test-card-token",
  to: "Alex Chen <alex.chen@example.test>", subject: "Re: A quick decision on Friday",
  body: "Hi Alex,\n\nFriday at 10:00 works for me. See you then.\n\nMorgan",
  expires_at: Math.floor(Date.now() / 1000) + 840, confirmation_available: true, editable: true, incomplete: false, instructions: "",
};
export const uncertainFixture = { ...pendingFixture, state: "unverified", pending_id: "pending-2", set_id: "draft-2", card_token: undefined };
const event = (id: number, title: string, start: string, end: string, more: Partial<AgendaEvent> = {}): AgendaEvent => ({
  id: `event-${id}`, calendar: "Personal", title, start, end, place: null, description: null, attendees: [], busy: true, ...more,
});
export const agendaFixture = {
  configured: true, date: "2026-11-16", time_zone: "Australia/Sydney",
  day_start: "2026-11-15T13:00:00Z", day_end: "2026-11-16T13:00:00Z", week_available: true,
  view: "agenda",
  events: page([
    event(1, "Project catch-up", "2026-11-15T23:00:00Z", "2026-11-16T00:00:00Z", { place: "Meeting room 2", calendar: "Work" }),
    event(2, "Dentist", "2026-11-16T04:30:00Z", "2026-11-16T05:15:00Z", { place: "Harbour Dental" }),
    event(3, "Rates due", "2026-11-16", "2026-11-17"),
  ]),
  free_gaps: page([
    { start: "2026-11-15T22:00:00Z", end: "2026-11-15T23:00:00Z" },
    { start: "2026-11-16T00:00:00Z", end: "2026-11-16T04:30:00Z" },
  ]),
};
export const weekFixture = {
  ...agendaFixture, day_end: "2026-11-22T13:00:00Z", free_gaps: page([]),
  events: page([
    ...agendaFixture.events.items,
    event(4, "Swim squad", "2026-11-17T06:30:00Z", "2026-11-17T07:30:00Z"),
    event(5, "Team planning", "2026-11-18T23:00:00Z", "2026-11-19T01:00:00Z", { calendar: "Work", place: "Level 3" }),
    event(6, "Dinner with Sam", "2026-11-20T08:00:00Z", "2026-11-20T10:00:00Z"),
  ]),
};
/** An agenda with an event candidate from mail that waits for review. */
export const reviewFixture = {
  ...agendaFixture,
  event_reviews: page([{
    key: "booking@example.test", folder: "Inbox", subject: "Your appointment on Thursday", sender: "clinic@example.test",
    title: "Dentist", start: "2026-11-18T03:00:00Z", reason: "reschedule", change: "reschedule",
  }]),
};
const todo = (id: number, title: string, more = {}) => ({
  id: `todo-${id}.ics`, calendar: "todo", title, status: "NEEDS-ACTION", overdue: false, revision: `"r${id}"`, completable: true, next: null, ...more,
});
/** A day with open to-dos beside its events: one overdue, one due today, one recurring (read-only). */
export const todoFixture = {
  ...agendaFixture,
  todos: page([
    todo(1, "Pay the invoice", { due: "2026-11-10", overdue: true }),
    todo(2, "Book the car service", { due: "2026-11-16T06:00:00Z" }),
    todo(3, "Water the plants", { completable: false }),
  ]),
};
export const matterFixture = {
  ...agendaFixture,
  todos: page([{ ...todo(1, "Pay the invoice", {}), matter: {
    uid:"matter-1", next_step:"Check the amount before paying.",
    question:{ id:"q1", text:"You replied: is this step done?", answers:["wait","keep_open"] },
    mails:page([{ key:"invoice@example.test", folder:"Inbox", subject:"Invoice for November", sender:"billing@example.test" }]),
  }}]),
};
