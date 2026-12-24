-- Motion CSR online result cache (Cloudflare D1), protocol 2.
--   npx wrangler d1 execute motion-csr-cache --remote --file schema.sql

-- candidates: submitted results, one row per distinct result of a key.  Served when trusted
-- (administrator) or confirmed (votes >= MIN_CONFIRMATIONS different senders, fewer rejections
-- than votes); of several, the lowest objective.  Deleted when unused for UNUSED_DAYS days, or
-- unconfirmed after PENDING_DAYS days (the daily Cron Trigger).
CREATE TABLE IF NOT EXISTS candidates (
  engine     TEXT    NOT NULL,   -- engine fingerprint (64 hex): the simulation code
  key        TEXT    NOT NULL,   -- SHA-256 of the canonical cache key (64 hex)
  vhash      TEXT    NOT NULL,   -- SHA-256 of the result's JSON: which result
  kind       TEXT    NOT NULL,   -- 'search'
  payload    TEXT    NOT NULL,   -- the full cache key (JSON), so the result can be recomputed
  value      TEXT    NOT NULL,   -- the result (compact JSON)
  objective  REAL    NOT NULL,   -- value.value: lower is better (times, negated speeds)
  votes      INTEGER NOT NULL,   -- different senders that computed exactly this result
  rejections INTEGER NOT NULL,   -- different senders whose exact replay of it failed
  trusted    INTEGER NOT NULL,   -- 1: from the administrator
  created    INTEGER NOT NULL,   -- unix seconds
  last_used  INTEGER NOT NULL,   -- last served or submitted (updated at most daily)
  PRIMARY KEY (engine, key, vhash)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS candidates_last_used ON candidates (last_used);
CREATE INDEX IF NOT EXISTS candidates_created ON candidates (created);

-- marks: who voted for or rejected which result (each sender counts once per result and mark).
CREATE TABLE IF NOT EXISTS marks (
  engine TEXT NOT NULL,
  key    TEXT NOT NULL,
  vhash  TEXT NOT NULL,
  client TEXT NOT NULL,          -- salted hash of the sender's address, or 'admin'
  mark   TEXT NOT NULL,          -- 'vote' or 'reject'
  PRIMARY KEY (engine, key, vhash, client, mark)
) WITHOUT ROWID;

-- quota: submissions and reports per sender and UTC day.
CREATE TABLE IF NOT EXISTS quota (
  day    TEXT    NOT NULL,
  client TEXT    NOT NULL,
  count  INTEGER NOT NULL,
  PRIMARY KEY (day, client)
) WITHOUT ROWID;
