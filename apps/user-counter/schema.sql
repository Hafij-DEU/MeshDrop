-- One row per device, app and month. The code changes every month, so rows of two months cannot be linked.
CREATE TABLE IF NOT EXISTS seen (
  month TEXT NOT NULL, app TEXT NOT NULL, code TEXT NOT NULL, day TEXT NOT NULL, os TEXT NOT NULL, version TEXT NOT NULL,
  PRIMARY KEY (month, app, code)
) WITHOUT ROWID;
-- Devices per day.
CREATE TABLE IF NOT EXISTS daily (day TEXT NOT NULL, app TEXT NOT NULL, devices INTEGER NOT NULL, PRIMARY KEY (day, app)) WITHOUT ROWID;
-- Devices of finished months; the codes behind them are deleted.
CREATE TABLE IF NOT EXISTS monthly (month TEXT NOT NULL, app TEXT NOT NULL, os TEXT NOT NULL, devices INTEGER NOT NULL, PRIMARY KEY (month, app, os)) WITHOUT ROWID;
-- People who asked for Full Drive access in Reefora Drop. id: the hash of a secret that only their device has.
CREATE TABLE IF NOT EXISTS access (
  id TEXT PRIMARY KEY, email TEXT NOT NULL, note TEXT NOT NULL, asked TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'waiting', answered TEXT
) WITHOUT ROWID;

-- GitHub's last answers about releases (github.mjs); "public:owner/repo" says whether one may be given
CREATE TABLE IF NOT EXISTS github (path TEXT PRIMARY KEY, status INTEGER NOT NULL, etag TEXT NOT NULL, body TEXT NOT NULL, at INTEGER NOT NULL) WITHOUT ROWID;
