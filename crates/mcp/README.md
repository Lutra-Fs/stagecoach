# stagecoach-mcp

The synchronous `Core` owns a mail backend, a Store, and an optional calendar backend.
The HTTP server calls it through `spawn_blocking`. Construct it with
`Core::new(mail, store, folders)`, optionally `with_policy` and `with_calendar`, and
pass `Arc<Core>` to `server::serve`. There is no separate workflow database.

The capability registry defines the schemas, handlers, annotations, code-mode
catalog, and card actions. Model-visible tools are `status`, `search`, `read`,
`agenda`, `changes`, `query`, `act`, and `run`. `apply` and `draft` are app-only.
Read tools have compact output schemas. Tool errors use `isError` results.
`content` is a short summary; `structuredContent` contains the data.

`query` exposes reads only. `run` adds immediate reversible writes and prepares
irreversible writes in the outbox. Inner results and logs stay inside the sandbox;
only the explicit return value reaches the model. `help(name)` provides schemas,
details, and examples. Every write in a run shares its returned `set_id`. Nothing
rolls back when a later call or script fails. The sandbox permits at most 20 write
items and 100 host calls; final responses over 50 KB instruct the caller to aggregate.

Status returns counts, up to five items per group, and group cursors within 20 KB, plus
the configured move-target folders.
Search defaults to 20 items and allows at most 100; its cursor follows the current
search results, not a snapshot. Read returns UTF-8 body chunks with a `part` cursor
and the shared truncation notice. Search, read, agenda, and changes have a 50 KB budget;
display text is clipped and whole items are paged by the shared output module.
`truncated`, `shown`, `total` (null when unknown), `skipped`, and `next`
describe the projection. `next` is an exact tool/arguments pair, repeated in content.
The edge-only `_page` handle walks every remaining field/list branch of a response
snapshot; continuation cards show those slices. Handles are scoped to the Core
instance and authenticated owner, expire after ten minutes, and use a volatile
cache capped at 64 entries and 64 MiB of serialized data accounting. They grant
no write authority and never store data on disk. Repeat a read after expiry; never
replay a write to recover output. Oversized identities are skipped with a count, never shortened.
Core and code-mode host calls retain full display data. Query/run continuations page the captured return value without rerunning scripts.
Backend search cursors are followed after all clipped fields on the current page. Draft bodies allow up to 64 KiB. Status still needs a
complete inbox census to calculate accurate counts.

`changes({set_id})` reads moves, calendar changes, and outbox items in one SQLite
UNION query, ordered newest-first by one global change sequence taken in the same
transaction as each insert (wall-clock seconds cannot order a set whose writes share a
second). `changes({})` pages recent sets and pending references.
`act({action:"undo",set_id})` walks that one order (see below). Calendar changes use
conditional undo snapshots. Uncertain outcomes stop automatic replay. Set membership and
move labels are written with the original intent.

Outbox states are a typed enum (`pending`, `sending`, `confirmed`, `unverified`,
`discarded`, `rejected`, `saving`, `saved`, `deleting`, `deleted`; `expired` is a read-time
view of a lapsed pending row, never stored). Every transition is checked in one place in
the store — the atomic claim (`pending` → `sending`/`discarded`, comparing subject, token
hash and expiry) and each compare-and-set finish — and a state the enum cannot represent is
refused by the schema itself.

Pending items retain the creating JWT subject, immutable displayed content, a
creation-time random capability, its hash, and a 15-minute expiry. The capability
is private payload material; only card result metadata or protocol confirmation
state exposes it to the client. Edits discard the old item and create a new one.
An atomic claim compares subject, hash, state, and expiry before submitting any
send or attendee calendar write. A crash after claim stays `sending`; failures stay
`unverified`. Neither is replayed. Only the successful confirmation path passes
`confirmed=true` into calendar writes. ETags, private source snapshots, and
uncertain-result handling remain enforced by the backend and store.

The one card resource is `ui://stagecoach/card.html` with
`text/html;profile=mcp-app`. It renders by structured content and refreshes via
tools. Tokens are in `_meta.card_tokens`, indexed by pending ID, never in content
or model context. The card bundle has no external domains and is under 60 KB.

