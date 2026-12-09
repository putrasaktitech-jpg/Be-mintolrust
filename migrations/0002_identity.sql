-- Domain: identity
-- Menyimpan akun pengguna, PIN Argon2id, rotasi refresh token, perangkat, consent UU PDP, OTP & alamat pelanggan.

CREATE TABLE identity.accounts (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    phone_e164  TEXT NOT NULL UNIQUE,
    name        TEXT NOT NULL DEFAULT '',
    role        TEXT NOT NULL CHECK (role IN ('CUSTOMER', 'MITRA', 'SUPERADMIN', 'FINANCE', 'OPS_MITRA', 'CS')),
    banned_at   TIMESTAMPTZ,
    deleted_at  TIMESTAMPTZ,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE identity.account_pins (
    account_id       UUID PRIMARY KEY REFERENCES identity.accounts(id) ON DELETE CASCADE,
    argon2_hash      TEXT NOT NULL,
    failed_attempts  INT NOT NULL DEFAULT 0 CHECK (failed_attempts >= 0),
    locked_until     TIMESTAMPTZ,
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE identity.refresh_tokens (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id  UUID NOT NULL REFERENCES identity.accounts(id) ON DELETE CASCADE,
    audience    TEXT NOT NULL CHECK (audience IN ('customer', 'mitra', 'admin')),
    family_id   UUID NOT NULL,
    token_hash  TEXT NOT NULL UNIQUE,
    expires_at  TIMESTAMPTZ NOT NULL,
    revoked_at  TIMESTAMPTZ,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_refresh_tokens_account_id ON identity.refresh_tokens(account_id);
CREATE INDEX idx_refresh_tokens_family_id ON identity.refresh_tokens(family_id);

CREATE TABLE identity.devices (
    push_token             TEXT PRIMARY KEY,
    account_id             UUID NOT NULL REFERENCES identity.accounts(id) ON DELETE CASCADE,
    audience               TEXT NOT NULL CHECK (audience IN ('customer', 'mitra', 'admin')),
    platform               TEXT NOT NULL CHECK (platform IN ('android', 'ios', 'web')),
    device_id              TEXT NOT NULL,
    integrity_verified_at  TIMESTAMPTZ,
    updated_at             TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_devices_account_id ON identity.devices(account_id);

CREATE TABLE identity.user_consents (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id    UUID NOT NULL REFERENCES identity.accounts(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL,
    version       TEXT NOT NULL,
    accepted_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    withdrawn_at  TIMESTAMPTZ,
    UNIQUE (account_id, kind, version)
);

CREATE TABLE identity.otp_challenges (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    phone_e164   TEXT NOT NULL,
    audience     TEXT NOT NULL CHECK (audience IN ('customer', 'mitra', 'admin')),
    code_hash    TEXT NOT NULL,
    attempts     INT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    expires_at   TIMESTAMPTZ NOT NULL,
    consumed_at  TIMESTAMPTZ,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_otp_challenges_phone_created ON identity.otp_challenges(phone_e164, created_at DESC);

CREATE TABLE identity.customer_addresses (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id     UUID NOT NULL REFERENCES identity.accounts(id) ON DELETE CASCADE,
    label          TEXT NOT NULL,
    contact_name   TEXT NOT NULL,
    address_line   TEXT NOT NULL,
    access_note    TEXT NOT NULL DEFAULT '',
    district_code  TEXT NOT NULL,
    location       GEOGRAPHY(Point, 4326) NOT NULL,
    last_used_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_customer_addresses_account ON identity.customer_addresses(account_id);
CREATE INDEX idx_customer_addresses_location_gist ON identity.customer_addresses USING GIST (location);
