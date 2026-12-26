CREATE TABLE rf_settings (
    id boolean PRIMARY KEY DEFAULT true CHECK(id),
    key_check bytea NOT NULL
);

CREATE TABLE rf_credentials (
    id text PRIMARY KEY,
    name text NOT NULL UNIQUE,
    description text,
    secret bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE rf_workflows (
    id text PRIMARY KEY,
    version_id text NOT NULL,
    published text,
    archived boolean NOT NULL DEFAULT false,
    revision integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE rf_versions (
    id text PRIMARY KEY,
    workflow_id text NOT NULL REFERENCES rf_workflows ON DELETE CASCADE,
    doc jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX rf_history ON rf_versions (workflow_id, created_at DESC);

-- Only published versions have trigger registrations.
CREATE TABLE rf_hooks (
    method text NOT NULL,
    path text NOT NULL,
    workflow_id text NOT NULL REFERENCES rf_workflows ON DELETE CASCADE,
    node text NOT NULL,
    PRIMARY KEY(method, path)
);
CREATE INDEX rf_hook_workflow ON rf_hooks(workflow_id);
CREATE TABLE rf_timers (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workflow_id text NOT NULL REFERENCES rf_workflows ON DELETE CASCADE,
    node text NOT NULL,
    rule jsonb NOT NULL,
    due timestamptz NOT NULL
);
CREATE INDEX rf_due ON rf_timers (due);
CREATE INDEX rf_timer_workflow ON rf_timers(workflow_id);

-- An execution is the durable job. No dual write to an external queue.
CREATE TABLE rf_executions (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    workflow_id text NOT NULL,
    snapshot jsonb NOT NULL,
    start_node text NOT NULL,
    input jsonb NOT NULL,
    mode text NOT NULL,
    status text NOT NULL DEFAULT 'new' CHECK(status IN ('new','running','success','error','canceled','crashed')),
    worker text,
    attempts integer NOT NULL DEFAULT 0,
    lease_until timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    stopped_at timestamptz,
    result jsonb,
    retry_of bigint,
    retry_success_id bigint,
    idem_key text,
    UNIQUE (workflow_id, mode, idem_key)
);
CREATE INDEX rf_fifo ON rf_executions (id) WHERE status='new';
CREATE INDEX rf_leases ON rf_executions (lease_until) WHERE status='running';
CREATE INDEX rf_by_flow ON rf_executions (workflow_id,id DESC);
CREATE INDEX rf_prune ON rf_executions (stopped_at) WHERE stopped_at IS NOT NULL;
CREATE TABLE rf_workers (
    id text PRIMARY KEY,
    concurrency integer NOT NULL,
    last_seen timestamptz NOT NULL DEFAULT now()
);
