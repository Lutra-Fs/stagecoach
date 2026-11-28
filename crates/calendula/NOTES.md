# Calendula transport and safe writes

Targets `/opt/stagecoach/tools/bin/calendula`, v0.2.0 + master,
revision `69ff1e5b1c6a5ed0f60fa805c7c4ab6e84a95f0b`. Commands pin
`--json --log-level=off --backend=caldav --account=<configured account>`.
The older v0.1 grammar is not supported. No real calendar mutation was run.

## To-dos (VTODO)

VEVENT and VTODO are one item type (`Event.component`): shared storage, identity,
conditional writes, snapshots, undo and change sets. Reads of a VTODO go through the
component-agnostic `item` family — `event read` is VEVENT-only by upstream design, so
`get_object` falls back to `item read` when the structured projection is empty. The whole
VTODO is parsed from the raw iCalendar (UID, SUMMARY, DUE, STATUS, COMPLETED, PRIORITY,
organizer, attendees); `CalendarItem.contents` arrives as a JSON byte array.

- `todos(calendar)` is a complete census: `item list --page-size=0` (the unpaginated form;
  a `nextPage` is an error, never a silent truncation), filtered to objects holding a
  VTODO. There is no object-count cap: a calendar of many events and few to-dos is
  ordinary, and the 16 MiB subprocess stream cap is the hard bound on one response. No server-side date filter is sent: the CalDAV comp-filter couples a
time-range to the component kind and RFC 4791 defines overlap against a component's own
  start/end, which a to-do without them would fail for the wrong reason. The caller filters
  by due and status.
- The renderer and the census work on logical (unfolded) content lines: component kinds,
  `BEGIN:`/`END:` and replaced property names are matched after RFC 5545 3.1 unfolding,
  so a folded `BEGIN:VTO\r\n DO` or `SUM\r\n MARY` behaves exactly as the parser reads
  it. Each untouched logical line keeps its original physical bytes, line ending and
  folding (spans are sliced from the seed, terminators included); only generated
  property lines are folded, continuations prefixed with one space.
- Reads accept a master plus its RECURRENCE-ID overrides (same UID): the object parses to
  its master, marked recurring and read-only, and `get_object` carries the whole series
  through the shared contract. Unrelated multi-VTODO objects refuse on read too.
- Writes use the same `item create/update --if-match`/`delete` grammar as event updates,
  with the same revision gates, read-back verification (whole-source equality),
  snapshots and undo, and the same one-component-per-object write gate (a series is
  refused).
- `todos()` returns `Census { todos, unreadable }`: an item that cannot be read is
  counted by server object id, never silently dropped, and never fails the census or the
  agenda; the agenda reports the aggregate as `unreadable` and its content text says so. Completing a to-do is an update of STATUS (+ COMPLETED, which the
  adapter requires to be a UTC whole-second date-time and renders as `YYYYMMDDTHHMMSSZ`).
  DUE date-times are read as iCalendar stamps and carried as RFC 3339 with explicit
  offsets. A floating stamp (no `Z`, no offset) is local time in the calendar's configured
  timezone (RFC 5545: a floating time is local to the observer, and this observer is the
  calendar the item lives in); a TZID on the line wins over the calendar zone, an unknown
  zone or an ambiguous/nonexistent local time refuses that one item, and an explicit
  offset beside a TZID is the value's own marker. A VTODO's DTSTART is validated the same
  way and dropped (a to-do occupies no time). A write that does not change the due keeps
  the original DUE line byte-for-byte in whatever shape it arrived; the line is
  regenerated only when the due changed, appeared or was cleared. Every date-time is canonicalized to UTC RFC 3339
  on both write and read, so `Z`, `+00:00` and zoned spellings of one instant compare
  equal and a normal completion reads back Applied; fractional seconds stay refused. Recurring to-dos (RRULE/RDATE/EXRULE/RECURRENCE-ID)
  are read-only, as recurring events are.
- A to-do occupies no time: `busy` is false, TRANSP/start/end are refused on writes and
  never rendered, and `time::busy_events` skips non-event components.

## Verified upstream contract

Generated upstream schemas are not stored; adapter tests use recorded fixtures. Read-only source inspection
used the installed checkout at `~/.cargo/git/checkouts/calendula-*/69ff1e5` and
its io-webdav 0.8.0 dependency; no upstream files were changed.

- `calendar list` returns calendar id/name. `caldav list --json` additionally returns each
  calendar's accepted component kinds (`components`, RFC 4791 5.2.3); the adapter prefers
  that listing and falls back to the unified one, carrying `components: None` then, so
  nothing is filtered on a backend that does not report them. Reads use
  `Calendar::accepts`: unknown or unrestricted accepts everything, otherwise the to-do
  census runs only where VTODO is accepted and event reads skip calendars without VEVENT. Calendula does not supply calendar
  timezone metadata; the explicitly configured IANA zone is the fallback.
