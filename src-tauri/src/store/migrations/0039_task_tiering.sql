-- Model tiering (#132): an agent whose effort is "auto" works on each Board task in a new
-- conversation, at the effort its rating picked: effort_now. tasks.rating says how it was rated.
ALTER TABLE agents ADD COLUMN effort_now TEXT NOT NULL DEFAULT '';
ALTER TABLE tasks ADD COLUMN rating TEXT NOT NULL DEFAULT '';
