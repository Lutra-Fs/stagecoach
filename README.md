# stagecoach

Stagecoach is a self-hosted mail triage tool for one person's inbox. Each sync lists the inbox, classifies messages without a usable cached verdict, and applies a small set of rules to decide what can move. Moves are logged, verified and undoable.

This repository provides the synchronous Rust core and `sync`, `status`, `undo` and `serve` commands. The authenticated MCP endpoint supports mail reads, reversible moves and drafts, confirmed sends, conditional calendar writes, JavaScript code mode and embedded Mail, Changes and Agenda cards. Connect an agent using the [deployment-specific plugin](plugin/README.md).

## Install

Use Linux, a recent stable Rust toolchain and a C compiler for bundled SQLite. From the repository root:

```sh
CARGO_BUILD_JOBS=2 cargo install --path crates/cli --locked
stagecoach --help
```

Build the pinned upstream tools from source and configure their accounts separately. Released Himalaya 2.1/2.2.1 and Calendula 0.1 are not the adapter contracts:

```sh
CARGO_BUILD_JOBS=2 cargo install --locked --git https://github.com/pimalaya/himalaya --rev d70fb8d11cf9d7d66b1cda8f2e8bb5270acd0da2 --root /opt/stagecoach/tools
CARGO_BUILD_JOBS=2 cargo install --locked --git https://github.com/pimalaya/calendula --rev 69ff1e5b1c6a5ed0f60fa805c7c4ab6e84a95f0b --root /opt/stagecoach/tools
```

These revisions report **Himalaya 2.2.1 + master** and **Calendula 0.2.0 + master**. Configuration defaults and the example select `/opt/stagecoach/tools/bin/himalaya` and `/opt/stagecoach/tools/bin/calendula`. On another host, choose a writable install root and set both binary paths explicitly. Stagecoach uses each tool's configured account authentication and does not import credentials. Mail submission requires an account whose auto backend selects IMAP storage and SMTP submission; calendar operations select CalDAV.

Himalaya uses a persistent REPL by default. A failed submitted command is never replayed; subsequent calls fall back to one-shot processes after transport failure. Reads preserve seen state. See [Himalaya commands and limits](crates/himalaya/NOTES.md) and [Calendula commands and limits](crates/calendula/NOTES.md).

## Configure

Start with [stagecoach.example.toml](stagecoach.example.toml). Keep your configuration, policy, private key and database outside the source checkout:

```sh
mkdir -p ~/.config/stagecoach/skill
chmod 700 ~/.config/stagecoach
cp stagecoach.example.toml ~/.config/stagecoach/stagecoach.toml
cp skill/policy.md ~/.config/stagecoach/skill/policy.md
```

Edit the configuration to name your Himalaya account, existing business folders, classifier endpoint and model. Supply the classifier's API key as a plain file named `classifier.key` beside the config, owned by the running user, with permissions `0600`. Symlinks and group/other permissions are refused. Do not put the key in TOML or command arguments. The classifier reads the file for requests and rereads it once after HTTP 401 to support rotation.

The classifier calls an OpenAI-compatible `/chat/completions` endpoint. `base_url` is the API prefix, including `/v1` if required. Customize `skill/policy.md` for your needs: its text, configured folders and class list determine the policy hash used by the verdict cache. The same policy is used in dry and writable runs.

The classifier receives up to 20 recent owner overrides, derived from completed manual moves and undo of automatic moves. Each example uses the verdict already published when the move intent was created. There is no separate corrections table or `correction_limit` option; remove that option from older configurations. These examples describe folder changes, without inferring a new classification or sender metadata that the move log does not contain.

`[scorer]` optionally configures a Jev `/systemone` second opinion with its own private key file. Omit the section to disable it. A configured scorer that fails keeps affected messages in Inbox and raises an alert; a high score also keeps them there. Successful scores are stored with verdicts and reused. Planning reads stored scores without fetching message bodies or calling the scorer. Cached candidates missing a required score use only the remaining classification batch slots; failures stay conservative and can retry in later runs. The classifier and scorer receive message evidence, so choose services appropriate for your mail's privacy requirements.

All relative file paths are relative to the config file. Bare executable names use PATH; executable paths containing `/` are config-relative. `~` is not expanded in TOML. Without `--config`, Stagecoach looks for `stagecoach.toml` in the working directory. If that file is absent it uses safe defaults; an explicitly named missing file is an error. Unknown configuration fields are rejected.

## Run

Preview first:

```sh
stagecoach sync --dry-run --config ~/.config/stagecoach/stagecoach.toml
```

A dry run can read the mailbox and call the classifier/scorer, which may incur API charges. It prints compact counts, proposed moves, alerts and phase timings; add `--verbose` for per-mail review details. It never moves mail, marks it seen, persists verdicts, updates the last-run summary, or sends notifications. Existing state is opened read-only; a missing database uses empty in-memory state without creating a file. An absent classifier is reported as an error, even with an empty inbox.