- `event list --calendar=<id> --from=<date> --to=<date>` returns structured rows
  and `nextPage`. Date windows expand recurrence in upstream. The adapter widens
  dates to cover offsets, then filters absolute overlap. It rejects pagination,
  unresolved timezones, more than 1,000 events or more than 100 calendars.
- `event read --calendar=<id> -- <object-id>` returns `{contents, events}`:
  the raw iCalendar and every component, including series overrides. Each row
  includes the same server ETag. `item read` also returns raw contents and ETag.
- `event create --calendar=<id> -- <ical>` retains UID. CalDAV `create_item`
  derives a candidate resource name and delegates to io-webdav's create, which
  sends **If-None-Match: \***. The receipt's id wins if the server relocates it.
  Duplicate-resource and duplicate-UID failures never trigger a rename or retry.
- `item update --calendar=<id> --if-match=<etag> -- <object-id> <ical>` replaces
  the complete private source. This deliberately uses **item update**: event
  update rewrites DTSTAMP, which prevents lossless restoration. Both share the
  same conditional CalDAV update implementation. The extra item-update schema
  is included.
- `event delete --calendar=<id> --if-match=<etag> -- <object-id>` deletes at the
  revision read. The adapter never omits the gate and refuses weak, wildcard,
  missing or multiple ETags.

The source confirms a receipt discrepancy: create/update mark `queued` with
`#[serde(skip)]`; delete serializes it. An absent queued field is accepted only
because this adapter pins synchronous **CalDAV**, never pimdir. An explicit true
is always `Queued`, with no read-back or undo. Other backends are not supported.

CalDAV failures do not have the stable codes provided by pimdir. The adapter
matches the pinned io-webdav error-chain prefixes `WebDAV server returned HTTP
412` and `WebDAV collection already holds a resource with the same UID (HTTP `,
as well as stable `precondition-failed`/`item-duplicate` codes when present.
404 is recognized only by the anchored io-webdav message. Unknown failures are
sanitized; after a mutation command they become Unconfirmed, never a blind retry.
A changed upstream diagnostic may produce Unconfirmed rather than Conflict; it
cannot cause an overwrite or automatic retry. No private stderr/argv is echoed.

## Identities, reads and source handling

`Event.id` is the server object id. `uid` is the iCalendar identity;
`recurrence_id` identifies an override/occurrence within that object. The model
also maps recurring, timezone, organizer/name, sequence, status, transparency,
attendees/PARTSTAT, and busy state from structured rows. All-day timezone uses
the configured fallback. Fields already resolved by upstream are not reparsed
from iCalendar. `calendar.object` returns all components and their relation;
`calendar.get` requires a single component. Neither exposes raw source.

`calendar.events` can show expanded recurrence rows. Agenda/free-busy still
conservatively refuse recurring availability rather than assert complete free
slots; recurrence editing and any single override remain refused.

New events and normal updates render the supplied scalar fields. Updates preserve
unknown properties, calendar timezone components and nested alarms. Text is
escaped and lines are folded on UTF-8 boundaries. Titles, descriptions, locations
and organizer names normalize CRLF and lone CR to LF before previews, protective
snapshots and rendering. Fractional-second timestamps are refused before a write
intent; the adapter also checks precision for direct calls. All-day writes must
name the adapter's configured timezone. A mismatch is a definite pre-write refusal,
so any workflow intent is rejected and does not block subsequent writes. These
rules apply equally to ordinary and confirmed attendee mutations. Private source validation
rejects unconfirmed attendees, recurrence properties, scheduling METHODs and multiple
components even if structured metadata claims otherwise. Confirmed writes require the
private source's attendee addresses/PARTSTAT to match the displayed Event. Unchanged
attendee lines retain unknown parameters; edited lists are rendered from structured
fields with control-character and participation-status validation. Undo restores the saved
raw source, not a reserialization of the public Event. Upstream reads decode
invalid UTF-8 lossily; this adapter does not claim byte preservation of invalid
UTF-8 supplied by a server.

## Durable changes and undo

`writes::execute` holds the shared Store lock across authorization, whole-object
read, durable intent, mutation and verification. Schema v5 adds a protective
`calendar_changes` table to the existing SQLite database (FULL synchronous/WAL).
Snapshots explicitly serialize private source separately from Event, whose
source remains skipped in JSON and schemas. The four documented Store methods
begin/finish/read/list calendar changes fail closed on stores without support.
This table belongs in the same protective database backup as moves and undo marks.

- Create is confirmed only after receipt-id read-back, a strong ETag and complete
  source equality (allowing only line endings/folding). Undo is gated deletion.
  A server that rewrites or reorders properties may therefore produce Unconfirmed
  even after applying the change; dedicated live-calendar acceptance must check this.
