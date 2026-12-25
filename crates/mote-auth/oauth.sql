-- OAuth grants and tokens are scoped to one issuer, resource and app scope.
CREATE TABLE mote_oauth_clients (
    id text PRIMARY KEY,
    issuer text NOT NULL,
    name text NOT NULL,
    redirects text[] NOT NULL,
    refresh boolean NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX mote_oauth_clients_created ON mote_oauth_clients (issuer, created_at);

CREATE TABLE mote_oauth_consent (
    hash bytea PRIMARY KEY,
    client text NOT NULL REFERENCES mote_oauth_clients (id) ON DELETE CASCADE,
    resource text NOT NULL,
    scope text NOT NULL,
    subject text NOT NULL,
    redirect text NOT NULL,
    state text,
    challenge bytea NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT (clock_timestamp() + interval '10 minutes')
);
CREATE INDEX mote_oauth_consent_client ON mote_oauth_consent (client);
CREATE INDEX mote_oauth_consent_expires ON mote_oauth_consent (expires_at);

CREATE TABLE mote_oauth_connections (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    client text NOT NULL REFERENCES mote_oauth_clients (id) ON DELETE CASCADE,
    resource text NOT NULL,
    subject text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    last_used timestamptz,
    UNIQUE (client, resource, subject)
);
CREATE INDEX mote_oauth_connections_subject ON mote_oauth_connections (subject, resource);

CREATE TABLE mote_oauth_grants (
    code_hash bytea PRIMARY KEY,
    connection bigint NOT NULL REFERENCES mote_oauth_connections (id) ON DELETE CASCADE,
    scope text NOT NULL,
    redirect text NOT NULL,
    challenge bytea NOT NULL,
    code_expires timestamptz NOT NULL DEFAULT (clock_timestamp() + interval '60 seconds'),
    expires_at timestamptz NOT NULL DEFAULT (clock_timestamp() + interval '60 seconds'),
    used boolean NOT NULL DEFAULT false
);
CREATE INDEX mote_oauth_grants_connection ON mote_oauth_grants (connection);
CREATE INDEX mote_oauth_grants_expires ON mote_oauth_grants (expires_at);

CREATE TABLE mote_oauth_tokens (
    access_hash bytea PRIMARY KEY,
    refresh_hash bytea UNIQUE,
    grant_hash bytea NOT NULL REFERENCES mote_oauth_grants (code_hash) ON DELETE CASCADE,
    generation integer NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT (clock_timestamp() + interval '1 hour'),
    rotated_at timestamptz,
    salt bytea,
    UNIQUE (grant_hash, generation)
);
