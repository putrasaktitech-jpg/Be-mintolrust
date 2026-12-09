-- E0-3: Ekstensi inti PostgreSQL + PostGIS dan pemisahan 7 schema domain (Aturan DOMA).
-- Prinsip: dilarang membuat foreign key keras lintas schema domain agar modul mudah dipisah di masa depan.

CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
CREATE EXTENSION IF NOT EXISTS pgcrypto;
CREATE EXTENSION IF NOT EXISTS postgis;

CREATE SCHEMA IF NOT EXISTS identity;
CREATE SCHEMA IF NOT EXISTS partner;
CREATE SCHEMA IF NOT EXISTS catalog_pricing;
CREATE SCHEMA IF NOT EXISTS orders_dispatch;
CREATE SCHEMA IF NOT EXISTS realtime_comms;
CREATE SCHEMA IF NOT EXISTS ledger_payments;
CREATE SCHEMA IF NOT EXISTS trust_ops;
