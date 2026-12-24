-- Speed up per-conversation context usage lookup (`latest_context_usage`)
-- without scanning `llm_calls_created` across the whole table on large databases.
-- Ascending `created_at_ms` lets SQLite scan backwards in `(created_at_ms DESC, rowid DESC)`
-- order without a temporary B-tree.
CREATE INDEX IF NOT EXISTS llm_calls_conversation
    ON llm_calls(conversation_id, created_at_ms);
