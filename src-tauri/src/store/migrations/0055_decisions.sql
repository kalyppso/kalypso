-- Cheap decisions (#132): every bounded question the core asks a backend (yes/no, a scale or a
-- choice), with its answer and how sure the backend was, so thresholds can be tuned against what
-- really happened. answer is '' when the reply was unclear.
CREATE TABLE decisions (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  ts          TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  ns          TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  kind        TEXT NOT NULL CHECK (kind IN ('yes_no', 'scale', 'choice')),
  source      TEXT NOT NULL,
  about       TEXT NOT NULL DEFAULT '',
  answer      TEXT NOT NULL,
  confidence  REAL,
  backend     TEXT NOT NULL,
  model       TEXT NOT NULL DEFAULT '',
  cost_micros INTEGER,
  key_id      TEXT NOT NULL DEFAULT '',
  task_id     TEXT NOT NULL DEFAULT ''
);
CREATE INDEX decisions_ns ON decisions (ns, id);
