-- Domain: ledger_payments
-- Menyimpan payment_invoices (DOKU SNAP), Double-Entry Ledger (append-only), & batch payout BI-Fast.
-- Aturan keras: debit_rp >= 0, credit_rp >= 0, idempotency_key unik, dan ledger_entries dilarang UPDATE/DELETE.

CREATE TABLE ledger_payments.payment_invoices (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id      UUID NOT NULL,
    purpose       TEXT NOT NULL CHECK (purpose IN ('ORDER_PAYMENT', 'TIP', 'CANCELLATION_FEE')),
    provider      TEXT NOT NULL,
    external_ref  TEXT NOT NULL UNIQUE,
    method        TEXT NOT NULL CHECK (method IN ('QRIS', 'VA', 'SIMULATOR')),
    va_number     TEXT,
    qr_string     TEXT,
    amount_rp     BIGINT NOT NULL CHECK (amount_rp > 0),
    status        TEXT NOT NULL CHECK (status IN ('PENDING', 'PAID', 'EXPIRED', 'FAILED', 'REFUNDED')),
    needs_refund  BOOLEAN NOT NULL DEFAULT FALSE,
    expires_at    TIMESTAMPTZ NOT NULL,
    paid_at       TIMESTAMPTZ,
    refunded_at   TIMESTAMPTZ,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_payment_invoices_order ON ledger_payments.payment_invoices(order_id, purpose);

CREATE TABLE ledger_payments.ledger_accounts (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    code          TEXT NOT NULL UNIQUE,
    owner_id      UUID,
    account_type  TEXT NOT NULL CHECK (account_type IN ('ASSET', 'LIABILITY', 'REVENUE', 'RESERVE', 'EXPENSE')),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE ledger_payments.ledger_journals (
    id               UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    idempotency_key  TEXT NOT NULL UNIQUE,
    reference_type   TEXT NOT NULL,
    reference_id     UUID NOT NULL,
    description      TEXT NOT NULL DEFAULT '',
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_ledger_journals_ref ON ledger_payments.ledger_journals(reference_type, reference_id);

CREATE TABLE ledger_payments.ledger_entries (
    id                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    journal_id         UUID NOT NULL REFERENCES ledger_payments.ledger_journals(id) ON DELETE RESTRICT,
    ledger_account_id  UUID NOT NULL REFERENCES ledger_payments.ledger_accounts(id) ON DELETE RESTRICT,
    debit_rp           BIGINT NOT NULL CHECK (debit_rp >= 0),
    credit_rp          BIGINT NOT NULL CHECK (credit_rp >= 0),
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK ((debit_rp > 0 AND credit_rp = 0) OR (credit_rp > 0 AND debit_rp = 0))
);

CREATE INDEX idx_ledger_entries_journal ON ledger_payments.ledger_entries(journal_id);
CREATE INDEX idx_ledger_entries_account ON ledger_payments.ledger_entries(ledger_account_id, created_at DESC);

CREATE OR REPLACE FUNCTION ledger_payments.prevent_ledger_entry_mutation()
RETURNS TRIGGER AS $$
BEGIN
    RAISE EXCEPTION 'ledger_entries bersifat append-only; gunakan jurnal pembalik untuk koreksi';
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER trg_ledger_entries_append_only
BEFORE UPDATE OR DELETE ON ledger_payments.ledger_entries
FOR EACH ROW
EXECUTE FUNCTION ledger_payments.prevent_ledger_entry_mutation();

CREATE TABLE ledger_payments.payout_batches (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    period_start  DATE NOT NULL,
    period_end    DATE NOT NULL,
    status        TEXT NOT NULL CHECK (status IN ('DRAFT', 'APPROVED', 'PROCESSING', 'COMPLETED', 'FAILED')),
    approved_by   UUID,
    processed_at  TIMESTAMPTZ,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE ledger_payments.payout_items (
    id                     UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    batch_id               UUID NOT NULL REFERENCES ledger_payments.payout_batches(id) ON DELETE RESTRICT,
    mitra_id               UUID NOT NULL,
    amount_rp              BIGINT NOT NULL CHECK (amount_rp > 0),
    bank_code              TEXT NOT NULL,
    account_number_masked  TEXT NOT NULL,
    doku_ref               TEXT,
    status                 TEXT NOT NULL CHECK (status IN ('PENDING', 'SENT', 'SETTLED', 'FAILED')),
    created_at             TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at             TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_payout_items_batch ON ledger_payments.payout_items(batch_id);
CREATE INDEX idx_payout_items_mitra ON ledger_payments.payout_items(mitra_id);
