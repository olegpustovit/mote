-- name: add(title, body?) -> Id
INSERT INTO notes (title, body) VALUES ($1, $2) RETURNING id;

-- name: page(below?, limit) -> Note
SELECT id, title, body, created_at FROM notes
WHERE $1::bigint IS NULL OR id < $1
ORDER BY id DESC LIMIT $2;

-- name: store(title, body?) -> pipe
INSERT INTO notes (title, body) VALUES ($1, $2);