After reviewing the plan and evaluating classifier quality, set **`allow_writes = true` at the top level** of the config, then run:

```sh
stagecoach sync --config ~/.config/stagecoach/stagecoach.toml
stagecoach status --config ~/.config/stagecoach/stagecoach.toml
stagecoach undo 42 --config ~/.config/stagecoach/stagecoach.toml
```

Writable sync requires both `[classifier]` and `allow_writes = true`; refusal occurs before opening a writable database or contacting any service. An explicit `undo` remains available with automatic writes disabled. It records the reversal and protects that message from future automatic moves. Use a recent move id from `status`.

`status` opens local state read-only. It includes current unjudgeable verdicts, errors and retry times, open intents, recent moves, and a bounded summary of the last completed writable sync, including failures. The separate CLI `moves` command has been removed. “Configured” describes the configuration; status does not probe service health. Add `--json` to any command for one JSON object on stdout; diagnostics go to stderr. Command failures exit nonzero. A failed scorer is reported as an alert and a conservative stay decision, without failing an otherwise successful sync.

Writable sync records classifier outages in `status --json` under `last_run.consecutive_service_failures`. The first two consecutive outages produce warnings and exit 0. On the third run and every further multiple of three, sync sends an outage notice and exits nonzero. Intervening runs warn and exit 0 if otherwise successful. A run that skips classification or stops on a classifier configuration error preserves the outage count. After an alerted outage, the first successful run with a classifier response sends one recovery notice.

When a to-do create returns an object ID and the object is still absent on read-back, sync records a warning in the report and last-run summary. The next calendar census can claim the create without submitting it again. A rejected or conflicting calendar write, a failed mailbox write, or a configuration or store error still fails the run immediately.

On the Stagecoach host, use the service configuration to read and act on matters. `stagecoach matters --json` lists the matter UID and any current question with its ID and allowed answers. Complete a UID with `stagecoach matters complete <uid>`, or answer with `stagecoach matters answer <uid> <question-id> <answer>`. Each write prints its change set ID. Add `--json` for the MCP receipt, and use `stagecoach undo <set-id>` to reverse the change. All four commands accept `--config PATH`. See the [host CLI guide](plugin/skills/stagecoach/references/cli.md).

For scheduled use, invoke the same `sync --config /absolute/path/stagecoach.toml` command. Configure `[notify]` first: stderr is the default; direct command, JSON webhook and local Discord delivery are also supported. Delivery attempts for the same title are limited to once per six hours by default, including failed attempts. Notification delivery errors never fail sync; corrupt or unwritable notification state suppresses delivery with a stderr diagnostic. Dry runs print alerts without sending them. See [notification behavior](crates/notify/README.md).

## Serve MCP

Configure `[mcp]` in the example, then start:

```sh
stagecoach serve --config ~/.config/stagecoach/stagecoach.toml
```

Point your MCP client at `https://your-host/mcp`. Supply an existing OAuth authorization server that authenticates the owner and issues RS256/ES256 JWTs with the configured issuer, resource audience and an owner subject (`sub`) explicitly listed in **`mcp.allowed_subjects`**. This required, nonempty list matches signed subjects exactly and case-sensitively; a valid token for another user of the same issuer is refused. Stagecoach verifies tokens through that server's JWKS. Stagecoach does not yet issue tokens or provide a login/consent page. Every MCP request requires a bearer token. Protected-resource metadata is public at `/.well-known/oauth-protected-resource` and `/.well-known/oauth-protected-resource/mcp`.

Bind a specific interface (normally loopback) and use a TLS reverse proxy preserving an exact configured `Host`. Public URLs require HTTPS except for loopback development. `public_base_url` is an origin with no path prefix. SIGINT/SIGTERM gracefully stop the server. Use the same database and business folders as sync so every writer uses the same move lock and protective state.

Tools (details in [crates/mcp/README.md](crates/mcp/README.md)):

| Tool | Kind | Purpose |
|---|---|---|
| `status` | read | Inbox triage groups: counts, up to 5 items per group, cursors (≤ 20 KB) |
| `search` | read | One folder with the Himalaya query DSL; 20 by default, 100 at most, cursor |
| `read` | read | One message without marking it seen; long bodies come in parts |
| `agenda` | read | Events and free gaps for a day or week |
| `changes` | read | One change set by `set_id`, or the latest sets and pending items |
| `query` | read | Code mode with the read functions only |
| `act` | write | Archive, move, or `undo` a whole `set_id` |
| `run` | write | Code mode with reads plus writes: reversible writes execute with undo; sends and attendee calendar writes become pending items |
| `apply`, `draft` | app-only | Card confirmation and the reply editor |

