-- Durable background jobs. One row is pending, claimed or dead; a finished job
-- is deleted.
CREATE TABLE job_queue (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    kind            TEXT NOT NULL,
    payload_version INTEGER NOT NULL,
    payload         TEXT NOT NULL,
    job_key         TEXT,
    status          TEXT NOT NULL DEFAULT 'pending',
    attempts        INTEGER NOT NULL DEFAULT 0,
    -- Fences a claim. Unlike attempts, it never goes down.
    claims          INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMP NOT NULL,
    claimed_at      TIMESTAMP,
    expires_at      TIMESTAMP,
    failure         TEXT,
    diagnostic      TEXT,
    terminal_at     TIMESTAMP,
    created_at      TIMESTAMP NOT NULL
);

-- At most one pending and one dead job per kind and key. Jobs without a key are
-- never equal to one another here. The queue keeps a key to one claimed job by
-- claiming only a pending job whose key has none.
CREATE UNIQUE INDEX job_queue_pending_key ON job_queue (kind, job_key) WHERE status = 'pending';
CREATE UNIQUE INDEX job_queue_dead_key ON job_queue (kind, job_key) WHERE status = 'dead';

CREATE INDEX job_queue_due ON job_queue (kind, next_attempt_at, id) WHERE status = 'pending';
CREATE INDEX job_queue_lapsing ON job_queue (kind, claimed_at) WHERE status = 'claimed';
CREATE INDEX job_queue_dead_letters ON job_queue (terminal_at DESC, id DESC) WHERE status = 'dead';
