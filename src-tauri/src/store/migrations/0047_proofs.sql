-- Proofs: evidence that something works. "check" and "run" proofs are commands KALYPSO ran
-- itself in the agent's sandbox (exit code and output as it saw them); "note" proofs are what
-- the agent says, with a link.
CREATE TABLE proofs (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  ns          TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  agent_id    TEXT NOT NULL,
  task_id     TEXT NOT NULL DEFAULT '',
  kind        TEXT NOT NULL CHECK (kind IN ('check', 'run', 'note')),
  title       TEXT NOT NULL,
  command     TEXT NOT NULL DEFAULT '',
  exit_code   INTEGER,
  output      TEXT NOT NULL DEFAULT '',
  link        TEXT NOT NULL DEFAULT '',
  created_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX proofs_ns ON proofs (ns, id);
