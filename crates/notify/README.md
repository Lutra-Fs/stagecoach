# Notifications

`Notifier::new(Config)` implements `stagecoach_types::Notify` synchronously. Errors
are written to stderr and never returned to the caller. The default destination is
stderr. HTTP and command delivery default to five seconds; configured timeouts are
clamped to 1–30 seconds. Commands receive exactly two arguments (title, body), with
no shell, inherited stdin, or captured output.

Example stagecoach configuration:

```toml
[notify]
backend = "webhook"
url = "https://example.test/notify"
state_file = "notify-state.json"
window_seconds = 21600
timeout_seconds = 5
```

Other backends:

- `backend = "stderr"` (default)
- `backend = "command"`, `program = "/path/to/notifier"`
- `backend = "discord_local"`, `base = "http://127.0.0.1:8080"`, `channel_id = "123"`

Webhook payloads contain `title` and `body`. Discord payloads contain `message`
with title, newline, then body. Redirects are disabled. Relative state paths and
command paths containing a directory are resolved against the CLI config file.

The state file records **attempts**, including failed deliveries, by exact title.
An atomic replacement and a separate advisory lock coordinate processes. Expired
entries are removed on the next attempt; a zero window disables throttling. A busy
lock skips delivery immediately. Invalid or unwritable state suppresses delivery
and emits a diagnostic rather than risking repeated pages. Do not share one state
file between unrelated notification configurations unless shared throttling is
intended. Dry-run sync does not deliver notifications or create notification state.
