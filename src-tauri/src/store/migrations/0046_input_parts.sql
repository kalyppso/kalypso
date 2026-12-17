-- Where each request's input went, in bytes: system prompt, tool definitions, conversation,
-- tool results (#131). The token breakdown splits the provider's input total by these shares.
ALTER TABLE usage_events ADD COLUMN system_bytes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_events ADD COLUMN tools_bytes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_events ADD COLUMN history_bytes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_events ADD COLUMN results_bytes INTEGER NOT NULL DEFAULT 0;