rmcp 3.10 serves stateless 2026-07-28 requests, discovery, request capabilities,
and standard method/name headers. Tool/resource lists have stable order and
public one-hour cache metadata. Legacy 2025-11-25 and 2025-06-18 clients retain
transport sessions and initialize. Business state is always an explicit durable
handle. No-Apps clients advertising form elicitation receive one confirmation at
a time: MRTR `input_required` with an authenticated outbox handle for modern
clients, `elicitation/create` for legacy clients. Hosts without either capability
can inspect pending items and open them in an Apps or elicitation-capable host.

`allowed_subjects` is a required list. `allowed_hosts` and `public_base_url` default
to the resource URL; `jwks_url` defaults to issuer discovery, with issuer validation
and redirects disabled. JWT verification checks signature, issuer, audience, and
subject. The outer Host gate protects both MCP and public discovery routes.

Validation uses fake mail/calendar backends and local HTTP fixtures only:
`CARGO_BUILD_JOBS=1 cargo test --workspace`, `npm run build --prefix web`, and
`npm test --prefix web`. No test sends real mail or changes a real calendar.

A run retains `incomplete:true` when a write fails or returns an uncertain result,
even if JavaScript catches the error or ignores the result. HTTP marks all incomplete outcomes, including direct act/draft/apply results,
as errors and states the uncertainty in the model-facing summary. Inspect its set before retrying. Large pending sets return
references; use `changes({set_id,pending_id})` to review one complete proposal
and obtain its normal card or protocol confirmation flow.

Set undo is one walk over the set's records in creation order (newest first), so
kinds interleave correctly by construction: a draft that was saved and then moved is
restored before it is deleted. Executed moves and applied calendar changes are reversed,
saved drafts are deleted, still-pending confirmations are discarded (they can no longer
be confirmed), already-undone items are skipped as no-ops, and a final-but-irreversible
item (a send that went out, an attendee write) is reported in `undo_note` without stopping
the walk. The first item whose outcome cannot be established — an unverified move, a
mid-flight save or send, an unfinished calendar change — stops the walk and leaves the
rest untouched; its reason is this call's `undo_note`, never a stored field. The walk
counts actionable reversals toward the 20-operation cap; discarded, terminal or
already-undone history does not consume that capacity.

Tool outcomes carry `ok` for this invocation and a `view` discriminant for the card.
Every card result and continuation also carries `seq` at the top of `structuredContent`:
epoch milliseconds made strictly increasing in the process, so an older card of the same
kind can mark itself read-only; a retry re-delivers a cached page with the seq it was made
with. `status` and `agenda` are global entry points (`title`, `_meta.ui.resourceUri`,
`_meta["openai/ui"].entrypoints`) and open with `{}`. `changes({})` lists recent sets as
`{set_id, label, at}` — one function composes each label from the typed set contents, and
`at` is the epoch seconds of the set's last item. Labels state the actual outcome, not the
intention: moves are summarized per mail (a mail archived then moved on is one mail in its
final place; a reversal says "moved back"; an interrupted or unverified move says "outcome
unverified" instead of losing the label), a mixed-destination batch is described per
destination, an interrupted or unverified calendar write or draft/save/send says so, a
refused one is said as refused, and waiting sends/events are named from the stored payload
through the module that wrote it. A clipped set label follows the shared truncation
contract: the outcome carries `truncated`/`next` and the authoritative snapshot continues
it. `status`, `search` and `read` carry
`folders`: the configured move targets from one source, never the backend's mailbox list.
A successful changes read stays successful when its history contains rejected or
uncertain items. Reply composition takes a durable key and folder; the server
resolves and validates the original envelope before using its subject and sender.
Presentation headers are never inputs to reply writes.

Move items reuse the core record and add a typed `outcome`: done, skipped, refused,
or uncertain. Already-moved and missing mail do not stop a batch. The original
record state remains available for protective-log and undo semantics. A refusal
reason belongs only to the call that produced it, in both response channels.
Confirmation errors are not written to outbox results; later reads show states
without replaying past failure prose.
