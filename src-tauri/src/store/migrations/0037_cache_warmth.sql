-- Cache keep-alive (#131): keep-alive requests sent while runs waited, what they cost, and what
-- runs that came back to a warm cache saved, per namespace and day, for the Spend page.
CREATE TABLE cache_warmth (
  ns             TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  day            TEXT NOT NULL,
  pings          INTEGER NOT NULL DEFAULT 0,
  ping_micros    INTEGER NOT NULL DEFAULT 0,
  rescues        INTEGER NOT NULL DEFAULT 0,
  rescued_tokens INTEGER NOT NULL DEFAULT 0,
  saved_micros   INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (ns, day)
);
