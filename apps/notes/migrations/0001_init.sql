CREATE TABLE IF NOT EXISTS notes (
  id text PRIMARY KEY, title text NOT NULL, body text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX IF NOT EXISTS notes_created ON notes (created_at DESC, id);
