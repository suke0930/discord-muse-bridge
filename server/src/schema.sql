CREATE TABLE IF NOT EXISTS seat (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    config TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS history (
    channel INTEGER PRIMARY KEY,
    through_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS thread_subscriptions (
    channel INTEGER PRIMARY KEY,
    parent INTEGER NOT NULL,
    first_id INTEGER NOT NULL,
    paused INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS thread_discovery (
    channel INTEGER PRIMARY KEY,
    parent INTEGER NOT NULL,
    through_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messages (
    seq INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    channel INTEGER NOT NULL,
    post TEXT NOT NULL,
    status TEXT NOT NULL,
    reason TEXT NOT NULL,
    lease_until INTEGER NOT NULL DEFAULT 0,
    nonce TEXT,
    reply TEXT,
    epoch INTEGER,
    sent_id INTEGER,
    retry_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS queue ON messages(status,seq);
CREATE INDEX IF NOT EXISTS human ON messages(id) WHERE reason='human';
CREATE INDEX IF NOT EXISTS loop_epoch ON messages(epoch) WHERE epoch IS NOT NULL;
CREATE TABLE IF NOT EXISTS reactions (
    item INTEGER NOT NULL REFERENCES messages(id),
    emoji TEXT NOT NULL,
    status TEXT NOT NULL,
    retry_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(item, emoji)
);
CREATE INDEX IF NOT EXISTS reaction_queue ON reactions(status);
CREATE TABLE IF NOT EXISTS observe_pending (
    seq INTEGER PRIMARY KEY,
    item INTEGER NOT NULL UNIQUE REFERENCES messages(id)
);
CREATE TABLE IF NOT EXISTS rejected (
    item INTEGER NOT NULL,
    reason TEXT NOT NULL,
    ts INTEGER NOT NULL DEFAULT (unixepoch())
);