Irreversible actions never run on the model's word: they wait in the outbox until confirmed in the card (MCP Apps) or through elicitation, expire after 15 minutes and belong to the token subject that created them. `allow_writes = false` controls automatic sync only, not explicit MCP writes.

## Safety model

- Automatic moves are a standing authorization. The default scope is **seen merchant promotions**. Flags, undone/corrected messages, user actions, waiting items, unread optional reading, unread attachments and uncertain scores protect mail from automatic moves. Widening `[auto_move]` changes that authorization.
- A verdict does not execute an instruction. The classifier receives delimited untrusted evidence and must return a strictly validated schema. It cannot call tools. `suggest_delete` never performs deletion; automatic cleanup moves mail into an allowed business folder or Archive.
- Service failures stop classification, exit nonzero and raise alerts without marking a message as bad. Invalid model answers are retried once, then recorded as unjudgeable with increasing retry delays. Policy/model changes make those failures eligible again. Notification throttling does not hide errors from CLI output.
- Any unread attachment, including an image, prevents automatic moves while classification continues from available evidence. The current Himalaya adapter supplies attachment metadata without extracted text, so mail with attachments normally stays.
- Every move records an intent before contacting the mailbox, resolves current folder ids, rechecks authorization under the shared database lock, and verifies the result. Interrupted intents are reconciled before the next sync; recovery never blindly repeats a move. Unverified outcomes require inspection.
- In version 1 the `verdicts` table holds classification results and pending matter inputs. Rows with a non-null `matter_input` retain the message that matter sync will process after a restart. Preserve those rows when clearing cached classifications. Move history, undo/hands-off marks, calendar changes/private snapshots, durable change-set metadata, drafts and confirmation claims are protective state: **keep and back them up**. Correction examples are derived from moves and their linked verdicts; removing a linked verdict also removes the evidence for its correction example. Use a consistent SQLite backup, or stop all writers before copying the database and any WAL files. Never discard the database to fix a classifier outage. All writers must use the same database path; do not replace its sibling `.lock` file while running or use hard-link database aliases.

New databases use ordered version 1. To create a separate version-2 copy, run `stagecoach db-upgrade <old.db> <new.db>` with a fresh destination path. The command reads a consistent SQLite snapshot including committed WAL data, transfers pending messages, verdicts, ordering and owning sets into the dedicated `deferred_matter_mails` table, validates the copy and publishes it without overwriting an existing file. Pending inputs retain the evidence needed when the original mailbox item is gone. Version 2 also stores set closures in `closed_sets`, evidence for owner corrections in `move_verdicts`, and durable deduplication receipts in `matter_imports` and `matter_sent_receipts`. Back up these tables with the rest of the protective history. The separate `sent_headers` cache holds envelope and threading metadata for two pages (120 insertions). Evicting a header permits a later mailbox read and keeps its reply receipt intact. Clearing cached verdicts in version 2 preserves pending matter inputs and existing correction examples. For cutover, stop every writer before taking the final copy, keep the original and point configuration at the new database using a version-2-capable binary. Writes made after the copy belong to their respective database. Ordinary opens retain the current version. Earlier schemas, including legacy version 1 with a `schema_version` table, are refused with “recreate the database.” To start with a fresh database, stop all writers, preserve a consistent backup, and configure a fresh database path. Retain the old database for inspection; this reset does not transfer protective history. No live database is reset automatically.

External mail clients do not take Stagecoach's local lock. Verification reduces races but cannot make independent IMAP clients transactional. Live model quality, installed-backend compatibility and real mailbox/calendar write acceptance still need operator validation before timer cutover. The scoped calendar acceptance script is only for an owner-approved calendar named `stagecoach-test*`; routine tests exercise it with a fake executable.

## Develop and evaluate

```sh
python3 tools/check-architecture.py
CARGO_BUILD_JOBS=2 cargo check --workspace --all-targets
CARGO_BUILD_JOBS=2 cargo test --workspace --locked
cargo fmt --all -- --check
```

For card development, run `npm ci --prefix web`, `npm run build --prefix web` and `npm test --prefix web`. Commit `web/dist/*.html` with source changes; Rust embeds these outputs and does not need Node. [The card preview](web/preview.html) uses local fixtures.

Normal tests use shared calendar/mailbox/store fakes, recorded fixtures, temporary databases and local HTTP stubs. The live-mailbox smoke test and live-calendar write test are ignored; do not enable them as part of routine tests. [Judge documentation](crates/judge/README.md) describes the resumable evaluation tool; its separate JSON config is not the CLI's TOML config. Never commit mailbox data, keys or evaluation output containing private mail.

## License

Stagecoach is licensed under the [GNU Affero General Public License, version 3 or later](LICENSE).
