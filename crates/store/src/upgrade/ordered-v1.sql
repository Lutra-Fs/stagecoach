CREATE TABLE verdicts (id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, body TEXT NOT NULL);
CREATE INDEX verdict_key ON verdicts(key, id);
CREATE TABLE moves (
    id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, source TEXT NOT NULL,
    destination TEXT NOT NULL, via TEXT NOT NULL, state TEXT NOT NULL,
    undone_by INTEGER, at INTEGER NOT NULL, reverses INTEGER, verdict_id INTEGER, set_id TEXT NOT NULL, label TEXT, seq INTEGER NOT NULL);
CREATE INDEX move_set ON moves(set_id, id);
CREATE INDEX move_key ON moves(key, id);
CREATE TABLE hands_off (key TEXT PRIMARY KEY, at INTEGER NOT NULL);
CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
CREATE TABLE calendar_changes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT NOT NULL, finished INTEGER NOT NULL DEFAULT 0, reverses INTEGER, set_id TEXT, at INTEGER NOT NULL DEFAULT (unixepoch()), seq INTEGER NOT NULL);
CREATE INDEX calendar_set ON calendar_changes(set_id, id);
-- The stored outbox states are exactly the typed enum's storable members;
-- `expired` is never stored (a lapsed pending row is expired on read).
CREATE TABLE outbox (id TEXT PRIMARY KEY, set_id TEXT NOT NULL, subject TEXT NOT NULL,
    kind TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN
    ('pending','sending','confirmed','unverified','discarded','rejected',
     'saving','saved','deleting','deleted')),
    payload TEXT NOT NULL, backend_id TEXT,
    token_hash BLOB, expires INTEGER NOT NULL, result TEXT, at INTEGER NOT NULL, seq INTEGER NOT NULL);
CREATE INDEX outbox_set ON outbox(set_id, subject);
CREATE TABLE change_seq (slot INTEGER PRIMARY KEY CHECK (slot=0), next INTEGER NOT NULL);
INSERT INTO change_seq (slot, next) VALUES (0, 1);
PRAGMA user_version=1;
