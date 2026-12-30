-- A dedicated monitoring connection; no database or cluster settings change.
CREATE FUNCTION pg_temp.write_waits() RETURNS TABLE(sample integer, event text, backends bigint)
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_sleep(.35);
    FOR i IN 1..100 LOOP
        PERFORM pg_stat_clear_snapshot();
        RETURN QUERY
            SELECT i, CASE WHEN a.state = 'idle' THEN 'idle'
                           ELSE coalesce(a.wait_event_type || ':' || a.wait_event, 'running') END, count(*)
            FROM pg_stat_activity a
            WHERE a.datname = current_database() AND a.pid <> pg_backend_pid()
              AND a.backend_type = 'client backend'
            GROUP BY 2;
        PERFORM pg_sleep(.015);
    END LOOP;
END $$;
SELECT event, sum(backends) FROM pg_temp.write_waits() GROUP BY event ORDER BY event;
