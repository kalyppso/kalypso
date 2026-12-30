-- Task harness: each attempt at a Board task is prepared first. tasks.prepared is the attempt
-- it was prepared for, tasks.approach the planner's steps for it. An agent's model_now and
-- turns_now override its model and turn limit for the task's current attempt (0 / '' for none).
ALTER TABLE tasks ADD COLUMN prepared INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN approach TEXT NOT NULL DEFAULT '';
ALTER TABLE agents ADD COLUMN model_now TEXT NOT NULL DEFAULT '';
ALTER TABLE agents ADD COLUMN turns_now INTEGER NOT NULL DEFAULT 0;
