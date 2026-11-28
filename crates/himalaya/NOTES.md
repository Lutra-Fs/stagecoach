# Himalaya adapter contract

Target: `/opt/stagecoach/tools/bin/himalaya`, reporting 2.2.1 + master,
revision `d70fb8d11cf9d7d66b1cda8f2e8bb5270acd0da2`, inspected 2026-11-15.
The 2.1 grammar and MIME-tree response are no longer supported.

Build an isolated installation:

```sh
cargo install --locked --git https://github.com/pimalaya/himalaya --rev d70fb8d11cf9d7d66b1cda8f2e8bb5270acd0da2 --root /path/to/stagecoach-tools
```

Set `[himalaya].binary` to `/path/to/stagecoach-tools/bin/himalaya`. A bare binary
name still resolves through PATH; the example config selects the pinned
binary explicitly. Account selection and the 90-second default timeout are unchanged.

## Schemas and grammar

Generated upstream schemas are not stored: the adapter tests use recorded fixtures.

Read `--help` for the binary, `json-schema`, `repl`, and all five commands above.
Also inspected the installed Cargo source checkout for REPL framing and cursor
semantics. No live write command was executed; only move help/schema were read.

Global options are `--json --log-level=off --backend=imap`, plus optional
`--account=<name>`. IMAP is pinned because the frozen location contract uses
per-folder identifiers.

- `envelope list --mailbox=<folder> --has-attachment --page-size N --page 1`:
  returns `{envelopes, errors, nextPage, total}`. Upstream accepts subsequent
  pages via `--page-token <nextPage>`, but this adapter never combines those
  offset pages for a census. Rows use `messageId`, `hasAttachment`,
  `inReplyTo`, `size`, `id`, `flags`, `from`, `to`, `date`, and `subject`.
- `envelope search` accepts the same listing options followed by `-- <query>`.
  The entire DSL remains one literal argument. The new grammar includes
  `message-id`, `cc`, `bcc`, `address`, and `attachment`; unsupported clauses
  fail with `search-unsupported`. Search's total is null. Zero limit makes no call.
- `message read --mailbox=<folder> -- <id>`: **never pass `--seen`**. The help
  explicitly says the default leaves flags alone. The response has decoded
  `headers`, nullable `text` and `html`, and leaf `parts` with string IDs, roles,
  MIME types, filenames, sizes and optional content ID/charset/method. Prefer
  plain text; render HTML with html2text when plain text is absent. Attachment
  and inline parts expose metadata with `text: None`; no attachment download
  or interpretation is attempted.
  The same read supplies `headers.inReplyTo` and `headers.references` as arrays of
  message IDs. Both use the envelope Message-ID normalizer. Missing headers give
  empty lists. When present, the header container must be an object. Malformed
  ID strings are skipped without a fallback hash or extra call.
- `message move --from=<folder> --to=<folder> -- <id>`: require a response with
  `count: 1`, `queued: false`, and no item errors. This acknowledges the command;
  the mover must still verify the location. Missing/partial acknowledgement is
  an error, never a reason to replay a move automatically.
- `mailbox list`: returns `{mailboxes, errors}`; return each mailbox's `id`.
  `--counts` is unnecessary and costs extra IMAP requests.

## Census, identity and errors

`list(folder, usize::MAX)` and `find` require a complete census from **one
response**, as specified by the frozen `MailBackend` contract. The initial
first-page request is capped at 500 rows. A matching reported total establishes
that this response is complete, even when upstream emits a next-page cursor for
an exactly full page. A null total cannot establish completion, even with a
null cursor.

If the probe is incomplete and reports a total within the five-million cap,
discard its rows and request page one once more, sized to `total + 1` (capped at
the maximum). Only this second response is used. Its total must remain unchanged
and match its own row count. A null or missing total, changed
total, truncated response, duplicate UID or partial error fails closed. There is
no growth loop and no offset-page aggregation. `find` compares exact durable keys
and rejects multiple matches. Equal-count replacement tests cover both duplicate
identity and a newly appended key omitted by the old offset approach.

