-- Keyset paging: a page is what comes below the last id of the one before, found by the index.
-- name: list(below, limit) -> Item
SELECT id, title, done, created_at FROM items WHERE id < $1 ORDER BY id DESC LIMIT $2;

-- name: get(id) -> Item
SELECT id, title, done, created_at FROM items WHERE id = $1;

-- name: create(title, done) -> Item
INSERT INTO items (title, done) VALUES ($1, $2) RETURNING id, title, done, created_at;

-- name: update(id, title, done) -> Item
UPDATE items SET title = $2, done = $3 WHERE id = $1 RETURNING id, title, done, created_at;

-- name: delete(id)
DELETE FROM items WHERE id = $1 RETURNING id;
