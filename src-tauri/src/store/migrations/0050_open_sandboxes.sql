-- kalypso: foreign_keys off
-- Open sandboxes: straight to the internet with DNS, public addresses only. SQLite can't widen a
-- CHECK in place, so the table is rebuilt with the same rows, foreign keys off as in 0010.
CREATE TABLE sandboxes_new (
  id           TEXT PRIMARY KEY,
  ns           TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  name         TEXT NOT NULL,
  runtime      TEXT NOT NULL,
  image        TEXT NOT NULL,
  cpu          REAL NOT NULL,
  mem_mb       INTEGER NOT NULL,
  network      TEXT NOT NULL CHECK (network IN ('isolated', 'namespace', 'internet', 'open')),
  status       TEXT NOT NULL DEFAULT 'stopped',
  container_id TEXT,
  created_at   TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  profile      TEXT NOT NULL DEFAULT 'standard',
  UNIQUE (ns, name)
);
INSERT INTO sandboxes_new (id, ns, name, runtime, image, cpu, mem_mb, network, status, container_id, created_at, profile)
  SELECT id, ns, name, runtime, image, cpu, mem_mb, network, status, container_id, created_at, profile FROM sandboxes;
DROP TABLE sandboxes;
ALTER TABLE sandboxes_new RENAME TO sandboxes;
