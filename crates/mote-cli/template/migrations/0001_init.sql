CREATE TABLE {{resource_id}} (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    title text NOT NULL CONSTRAINT {{resource_id}}_title_key UNIQUE CHECK (title <> '' AND char_length(title) <= 200),
    done boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now()
);
