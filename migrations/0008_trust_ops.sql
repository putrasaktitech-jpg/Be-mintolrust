-- Domain: trust_ops
-- Menyimpan objek media R2, sesi diagnosa AI, outbox_events, remote_configs, tiket CS, sengketa & audit log admin.

CREATE TABLE trust_ops.media_objects (
    id                UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_account_id  UUID NOT NULL,
    purpose           TEXT NOT NULL CHECK (purpose IN ('KTP', 'SELFIE', 'SKCK', 'JOB_BEFORE', 'JOB_AFTER', 'WARRANTY', 'DAMAGE', 'EXTRAS')),
    r2_bucket         TEXT NOT NULL,
    r2_key            TEXT NOT NULL UNIQUE,
    content_type      TEXT NOT NULL,
    size_bytes        BIGINT NOT NULL CHECK (size_bytes > 0),
    status            TEXT NOT NULL DEFAULT 'PENDING_UPLOAD' CHECK (status IN ('PENDING_UPLOAD', 'READY', 'REJECTED')),
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_media_objects_owner ON trust_ops.media_objects(owner_account_id, created_at DESC);

CREATE TABLE trust_ops.diagnosis_sessions (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id           UUID NOT NULL,
    engine               TEXT NOT NULL CHECK (engine IN ('rules', 'gemini')),
    entries_json         JSONB NOT NULL DEFAULT '[]'::jsonb,
    recommended_service  TEXT,
    ai_turns             INT NOT NULL DEFAULT 0 CHECK (ai_turns >= 0),
    prefill_json         JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE trust_ops.outbox_events (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    topic         TEXT NOT NULL,
    priority      TEXT NOT NULL CHECK (priority IN ('CRITICAL', 'HIGH', 'NORMAL', 'LOW')),
    payload_json  JSONB NOT NULL,
    status        TEXT NOT NULL DEFAULT 'PENDING' CHECK (status IN ('PENDING', 'PROCESSING', 'DONE', 'DEAD')),
    attempts      INT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_run_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_error    TEXT,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_outbox_events_poll ON trust_ops.outbox_events(status, priority, next_run_at)
WHERE status IN ('PENDING', 'PROCESSING');

CREATE TABLE trust_ops.remote_configs (
    key         TEXT PRIMARY KEY,
    value_json  JSONB NOT NULL,
    updated_by  UUID,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE trust_ops.support_tickets (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id  UUID NOT NULL,
    order_id    UUID,
    category    TEXT NOT NULL,
    subject     TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'OPEN' CHECK (status IN ('OPEN', 'IN_PROGRESS', 'RESOLVED', 'CLOSED')),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE trust_ops.support_messages (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    ticket_id    UUID NOT NULL REFERENCES trust_ops.support_tickets(id) ON DELETE CASCADE,
    sender_id    UUID NOT NULL,
    sender_role  TEXT NOT NULL CHECK (sender_role IN ('USER', 'CS', 'SYSTEM')),
    body         TEXT NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE trust_ops.damage_reports (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id      UUID NOT NULL,
    reporter_id   UUID NOT NULL,
    description   TEXT NOT NULL,
    photo_r2_keys TEXT[] NOT NULL DEFAULT '{}',
    claim_rp      BIGINT NOT NULL DEFAULT 0 CHECK (claim_rp >= 0),
    status        TEXT NOT NULL DEFAULT 'OPEN' CHECK (status IN ('OPEN', 'INVESTIGATING', 'APPROVED', 'REJECTED', 'SETTLED')),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE trust_ops.admin_audit_logs (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    actor_id      UUID NOT NULL,
    method        TEXT NOT NULL,
    path          TEXT NOT NULL,
    target_id     TEXT,
    payload_json  JSONB NOT NULL DEFAULT '{}'::jsonb,
    ip_addr       TEXT NOT NULL DEFAULT '',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_admin_audit_logs_actor_created ON trust_ops.admin_audit_logs(actor_id, created_at DESC);
