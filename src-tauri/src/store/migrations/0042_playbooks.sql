-- Playbooks (#135): a written way of working (phases, roles, gates) that KALYPSO runs on the Board.

-- Playbooks written in KALYPSO, per namespace. Built-in ones ship with the app; repository ones
-- are read from the repository each time.
CREATE TABLE playbooks (
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  name       TEXT NOT NULL,
  content    TEXT NOT NULL,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (ns, name)
);

-- Versions of repository playbooks the user approved: a playbook from a repository runs only
-- when the sha256 of its exact text is here.
CREATE TABLE playbook_approvals (
  ns          TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  source      TEXT NOT NULL,
  version     TEXT NOT NULL,
  approved_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (ns, source, version)
);

-- One run of a playbook. Its state is saved as it goes, so a restart resumes at the same phase.
CREATE TABLE playbook_runs (
  id         TEXT PRIMARY KEY,
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  name       TEXT NOT NULL,
  -- 'built-in', 'namespace' or 'repo:owner/name'.
  source     TEXT NOT NULL,
  version    TEXT NOT NULL,
  -- The playbook as it was when the run started.
  content    TEXT NOT NULL,
  request    TEXT NOT NULL,
  repo       TEXT NOT NULL DEFAULT '',
  -- The Board plan holding the run's tasks.
  plan_id    TEXT NOT NULL,
  status     TEXT NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'waiting', 'done', 'failed', 'stopped')),
  -- The current phase, and how many times a phase has started (tells passes of one phase apart).
  phase      TEXT NOT NULL,
  round      INTEGER NOT NULL DEFAULT 1,
  -- Times the current gate sent the work back, and the notes it sent.
  loops      INTEGER NOT NULL DEFAULT 0,
  notes      TEXT NOT NULL DEFAULT '',
  note       TEXT NOT NULL DEFAULT '',
  created_by TEXT NOT NULL DEFAULT 'user',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX playbook_runs_ns ON playbook_runs (ns, status);

-- Which pass of which phase a task belongs to: 'phase#round', with '/review' for a review gate's
-- check. '' for tasks outside playbooks.
ALTER TABLE tasks ADD COLUMN phase TEXT NOT NULL DEFAULT '';
