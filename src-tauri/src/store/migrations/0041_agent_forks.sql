-- Forks (#102): an agent copied from another at a point in its conversation.
-- Deleting the parent keeps its forks; deleting a fork drops its row.
CREATE TABLE agent_forks (
  agent_id   TEXT PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
  parent_id  TEXT REFERENCES agents(id) ON DELETE SET NULL,
  -- The parent's latest run when it was forked, and the last message of its session copied (0: none).
  run_id     TEXT,
  seq        INTEGER NOT NULL DEFAULT 0,
  -- /work as the fork got it, {"path": "sha256"}: tells the fork's own changes from the parent's.
  base       TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX agent_forks_parent ON agent_forks (parent_id);
