CREATE TABLE IF NOT EXISTS mote_sessions (
  token_hash bytea PRIMARY KEY, subject text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(), expires_at timestamptz NOT NULL);
CREATE INDEX IF NOT EXISTS mote_sessions_subject ON mote_sessions (subject);
CREATE INDEX IF NOT EXISTS mote_sessions_expires ON mote_sessions (expires_at);
