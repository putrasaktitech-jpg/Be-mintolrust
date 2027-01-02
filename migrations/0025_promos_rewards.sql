-- Promo bersyarat, voucher pribadi, poin, dan ajak teman. Satu pesanan memakai satu potongan.

ALTER TABLE catalog_pricing.promos
    ALTER COLUMN code DROP NOT NULL,
    ADD COLUMN title TEXT,
    ADD COLUMN min_subtotal_rp BIGINT NOT NULL DEFAULT 0 CHECK (min_subtotal_rp >= 0),
    ADD COLUMN audience TEXT NOT NULL DEFAULT 'ALL'
        CHECK (audience IN ('ALL', 'NEW', 'WINBACK', 'PLAN')),
    -- Kosong = semua.
    ADD COLUMN services TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN categories TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN slots TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN quiet_only BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN asap_allowed BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN quota_total INT CHECK (quota_total > 0),
    -- Voucher pribadi hanya terlihat oleh nomor ini.
    ADD COLUMN owner_phone_hash TEXT,
    ADD COLUMN owner_account_id UUID;
UPDATE catalog_pricing.promos SET title = 'Promo ' || code;
ALTER TABLE catalog_pricing.promos
    ADD CONSTRAINT promos_has_name CHECK (code IS NOT NULL OR title IS NOT NULL);
CREATE INDEX idx_promos_owner ON catalog_pricing.promos(owner_phone_hash) WHERE owner_phone_hash IS NOT NULL;
CREATE INDEX idx_promo_redemptions_month
    ON catalog_pricing.promo_redemptions(created_at) WHERE status IN ('RESERVED', 'USED');

INSERT INTO catalog_pricing.promos
    (title, kind, value, max_discount_rp, min_subtotal_rp, monthly_budget_rp,
     max_discount_per_phone_monthly_rp, audience, quota_per_phone, quiet_only, asap_allowed, is_active)
VALUES
    ('Pesanan pertama', 'PERCENT_BPS', 4000, 15000, 100000, 2000000, 0, 'NEW', 1, FALSE, TRUE, TRUE),
    ('Hemat jam sepi', 'PERCENT_BPS', 1500, 12000, 100000, 2000000, 0, 'ALL', 1, TRUE, FALSE, FALSE);

CREATE TABLE catalog_pricing.reward_accounts (
    account_id    UUID PRIMARY KEY,
    referral_code TEXT UNIQUE,
    referred_by   UUID,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_reward_accounts_referred ON catalog_pricing.reward_accounts(referred_by);

CREATE TABLE catalog_pricing.reward_events (
    id         UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id UUID NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN
        ('WELCOME', 'CHECKIN', 'ORDER_COMPLETED', 'RATING', 'REFERRAL', 'EXCHANGE')),
    ref_id     TEXT NOT NULL,
    points     BIGINT NOT NULL,
    day        DATE NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (account_id, kind, ref_id)
);

-- Hadiah sekali seumur nomor; tetap tercatat walau akunnya dihapus.
CREATE TABLE catalog_pricing.reward_phone_claims (
    phone_hash TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('WELCOME', 'FIRST_ORDER')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (phone_hash, kind)
);

ALTER TABLE orders_dispatch.orders
    -- Asal `promo_discount_rp`; kosong = tanpa potongan atau promo dari versi lama.
    ADD COLUMN discount_kind TEXT CHECK (discount_kind IN ('PROMO', 'POINTS', 'GROUP')),
    ADD COLUMN discount_label TEXT,
    -- Pelanggan level Gold: ditawarkan dulu ke mitra dengan nilai tertinggi.
    ADD COLUMN top_rated_first BOOLEAN NOT NULL DEFAULT FALSE;
