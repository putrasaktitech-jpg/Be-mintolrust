-- Domain: partner. Pendaftaran, data kerja, kabar mitra, dan favorit dari aplikasi.

-- REGISTERING = akun sudah masuk tetapi berkasnya belum dikirim atau diminta diperbaiki.
-- PENDING_SKCK = berkas lengkap, tinggal SKCK asli.
ALTER TABLE partner.mitras
    DROP CONSTRAINT mitras_status_check,
    ADD CONSTRAINT mitras_status_check CHECK (status IN (
        'INVITED', 'REGISTERING', 'PENDING_SKCK', 'PENDING_REVIEW', 'ACTIVE', 'SUSPENDED', 'BANNED')),
    ADD COLUMN bio TEXT,
    ADD COLUMN submitted_at TIMESTAMPTZ,
    ADD COLUMN reviewed_at TIMESTAMPTZ,
    ADD COLUMN rejection_reason TEXT,
    ADD COLUMN standards_acknowledged_at TIMESTAMPTZ;

UPDATE partner.mitras SET reviewed_at = updated_at WHERE status = 'ACTIVE';

ALTER TABLE partner.mitra_kyc_checks
    ADD COLUMN ktp_media_id UUID,
    ADD COLUMN selfie_media_id UUID,
    ADD COLUMN skck_media_id UUID,
    ADD COLUMN skck_verified_at TIMESTAMPTZ,
    ADD COLUMN video_consent_media_id UUID;

-- Layanan yang sudah terbukti dikuasai. `mitras.services` adalah pilihan mitra di antaranya.
CREATE TABLE partner.mitra_services (
    mitra_id           UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    service_code       TEXT NOT NULL,
    status             TEXT NOT NULL DEFAULT 'ACTIVE' CHECK (status IN ('ACTIVE', 'PAUSED', 'REMOVED')),
    reason             TEXT,
    paused_until       TIMESTAMPTZ,
    decided_at         TIMESTAMPTZ,
    appeal_note        TEXT,
    appeal_status      TEXT CHECK (appeal_status IN ('PENDING', 'REJECTED')),
    appeal_answer      TEXT,
    appealed_at        TIMESTAMPTZ,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (mitra_id, service_code)
);

CREATE TABLE partner.mitra_posts (
    id                UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    kind              TEXT NOT NULL CHECK (kind IN ('PENGUMUMAN', 'PELATIHAN')),
    title             TEXT NOT NULL,
    body              TEXT NOT NULL,
    duration_minutes  INT CHECK (duration_minutes > 0),
    created_by        UUID NOT NULL,
    archived_at       TIMESTAMPTZ,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_mitra_posts_kind ON partner.mitra_posts(kind, created_at DESC) WHERE archived_at IS NULL;

CREATE TABLE partner.mitra_post_reads (
    post_id   UUID NOT NULL REFERENCES partner.mitra_posts(id) ON DELETE CASCADE,
    mitra_id  UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    read_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (post_id, mitra_id)
);

CREATE TABLE partner.customer_favorites (
    account_id  UUID NOT NULL,
    mitra_id    UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (account_id, mitra_id)
);
