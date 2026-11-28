# Stagecoach card

Run `npm run build` and `npm test` in this directory. The build embeds TypeScript
and CSS in `dist/card.html` and generates a local fixture preview. The Rust server
serves this one bundle as `ui://stagecoach/card.html`. The budget is 60 KB.

The renderer selects mail, agenda, or changes from `structuredContent`. All remote
text is rendered as text nodes. The bridge uses the MCP Apps protocol; its tests
check compatibility against the official SDK. No external fonts, images, network
calls, or CSP domains are needed.

Mail uses `status`, `read`, `act`, and app-only `draft`. Selection sends only durable
keys and subjects to model context. Moves send `folder` and keys; undo sends a
`set_id`. The Undo batch button restores all affected rows and updates their
cached source folders from successful reversal records. Unverified reversals never claim restoration. Reply saves cannot be
repeated automatically after a missing or uncertain response.

Changes displays a set's moves, calendar changes, drafts, and pending actions.
Without a set it lists recent sets. Oversized pending sets offer per-item Review
buttons using `changes({set_id,pending_id})`. Refresh calls `changes`, and undo calls
`act({action:"undo",set_id})`. Pending actions take their token from
`_meta.card_tokens[pending_id]`. Confirm/discard/edit calls app-only `apply` and
refreshes the set. Edits replace pending rows and their tokens. No token or mail
body enters model context. Calendar previews show before/proposed details and
attendees; the agenda has no editor and refreshes Week via `agenda`.

Buttons disable while requests are outstanding. The server remains responsible
for authorization, conditional writes, expiry, and single-use claims. Tests use a
fake bridge and JSDOM, never a mailbox or calendar service.

Navigation and inline mail reads use the common outcome renderer, including its
truncation notice and Continue control. Continue submits the exact server-provided
tool/arguments pair; the card never constructs or edits snapshot handles.