- Update checks the original revision and invitation/recurrence guards, saves
  the original source, conditionally replaces it, and verifies the whole source
  after writing. Undo replaces the object with its saved original at the ETag
  of the confirmed result. Unknown-property races cannot become undo targets.
- Delete saves the original source before the command and verifies absence after
  the synchronous receipt. Undo conditionally creates a **new server object with
  the same UID**; the server may reuse the old resource name. The returned change
  says this explicitly. Its own undo is gated cleanup of the newly created object.
- Every undo reserves the original change atomically; successful reversal and the
  original's undone marker commit together. A rejected conflict releases the
  reservation. Definite pre-mutation errors also reject the intent and release any
  undo reservation, preserving the original service/refusal/conflict error.
  Queued/uncertain reversals keep it reserved.

An interrupted call leaves a durable intent; queued receipts, unknown command
outcomes and failed/mismatched read-backs remain not-yet-confirmed. They have no
undo and block further writes to that calendar. `calendar.changes` exposes their
ids and state without private snapshots. There is deliberately no automatic
replay or promotion from a later matching read: without a write revision receipt,
that cannot establish ownership of intervening changes. Operator inspection of
the server and protective log is required for those outcomes. Queued-provider
reconciliation is not advertised; the production adapter only selects CalDAV.

MCP registers create/update/remove/undo as conditional own-event operations. Writes
with current or proposed attendees prepare a durable single-use confirmation outside
run, including attendee removal and invitation deletion. `CalendarBackend` adds
explicit default-unsupported create_confirmed/update_confirmed/delete_confirmed methods;
only the confirmed callback invokes them. The adapter keeps revision and source guards
on both paths. `writes::preview` performs preflight without an intent or remote write;
`execute_confirmed` rechecks under the shared Store lock and never supplies undo for
attendee actions. Run refuses these actions before creating a pending item.
Deletion is named `calendar.remove` in both MCP and code mode because the frozen
sandbox declaration generator rejects the reserved identifier `calendar.delete`.
This is a naming adaptation only; delete and undo semantics are unchanged.
The existing run change set retains returned durable change ids and per-change
undo instructions, including partial and uncertain outcomes. Agenda's editing
flag remains false because the card has no calendar editor wired to these tools.

## Fixtures and operator acceptance

The checked-in fixtures use invented identifiers, calendar labels and event data.

`tests/live_writes.sh <calendar-id>` checks the exact calendar id has a name
starting with `stagecoach-test`, uses the CalDAV account named by
`STAGECOACH_CALENDULA_ACCOUNT` (default `example`) and scopes every operation.
It performs create → full-source `item update` → delete → undo-delete → conditional
cleanup, adopting receipt ids and stopping on queued/uncertain outcomes. It verifies
the requested title and full source after create/update/restore, requires a strong
ETag, and verifies explicit 404 absence after each delete. Its fake actually stores
replacements and advances revisions; negative cases cover no-op updates, rewritten
source, concurrent edits, failed absence reads and objects still present after delete. The script's fake-executable
integration tests never contact an account. Run it only on a dedicated test calendar you control. Live write acceptance remains an
operator task, not a claim made by the offline tests.

## Review corrections

Read-back compares absent and empty optional descriptions/locations canonically,
matching the structured row projection. Complete-source verification still applies,
so this does not authorize differences in stored iCalendar. Command-runner tests now
exercise this through durable create/update, persisted undo and a subsequent write.

The calendar table is part of the single version-1 schema. Older schemas are refused with
“recreate the database”; there is no upgrade path. Preserve a consistent backup
before the approved pre-cutover reset to a fresh database.

Round-two review clarified the mutation error boundary: CalendarBackend mutation
methods return Err only for a definite failure without applied/queued effects;
once a mutation command may have taken effect, they must return Unconfirmed.
The workflow records every Err as rejected instead of manufacturing uncertainty
for a failed second preflight read. The adapter compares the fetched revision
before checking attendees, so an invitation added at a newer revision is Conflict.
Command-runner/store regressions cover update/delete and undo-create/undo-update
with service failure, disappearance, changed-revision attendees and same-revision
attendee refusal. They verify rejected state, independent follow-up writes, and
successful retry of the released undo reservation. Separate durable adapter tests
retain blocking behavior for command-outcome and post-command read-back uncertainty.

Wave 5b fixes the latest review's first-preflight ordering too: compare the whole
object's ETag before checking current attendees, recurrence or source. Tests cross
update/delete/undo-create/undo-update with stale and matching revisions and unsafe
contents. A stale object is Conflict; unsafe contents at the expected revision remain
a refusal. Protective-storage errors are Service, so post-mutation storage uncertainty
cannot appear as a definite rejection in the confirmation result.
