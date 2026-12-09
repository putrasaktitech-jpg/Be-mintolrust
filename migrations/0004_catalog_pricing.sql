-- Domain: catalog_pricing
-- Menyimpan wilayah kecamatan (PostGIS), katalog layanan V1, promo dengan Zero-Loss Guardrail & permintaan layanan.

CREATE TABLE catalog_pricing.wilayah_districts (
    bps_code           TEXT PRIMARY KEY,
    province           TEXT NOT NULL,
    regency            TEXT NOT NULL,
    district           TEXT NOT NULL,
    normalized_aliases TEXT[] NOT NULL DEFAULT '{}',
    center_point       GEOGRAPHY(Point, 4326) NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_wilayah_districts_aliases_gin ON catalog_pricing.wilayah_districts USING GIN (normalized_aliases);
CREATE INDEX idx_wilayah_districts_center_gist ON catalog_pricing.wilayah_districts USING GIST (center_point);

CREATE TABLE catalog_pricing.services (
    code                        TEXT PRIMARY KEY,
    pillar                      TEXT NOT NULL,
    category                    TEXT NOT NULL,
    name                        TEXT NOT NULL,
    per_unit                    BOOLEAN NOT NULL DEFAULT TRUE,
    is_inspection               BOOLEAN NOT NULL DEFAULT FALSE,
    supports_destination        BOOLEAN NOT NULL DEFAULT FALSE,
    requires_same_gender_safety BOOLEAN NOT NULL DEFAULT FALSE,
    variants_json               JSONB NOT NULL DEFAULT '[]'::jsonb,
    intake_schema_json          JSONB NOT NULL DEFAULT '[]'::jsonb,
    checklist_schema_json       JSONB NOT NULL DEFAULT '[]'::jsonb,
    warranty_days               INT NOT NULL DEFAULT 7 CHECK (warranty_days >= 0),
    is_active                   BOOLEAN NOT NULL DEFAULT TRUE,
    created_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE catalog_pricing.promos (
    id                                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    code                               TEXT NOT NULL UNIQUE,
    kind                               TEXT NOT NULL CHECK (kind IN ('FIXED_RP', 'PERCENT_BPS')),
    value                              BIGINT NOT NULL CHECK (value > 0),
    max_discount_rp                    BIGINT NOT NULL CHECK (max_discount_rp >= 0),
    monthly_budget_rp                  BIGINT NOT NULL CHECK (monthly_budget_rp >= 0),
    budget_used_rp                     BIGINT NOT NULL DEFAULT 0 CHECK (budget_used_rp >= 0),
    min_net_margin_rp                  BIGINT NOT NULL DEFAULT 0 CHECK (min_net_margin_rp >= 0),
    max_discount_per_phone_monthly_rp  BIGINT NOT NULL CHECK (max_discount_per_phone_monthly_rp >= 0),
    quota_per_phone                    INT NOT NULL DEFAULT 1 CHECK (quota_per_phone >= 1),
    is_active                          BOOLEAN NOT NULL DEFAULT TRUE,
    starts_at                          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ends_at                            TIMESTAMPTZ,
    created_at                         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (budget_used_rp <= monthly_budget_rp)
);

CREATE TABLE catalog_pricing.promo_redemptions (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    promo_id     UUID NOT NULL REFERENCES catalog_pricing.promos(id) ON DELETE CASCADE,
    phone_hash   TEXT NOT NULL,
    account_id   UUID NOT NULL,
    order_id     UUID NOT NULL UNIQUE,
    discount_rp  BIGINT NOT NULL CHECK (discount_rp >= 0),
    status       TEXT NOT NULL CHECK (status IN ('RESERVED', 'USED', 'RELEASED')),
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_promo_redemptions_phone_month ON catalog_pricing.promo_redemptions(promo_id, phone_hash, created_at DESC);

CREATE TABLE catalog_pricing.promo_claims (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    promo_id    UUID NOT NULL REFERENCES catalog_pricing.promos(id) ON DELETE CASCADE,
    account_id  UUID NOT NULL,
    claimed_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (promo_id, account_id)
);

CREATE TABLE catalog_pricing.service_demands (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id     UUID NOT NULL,
    service_code   TEXT NOT NULL REFERENCES catalog_pricing.services(code) ON DELETE CASCADE,
    district_code  TEXT NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
