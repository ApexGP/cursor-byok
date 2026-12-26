-- Speed up official trace listings and diagnostic failed-run lookups without
-- table scans or temporary B-tree sorts.
-- Ascending trailing timestamp columns let SQLite scan backwards in DESC
-- order without a temporary B-tree.
CREATE INDEX IF NOT EXISTS cursor_run_traces_route_received
    ON cursor_run_traces(route, received_at_ms);

DROP INDEX IF EXISTS runs_conversation_status;
CREATE INDEX IF NOT EXISTS runs_conversation_status_updated
    ON runs(conversation_id, status, updated_at_ms);

CREATE INDEX IF NOT EXISTS runs_status_updated
    ON runs(status, updated_at_ms);
