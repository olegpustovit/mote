-- name: tags(null_element, tags, maybe?) -> Tags
SELECT (CASE WHEN $1::bool THEN ARRAY['a', NULL, 'b'] ELSE $2::text[] END) AS "tags!",
       $3::text[] AS "maybe?";
