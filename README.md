# stagecoach

Stagecoach is a self-hosted mail triage tool for one person's inbox. Each sync lists the inbox, classifies messages without a usable cached verdict, and applies standing rules to decide what can move. Moves are logged, verified, and undoable.

This repository provides the synchronous Rust core, `sync`/`status`/`undo`/`matters`/`serve` commands, an authenticated MCP server with JavaScript code mode, and embedded Mail/Changes/Agenda MCP App cards. Connect an agent using the [plugin](plugin/README.md).

## Install

Requires Linux, a recent stable Rust toolchain, and a C compiler for bundled SQLite:

```sh
CARGO_BUILD_JOBS=2 cargo install --path crates/cli --locked
stagecoach --help
```

Stagecoach connects directly to IMAP, SMTP and CalDAV.

## Configure

Start from [stagecoach.example.toml](stagecoach.example.toml) and keep config, policy, keys, and SQLite state outside the checkout:

```sh
mkdir -p ~/.config/stagecoach/skill
chmod 700 ~/.config/stagecoach
cp stagecoach.example.toml ~/.config/stagecoach/stagecoach.toml
cp skill/policy.md ~/.config/stagecoach/skill/policy.md
```

Place API keys in `0600` regular files beside the config (never in TOML or argv). All relative paths resolve against the config file (`~` is not expanded). Unknown config fields are rejected.

Use one `[mail]` section for sync, undo, MCP and IMAP IDLE. When upgrading, remove
the old mail CLI section and rename `[imap]` to `[mail]`. Rename `host` and `port` to
`imap_host` and `imap_port`. Set `secret_file` to a regular 0600 file with the
login address on the first line and app password on the second. Symlinks are
rejected. IMAP uses implicit TLS on port 993 by default. Configure `smtp_host`
to enable sending with the same credentials and sender address. SMTP uses
implicit TLS by default (465) and requires STARTTLS on 587. Check the
`sent`, `drafts` and `trash` names against your mailbox. The SMTP provider
must retain sent copies for reply tracking. Inspect uncertain submissions
before sending again.

## Run

Preview before enabling writes:

```sh
stagecoach sync --dry-run --config ~/.config/stagecoach/stagecoach.toml
```

Set top-level `allow_writes = true` after reviewing classifier quality:

```sh
stagecoach sync --config ~/.config/stagecoach/stagecoach.toml
stagecoach status --config ~/.config/stagecoach/stagecoach.toml
stagecoach undo <move-id|move:<id>|change:<id>|set-id> --config ~/.config/stagecoach/stagecoach.toml
stagecoach matters --json --config ~/.config/stagecoach/stagecoach.toml
stagecoach matters complete <uid> --config ~/.config/stagecoach/stagecoach.toml
stagecoach matters answer <uid> <question-id> <answer> --config ~/.config/stagecoach/stagecoach.toml
```

Add `--json` for structured stdout; diagnostics go to stderr. A move id undoes one mail move, `change:<id>` undoes one calendar or matter change (the same `act({action:"undo_item", change_id})` offers), and a set id reverses the whole set newest first.

### Database & migration

The SQLite database holds protective state (move history, undo/hands-off marks, calendar snapshots, outbox claims, matter state) — back it up consistently and never discard it to fix an outage. For offline migration of a legacy v1 database, check out commit `c4ce770fec4d6b4556ffdb57c716fff2a3ef182b` in isolation, stop writers, retain a backup, migrate into a separate v2 copy, and verify before cutover.

## Serve MCP

Configure `[mcp]` (including `allowed_subjects` for exact JWT `sub` matching) and run:

```sh
stagecoach serve --config ~/.config/stagecoach/stagecoach.toml
```

Bind loopback behind a TLS reverse proxy preserving `Host`. Model-visible tools are `status`, `search`, `read`, `agenda`, `changes`, `query`, `act`, `run`, `draft`, and `send` (`apply` is app-only). One `status` call answers what needs a decision: `needs_you` and `decisions` count it and the groups list it. `draft` saves a reversible draft; `send` prepares an irreversible send that waits in the outbox for the user to confirm in the card or via elicitation (15-minute expiry). Event candidates a mail proposes are recorded as `event_reviews` until the event is created or the mail is filed; such mail is never filed automatically.

### Optional live sync

Enable `[watch]` in the example configuration after checking a dry run. Use one
`serve` process per database. IMAP IDLE reuses `[mail]`. CalDAV delta watching reuses `[calendar]` directly
(watching the configured to-do/waiting lists). The server must support DAV
sync-collection and IMAP IDLE.

The first scan reads Inbox, the latest 60 Sent headers and the configured lists.
Watch applies `[auto_move]` to newly judged mail as soon as intake finishes.
Moves have undo receipts. Flagged mail and pending event reviews stay in Inbox.
Subsequent scans compare UIDs and DAV revisions. A removed Inbox UID triggers
a check of Archive and monitored folders before any cancellation. Deleting a
to-do triggers the existing list and transfer checks. Phone completion clears
the question and queues memory delivery. Optional archiving is off by default.

The built-in reconciliation interval defaults to one hour. Avoid scheduling a
second hourly pass alongside it. To return to batch operation, disable watch,
restart serve and resume your existing timer. The same v2 database works in
both modes. Already-judged mail stays judged across policy changes unless you
run `stagecoach sync --rejudge`.

## Develop & test

Git hooks are the gate: `prek install -t pre-commit -t pre-push` once per clone (`uv tool install prek`). A commit checks what changed; a push runs `tools/gate.sh`, the same checks as CI. By hand:

```sh
python3 tools/check-architecture.py
python3 tools/test-check-architecture.py
sh tools/check-public.sh
python3 tools/test-check-public.py
CARGO_BUILD_JOBS=2 cargo test --workspace --locked
cargo fmt --all -- --check
```

For web cards:

```sh
npm ci --prefix web
npm run build --prefix web
npm test --prefix web
cargo run --quiet --locked -p stagecoach-mcp --example card_types > web/src/wire.d.ts
```

Evaluate classifier quality offline with:

```sh
cargo run -p stagecoach-judge --example judge-eval -- config.json cases.jsonl predictions.jsonl
```

Tests use fakes, synthetic fixtures, and local stubs only. Keep live mailbox/calendar tests ignored and never commit private data or keys.

## License

Stagecoach is licensed under the [GNU Affero General Public License, version 3 or later](LICENSE).
