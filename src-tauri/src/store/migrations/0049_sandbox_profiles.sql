-- Sandbox profiles: standard, debug (was the debug column) or pentest, each with its own capabilities.
ALTER TABLE sandboxes ADD COLUMN profile TEXT NOT NULL DEFAULT 'standard';
UPDATE sandboxes SET profile = 'debug' WHERE debug = 1;
ALTER TABLE sandboxes DROP COLUMN debug;