The review correctly identified the previous offset aggregation as a regression,
not a pre-existing limitation. A stagecoach lock cannot exclude other IMAP
clients. The pinned upstream cursors are page numbers, not snapshots. The
coordinator accepted the probe followed by one full-size request, with no
contract change. Every accepted response must have a row count equal to its
reported total. The existing types contract remains unchanged.
A single response still does not lock future mailbox state; mover location
checks and reconciliation remain essential. UIDVALIDITY remains outside the
existing frozen contract.

Durable identity uses the envelope's `messageId`, without another read. The
existing RFC 5322 normalization remains: brackets/comments/folding whitespace
are normalized; quoted tokens and case are preserved. Missing/malformed IDs
use `sha256(date + "\n" + from_addr + "\n" + subject)`, lowercase hexadecimal
with the `sha256:` prefix. Missing dates remain empty. Unknown attachment status
is conservatively true. The envelope cache is replaced on list/find, reused by
read, and invalidated for source and destination on every attempted move.

The failure object is `{code, error, sources, backtrace}`. One-shot exit 0 is
success, 1 failure/partial result, and 2 refused command line. Stable
`message-not-found`/`mailbox-not-found` codes map to NotFound; usage/search/
capability/message-format refusal maps to Other. Unknown codes, missing codes
and service failures map conservatively to Service. A nonempty `errors` array
is rejected even with exit 0. Private error text, causes, stderr and backtraces
are never included in adapter diagnostics. Text such as “file not found” can
therefore never be mistaken for a missing message.

## Session runner

`Himalaya::new` uses one serialized REPL session per adapter instance. REPL keeps
its account/backend clients alive. Commands are shell-word quoted, but no shell
is invoked. Globals are fixed at startup. A mutex prevents overlapping commands;
one JSON line answers each command. Stderr is continuously drained separately.
Malformed framing, unexpected queued output, process death and a hung command
fail the current call, kill/reap the process group (including credential helpers),
and switch subsequent calls to the one-shot runner. No failed operation is
replayed. Startup spawn failures can fall back before any command is submitted.
Command-level JSON failures retain the session. Drop kills/reaps the child.
Arguments containing line breaks use one-shot processes to prevent REPL command
injection. Responses are capped at 64 MiB per REPL line.

The public `ProcessRunner` is retained: callers can explicitly select it with
`Himalaya::with_runner(config, ProcessRunner)`. Both runners enforce per-command
timeouts. Only the supported commands, which emit one result and no progress
events, are submitted to REPL. REPL supplies no request IDs; arbitrary additional
valid JSON responses from a misbehaving binary cannot be reliably correlated.
Use the pinned binary, not an output-transforming wrapper.

## Recorded fixtures and validation

Live commands were limited to list, search, read and mailbox list. No move,
flag, mark-seen, send or delete command was executed. Before/after envelope flags
for all five benchmark reads were compared and unchanged.

`tests/fixtures/{envelopes,search,message,folders}.json` were regenerated from
this revision's live response shapes. All names, addresses, IDs, subjects,
bodies, dates, folder names and metadata values were replaced with invented
values in memory before saving; no raw response was written to disk or printed.
The two-row envelope fixtures model a complete invented mailbox. Synthetic
attachment, partial-error and malformed-response cases extend these fixtures.

Ordinary tests use fake command runners and local fake child processes only.
The pre-existing ignored live smoke test is not part of validation and was not
run. REPL tests cover reuse, literal quoting, concurrent serialization, stderr
backpressure, process death, hangs, stray output, command failure and fallback.
Boundary tests accept a 64 MiB frame and reject one byte over; unterminated
JSON fails both at EOF and when the child stalls, then subsequent calls fall back.

Benchmark your installation with `cargo run -p stagecoach-himalaya --example read_timings`;
this accesses the real account and is not part of the test suite.
