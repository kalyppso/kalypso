-- Phases the user skipped in a playbook run (#135): their 'phase#round' keys, comma-separated.
ALTER TABLE playbook_runs ADD COLUMN skipped TEXT NOT NULL DEFAULT '';
