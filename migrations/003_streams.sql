-- Distinct databases, including parallel test clusters, never share a stream.
ALTER TABLE rf_settings ADD COLUMN queue_id uuid NOT NULL DEFAULT gen_random_uuid();
ALTER TABLE rf_workers ADD COLUMN runners jsonb NOT NULL DEFAULT '[]';
ALTER TABLE rf_executions ADD COLUMN stream_id text, ADD COLUMN published_at timestamptz;
CREATE INDEX rf_outbox ON rf_executions (published_at NULLS FIRST, id) WHERE status = 'new';
