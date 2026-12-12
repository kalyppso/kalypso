-- Server inventory (#71): machines agents can run on or reach, per namespace. The login
-- (SSH key or password) is a gateway-scoped secret in the vault, named SERVER_<ID>_KEY or
-- SERVER_<ID>_PASSWORD, so it never reaches a sandbox. The host key is pinned on first
-- connect; a different one is refused.
CREATE TABLE servers (
  id          TEXT PRIMARY KEY,
  ns          TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  name        TEXT NOT NULL,
  host        TEXT NOT NULL,
  port        INTEGER NOT NULL DEFAULT 22 CHECK (port BETWEEN 1 AND 65535),
  user        TEXT NOT NULL,
  auth        TEXT NOT NULL CHECK (auth IN ('key', 'password')),
  -- Reached through another server of the same namespace.
  via         TEXT REFERENCES servers(id) ON DELETE SET NULL,
  tags        TEXT NOT NULL DEFAULT '[]',
  notes       TEXT NOT NULL DEFAULT '',
  -- "SHA256:…" as OpenSSH prints it, recorded on first connect.
  host_key    TEXT,
  status      TEXT NOT NULL DEFAULT 'unknown' CHECK (status IN ('up', 'down', 'unknown', 'host_key_changed')),
  reason      TEXT NOT NULL DEFAULT '',
  latency_ms  INTEGER,
  os          TEXT NOT NULL DEFAULT '',
  arch        TEXT NOT NULL DEFAULT '',
  engines     TEXT NOT NULL DEFAULT '[]',
  checked_at  TEXT,
  created_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE (ns, name)
);
CREATE INDEX servers_ns ON servers (ns);

-- The last checks of each server, for its history.
CREATE TABLE server_checks (
  server_id  TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
  at         TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  status     TEXT NOT NULL,
  latency_ms INTEGER,
  reason     TEXT NOT NULL DEFAULT ''
);
CREATE INDEX server_checks_server ON server_checks (server_id, at);
