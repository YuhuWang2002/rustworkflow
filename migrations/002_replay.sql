-- API-level retries. Request bodies may contain passwords. Persist only
-- a keyed fingerprint and the public API response, never the raw request.
CREATE TABLE rf_replays (
    key text PRIMARY KEY,
    fingerprint bytea NOT NULL,
    response jsonb NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '24 hours'
);
CREATE INDEX rf_replays_expiration ON rf_replays(expires_at);
