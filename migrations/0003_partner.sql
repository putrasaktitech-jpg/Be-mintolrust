-- Domain: partner
-- Menyimpan profil 535 mitra basis Krayo & mitra baru, e-KYC, rekening bank (cooldown 24j), kualifikasi & blacklist.
-- Catatan DOMA: `account_id` dan `order_id` disimpan sebagai UUID referensi tanpa FK lintas schema.

CREATE TABLE partner.mitras (
    id                     UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    phone_e164             TEXT NOT NULL UNIQUE,
    account_id             UUID UNIQUE,
    name                   TEXT NOT NULL,
    gender                 TEXT NOT NULL DEFAULT 'UNKNOWN' CHECK (gender IN ('L', 'P', 'UNKNOWN')),
    status                 TEXT NOT NULL DEFAULT 'INVITED' CHECK (status IN ('INVITED', 'PENDING_REVIEW', 'ACTIVE', 'SUSPENDED', 'BANNED')),
    quality_score          INT NOT NULL DEFAULT 100 CHECK (quality_score BETWEEN 0 AND 100),
    categories             TEXT[] NOT NULL DEFAULT '{}',
    services               TEXT[] NOT NULL DEFAULT '{}',
    work_days              INT[] NOT NULL DEFAULT '{1,2,3,4,5,6,7}',
    work_start             INT NOT NULL DEFAULT 8 CHECK (work_start BETWEEN 0 AND 23),
    work_end               INT NOT NULL DEFAULT 20 CHECK (work_end BETWEEN 1 AND 24),
    off_from               DATE,
    off_until              DATE,
    is_online              BOOLEAN NOT NULL DEFAULT FALSE,
    district_code          TEXT NOT NULL DEFAULT '',
    current_location       GEOGRAPHY(Point, 4326),
    last_selfie_at         TIMESTAMPTZ,
    last_selfie_r2_key     TEXT,
    terms_version          TEXT,
    terms_accepted_at      TIMESTAMPTZ,
    criova_technician_id   TEXT UNIQUE,
    criova_profile_status  TEXT,
    created_at             TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at             TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_mitras_matching ON partner.mitras(status, is_online, district_code);
CREATE INDEX idx_mitras_location_gist ON partner.mitras USING GIST (current_location);

CREATE TABLE partner.mitra_kyc_checks (
    id                    UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    mitra_id              UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    provider_name         TEXT NOT NULL,
    provider_ref          TEXT,
    nik_hash              TEXT NOT NULL,
    nik_encrypted         TEXT NOT NULL,
    ktp_r2_key            TEXT NOT NULL,
    selfie_r2_key         TEXT NOT NULL,
    skck_r2_key           TEXT,
    skck_is_receipt       BOOLEAN NOT NULL DEFAULT FALSE,
    skck_due_at           TIMESTAMPTZ,
    video_consent_r2_key  TEXT,
    status                TEXT NOT NULL DEFAULT 'PENDING' CHECK (status IN ('PENDING', 'VERIFIED', 'REJECTED')),
    reject_reason         TEXT,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_mitra_kyc_checks_mitra ON partner.mitra_kyc_checks(mitra_id);
CREATE INDEX idx_mitra_kyc_checks_nik_hash ON partner.mitra_kyc_checks(nik_hash);

CREATE TABLE partner.mitra_bank_accounts (
    id                     UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    mitra_id               UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    bank_code              TEXT NOT NULL,
    account_number         TEXT NOT NULL,
    holder_name            TEXT NOT NULL,
    status                 TEXT NOT NULL DEFAULT 'PENDING_REVIEW' CHECK (status IN ('PENDING_REVIEW', 'VERIFIED', 'REJECTED')),
    is_active              BOOLEAN NOT NULL DEFAULT TRUE,
    payout_cooldown_until  TIMESTAMPTZ NOT NULL DEFAULT (NOW() + INTERVAL '24 hours'),
    created_at             TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at             TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_mitra_bank_accounts_mitra ON partner.mitra_bank_accounts(mitra_id, is_active);

CREATE TABLE partner.mitra_qualifications (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    mitra_id                UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    category                TEXT NOT NULL,
    level                   INT NOT NULL DEFAULT 1 CHECK (level >= 1),
    safety_passed           BOOLEAN NOT NULL DEFAULT FALSE,
    quiz_failures           INT NOT NULL DEFAULT 0 CHECK (quiz_failures >= 0),
    quiz_locked_until       TIMESTAMPTZ,
    quiz_passed_at          TIMESTAMPTZ,
    practical_passed_at     TIMESTAMPTZ,
    certificate_no          TEXT UNIQUE,
    certificate_expires_at  TIMESTAMPTZ,
    audit_orders_left       INT NOT NULL DEFAULT 0 CHECK (audit_orders_left >= 0),
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (mitra_id, category)
);

CREATE TABLE partner.mitra_invites (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    mitra_id    UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    order_id    UUID NOT NULL,
    channel     TEXT NOT NULL DEFAULT 'whatsapp',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_mitra_invites_mitra_created ON partner.mitra_invites(mitra_id, created_at DESC);

CREATE TABLE partner.partner_blacklist (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    nik_hash    TEXT NOT NULL UNIQUE,
    reason      TEXT NOT NULL,
    created_by  UUID NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
