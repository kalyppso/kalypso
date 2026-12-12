-- Answering approvals from Slack and Discord (#206): the chat accounts (JSON list of member or
-- user IDs) whose button presses count. The bot token is a vault secret, NOTIFY_<ID>_BOT.
ALTER TABLE notify_channels ADD COLUMN approvers TEXT NOT NULL DEFAULT '[]';
