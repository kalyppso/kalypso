-- Recall by meaning (#129): each memory's vector from the local embedding model, kept next to it
-- so namespace deletes and backups cover it. `embedding_model` names the model that made it; a
-- vector from any other model (or none yet) is re-made before the next search, never mixed.
ALTER TABLE memories ADD COLUMN embedding BLOB;
ALTER TABLE memories ADD COLUMN embedding_model TEXT;
