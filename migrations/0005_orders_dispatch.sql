-- Domain: orders_dispatch
-- Menyimpan order state machine, penawaran mitra, foto kerja, biaya tambahan, rating, klaim garansi & release.
-- Catatan DOMA: `customer_id`, `mitra_id`, `service_code` disimpan tanpa FK keras lintas schema.

CREATE TABLE orders_dispatch.orders (
    id                           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    code                         TEXT NOT NULL UNIQUE,
    customer_id                  UUID NOT NULL,
    mitra_id                     UUID,
    preferred_mitra_id           UUID,
    service_code                 TEXT NOT NULL,
    variant_code                 TEXT NOT NULL DEFAULT '',
    units                        INT NOT NULL DEFAULT 1 CHECK (units >= 1),
    price_per_unit_rp            BIGINT NOT NULL CHECK (price_per_unit_rp >= 0),
    items_json                   JSONB NOT NULL DEFAULT '[]'::jsonb,
    status                       TEXT NOT NULL CHECK (status IN (
        'SEARCHING', 'ASSIGNED', 'ON_THE_WAY', 'ARRIVED',
        'IN_PROGRESS', 'AWAITING_PAYMENT', 'COMPLETED', 'CANCELLED', 'EXPIRED'
    )),
    subtotal_rp                  BIGINT NOT NULL CHECK (subtotal_rp >= 0),
    app_fee_rp                   BIGINT NOT NULL CHECK (app_fee_rp >= 0),
    partner_commission_rp        BIGINT NOT NULL CHECK (partner_commission_rp >= 0),
    promo_discount_rp            BIGINT NOT NULL DEFAULT 0 CHECK (promo_discount_rp >= 0),
    extras_total_rp              BIGINT NOT NULL DEFAULT 0 CHECK (extras_total_rp >= 0),
    locked_total_rp              BIGINT NOT NULL CHECK (locked_total_rp >= 0),
    mitra_share_rp               BIGINT NOT NULL DEFAULT 0 CHECK (mitra_share_rp >= 0),
    cancellation_fee_rp          BIGINT NOT NULL DEFAULT 0 CHECK (cancellation_fee_rp >= 0),
    cancellation_fee_paid_rp     BIGINT NOT NULL DEFAULT 0 CHECK (cancellation_fee_paid_rp >= 0),
    cancellation_fee_waived      BOOLEAN NOT NULL DEFAULT FALSE,
    safety_compensation_rp       BIGINT NOT NULL DEFAULT 0 CHECK (safety_compensation_rp >= 0),
    tip_rp                       BIGINT NOT NULL DEFAULT 0 CHECK (tip_rp >= 0),
    tip_paid_at                  TIMESTAMPTZ,
    start_code_4digit            TEXT NOT NULL,
    district_code                TEXT NOT NULL,
    location                     GEOGRAPHY(Point, 4326) NOT NULL,
    dest_address_line            TEXT,
    dest_district_code           TEXT,
    dest_location                GEOGRAPHY(Point, 4326),
    visit_date                   DATE NOT NULL,
    visit_slot                   TEXT NOT NULL CHECK (visit_slot IN ('ASAP', 'PAGI', 'SIANG', 'SORE', 'MALAM')),
    rescheduled_at               TIMESTAMPTZ,
    search_expires_at            TIMESTAMPTZ NOT NULL,
    partner_gender               TEXT,
    safety_consent_at            TIMESTAMPTZ,
    recipient_relation           TEXT,
    intake_json                  JSONB NOT NULL DEFAULT '{}'::jsonb,
    checklist_json               JSONB NOT NULL DEFAULT '[]'::jsonb,
    customer_check_json          JSONB NOT NULL DEFAULT '{}'::jsonb,
    warranty_until               TIMESTAMPTZ,
    assigned_at                  TIMESTAMPTZ,
    departed_at                  TIMESTAMPTZ,
    arrived_at                   TIMESTAMPTZ,
    started_at                   TIMESTAMPTZ,
    work_done_at                 TIMESTAMPTZ,
    paid_at                      TIMESTAMPTZ,
    cancelled_at                 TIMESTAMPTZ,
    cancelled_by                 TEXT,
    created_at                   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at                   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_orders_customer_created ON orders_dispatch.orders(customer_id, created_at DESC);
CREATE INDEX idx_orders_mitra_status ON orders_dispatch.orders(mitra_id, status);
CREATE INDEX idx_orders_searching_expires ON orders_dispatch.orders(status, search_expires_at);
CREATE INDEX idx_orders_location_gist ON orders_dispatch.orders USING GIST (location);
CREATE INDEX idx_orders_dest_location_gist ON orders_dispatch.orders USING GIST (dest_location);

CREATE TABLE orders_dispatch.order_offers (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id        UUID NOT NULL REFERENCES orders_dispatch.orders(id) ON DELETE CASCADE,
    mitra_id        UUID NOT NULL,
    status          TEXT NOT NULL CHECK (status IN ('PENDING', 'ACCEPTED', 'DECLINED', 'EXPIRED', 'SUPERSEDED')),
    decline_reason  TEXT,
    expires_at      TIMESTAMPTZ NOT NULL,
    responded_at    TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_order_offers_mitra_status ON orders_dispatch.order_offers(mitra_id, status, expires_at);
CREATE INDEX idx_order_offers_order ON orders_dispatch.order_offers(order_id);

CREATE TABLE orders_dispatch.order_photos (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id    UUID NOT NULL REFERENCES orders_dispatch.orders(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL CHECK (kind IN ('BEFORE', 'AFTER')),
    slot        TEXT NOT NULL,
    r2_key      TEXT NOT NULL,
    ai_verdict  TEXT,
    ai_reason   TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_order_photos_order ON orders_dispatch.order_photos(order_id);

CREATE TABLE orders_dispatch.order_extras (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id      UUID NOT NULL REFERENCES orders_dispatch.orders(id) ON DELETE CASCADE,
    description   TEXT NOT NULL,
    amount_rp     BIGINT NOT NULL CHECK (amount_rp >= 10000),
    photo_r2_key  TEXT,
    status        TEXT NOT NULL DEFAULT 'PENDING' CHECK (status IN ('PENDING', 'APPROVED', 'DECLINED')),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_order_extras_order ON orders_dispatch.order_extras(order_id);

CREATE TABLE orders_dispatch.order_ratings (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id    UUID NOT NULL UNIQUE REFERENCES orders_dispatch.orders(id) ON DELETE CASCADE,
    mitra_id    UUID NOT NULL,
    stars       INT NOT NULL CHECK (stars BETWEEN 1 AND 5),
    kebersihan  INT NOT NULL CHECK (kebersihan BETWEEN 1 AND 5),
    ketepatan   INT NOT NULL CHECK (ketepatan BETWEEN 1 AND 5),
    komunikasi  INT NOT NULL CHECK (komunikasi BETWEEN 1 AND 5),
    harga       INT NOT NULL CHECK (harga BETWEEN 1 AND 5),
    tags        TEXT[] NOT NULL DEFAULT '{}',
    comment     TEXT NOT NULL DEFAULT '',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE orders_dispatch.warranty_claims (
    id                     UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id               UUID NOT NULL REFERENCES orders_dispatch.orders(id) ON DELETE CASCADE,
    mitra_id               UUID NOT NULL,
    status                 TEXT NOT NULL CHECK (status IN ('OPEN', 'SCHEDULED', 'RESOLVED', 'ESCALATED', 'REJECTED')),
    description            TEXT NOT NULL,
    visit_date             DATE,
    visit_slot             TEXT,
    preferred_slots        TEXT[] NOT NULL DEFAULT '{}',
    photo_r2_keys          TEXT[] NOT NULL DEFAULT '{}',
    resolve_photo_r2_keys  TEXT[] NOT NULL DEFAULT '{}',
    customer_confirmed_at  TIMESTAMPTZ,
    escalation_reason      TEXT,
    scheduled_at           TIMESTAMPTZ,
    resolved_at            TIMESTAMPTZ,
    created_at             TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_warranty_claims_order ON orders_dispatch.warranty_claims(order_id);

CREATE TABLE orders_dispatch.job_releases (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id    UUID NOT NULL REFERENCES orders_dispatch.orders(id) ON DELETE CASCADE,
    mitra_id    UUID NOT NULL,
    reason      TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE orders_dispatch.customer_flags (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    customer_id  UUID NOT NULL,
    flag_type    TEXT NOT NULL,
    reason       TEXT NOT NULL,
    created_by   UUID NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
