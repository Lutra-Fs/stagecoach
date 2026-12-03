-- Legacy events.py and reminders.py schema, including the two events migrations.
CREATE TABLE IF NOT EXISTS events (
  id TEXT PRIMARY KEY, title TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('user_action','waiting','deferred')),
  state TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open','snoozed','done','dismissed')),
  next_step TEXT, due TEXT, follow_up_at TEXT, counterparty TEXT, note TEXT,
  reminder_case_id TEXT, snooze_until TEXT, close_reason TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  changed_at TEXT NOT NULL, surfaced_at TEXT, closed_at TEXT);
CREATE TABLE IF NOT EXISTS event_mails (
  event_id TEXT NOT NULL REFERENCES events(id), item_key TEXT NOT NULL,
  message_id TEXT, ask TEXT, linked_by TEXT NOT NULL, reason TEXT, linked_at TEXT NOT NULL,
  PRIMARY KEY (event_id, item_key));
CREATE TABLE IF NOT EXISTS event_keys (
  event_id TEXT NOT NULL REFERENCES events(id), key TEXT NOT NULL,
  PRIMARY KEY (event_id, key));
CREATE TABLE IF NOT EXISTS mail_resolutions (
  item_key TEXT PRIMARY KEY, message_id TEXT, resolution TEXT NOT NULL, reason TEXT,
  actor TEXT NOT NULL, at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS intake_cursor (
  source TEXT PRIMARY KEY, after_id INTEGER NOT NULL, pending TEXT NOT NULL DEFAULT '{}');
CREATE TABLE IF NOT EXISTS event_log (
  id INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT, at TEXT NOT NULL,
  actor TEXT NOT NULL, action TEXT NOT NULL, payload TEXT);
ALTER TABLE events ADD COLUMN question TEXT;
ALTER TABLE events ADD COLUMN mem_ref TEXT;
CREATE TABLE IF NOT EXISTS event_reminders (
  event_id TEXT PRIMARY KEY REFERENCES events(id), uid TEXT NOT NULL UNIQUE,
  list_id TEXT NOT NULL, todo_id TEXT NOT NULL, seen TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'linked' CHECK (state IN ('linked','missing')),
  linked_at TEXT NOT NULL, synced_at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS reminder_uids (
  list_id TEXT NOT NULL, todo_id TEXT NOT NULL, uid TEXT NOT NULL,
  PRIMARY KEY (list_id, todo_id));
