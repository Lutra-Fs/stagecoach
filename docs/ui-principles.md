# UI principles (binding for every card change)

Derived 2026-11-17 from the two hosts' own guidance, read in full:
Claude — `claude.com/docs/connectors/building/mcp-apps/` (`design-guidelines`, `display-modes`, `entry-points`,
`app-tools`, `send-messages`, `instance-supersession`); ChatGPT — `developers.openai.com/apps-sdk/concepts/ui-guidelines`.
Where the two agree the rule is stated once; host-specific points are marked.

## 1. The card is part of the conversation, not an app beside it

- UI exists only where a person must **inspect, compare, select, confirm or undo** structured things. Anything that
  needs language (writing a reply, "find the one from the bank", "move these to next week") is said to the model.
- No chat box, no search box, no free-text composer in the card. Text entry in the card is limited to a quick
  correction of something already drafted (both hosts allow inline edits; neither wants a second composer).
- The model's text after a card never repeats the card; the card never explains what the model will say.
- Text-only hosts get the same facts in `content`. The card is never the only place a fact appears.

## 2. Inline is a summary; full screen is the workspace

One bundle, two layouts, chosen from the **container size the host reports**, not from the mode name (Claude's side
panel reports `fullscreen` at 320 px).

- **Inline card**: fits its content, no inner scrolling, no tabs or drill-ins, at most two actions at the bottom (one
  primary), about five data points, no menus/dropdowns/popovers (they are clipped). It answers "what is the state
  and what is the one thing I would do next", plus a way to expand.
- **Full screen / side panel**: lists, reading, week view, review of a change set. The host's composer stays on top:
  the view must keep working while the person talks to the model, and nothing floats.
- Expanding is always the person's act (hosts refuse a fullscreen request without a click). Declare
  `availableDisplayModes: ["inline","fullscreen"]`; show an expand control only when the host offers fullscreen.
- No carousel and no picture-in-picture: mail and events are rows, not picture cards, and nothing here is live.

## 3. Openable without asking

`status` and `agenda` are global entry points (`_meta["openai/ui"].entrypoints`, plus `_meta.ui.resourceUri`). A view
opened this way has no request and no conversation: every input optional, `{}` gives a useful start, and a value the
model filled in is never proof of the person's choice.

## 4. The server holds the truth; a card is a view of one moment

- A card restarts from its HTML whenever the host remounts it. Nothing that matters lives only in the card: pending
  confirmations, drafts, undo state are server records the card re-reads.
- Each tool call mounts a new card; old ones stay in the transcript. An older card is a record, not a control: once
  a newer view of the same thing exists it shows itself as out of date and stops writing to model context. Writes
  from any card remain safe regardless, because the server checks state and tokens on every call.
- Irreversible actions (send, delete, invitations) are confirmed on a card, one item at a time, and the card says
  that it cannot be undone. Reversible actions run directly and offer undo. The card never decides whether a call
  succeeded by inspecting fields; it renders the typed outcome the server returns.

## 5. Three channels to the model, each for one thing

- `callServerTool`: the person acts on data (archive, confirm, undo, open). No prompt is shown; the server is the
  authority.
- `updateModelContext`: what is selected or open right now, as durable ids plus subjects, so "reply to this one"
  works. Never bodies, never tokens.
- `sendMessage`: only from a click, only as a sentence the person could have typed and can read before it is sent
  (Claude asks or puts it in the message box; ≤ 8,000 characters). Used for hand-offs that need the model, such as
  "Draft a reply to …".
- App tools (Claude can change the open view) are not used until a concrete need appears; availability is limited.

## 6. Look like the host

- Colours, font, sizes, weights, radii and border widths come from host variables with fallbacks; no hard-coded
  colour outside the fallback palette, no custom font, no gradients, no logo in the card. Light and dark both
  tested. Three text sizes (heading, body, caption), two weights.
- Root padding honours `safeAreaInsets` and follows context changes; nothing interactive touches an edge.
- Works from 320 px with no horizontal scroll; tap targets at least 44 px on touch; one clear order per block:
  headline, supporting text, action.
- While a result is on its way show a skeleton shaped like the view, not a spinner and not a blank card.
- WCAG AA contrast, full keyboard use, visible focus, status changes announced; all remote text is rendered as text.

## 7. Words

Everything visible is translated (en, zh) from one table. No internal identifiers, raw state names or server jargon
on screen: say what happened, to what, and when. An error says what the person can do next; a local mistake (wrong
selection) is prevented by disabling the control and saying why, not reported as a failure.

## Checklist for a card change

Inline fixture: no inner scrollbar, ≤ 2 actions, no `<select>`. Full fixture at 320 px and with safe-area insets.
Light en and dark zh screenshots. Opens from `{}`. Reload in the middle of a pending confirmation loses nothing.
An older card of the same kind goes read-only. Bundle ≤ 60 KB, no network.
