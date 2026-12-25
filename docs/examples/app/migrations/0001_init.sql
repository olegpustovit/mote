CREATE TABLE notes (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    title text NOT NULL CONSTRAINT notes_title_key UNIQUE,
    body text,
    created_at timestamptz NOT NULL DEFAULT now()
);
