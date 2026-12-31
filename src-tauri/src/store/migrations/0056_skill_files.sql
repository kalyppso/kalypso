-- Skills (#24): the other files in an installed skill's folder, handed to agents with its SKILL.md,
-- as `[{"path", "text"}]`, or `"base64"` in place of `"text"` for a binary file.
ALTER TABLE skills ADD COLUMN files TEXT NOT NULL DEFAULT '[]';
