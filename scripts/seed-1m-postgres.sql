-- 1,000,000 rows for checking the table data viewer by hand (PostgreSQL 12+).
-- Run:  psql -U postgres -d postgres -f scripts/seed-1m-postgres.sql
-- Creates the schema `nc_seed` and its table `customers` (dropped first).

DROP SCHEMA IF EXISTS nc_seed CASCADE;
CREATE SCHEMA nc_seed;

CREATE TABLE nc_seed.customers (
    id          BIGINT         PRIMARY KEY,
    "tên khách" VARCHAR(100)   NOT NULL,
    email       VARCHAR(120)   NOT NULL,
    city        VARCHAR(60),
    balance     NUMERIC(14, 2) NOT NULL DEFAULT 0,
    active      BOOLEAN        NOT NULL DEFAULT TRUE,
    note        TEXT,
    created_at  TIMESTAMPTZ    NOT NULL
);

INSERT INTO nc_seed.customers (id, "tên khách", email, city, balance, active, note, created_at)
SELECT
    i,
    (ARRAY['Nguyễn', 'Trần', 'Lê', 'Phạm', 'Hoàng', 'Võ'])[1 + i % 6]
        || ' ' || (ARRAY['An', 'Bình', 'Chi', 'Dũng', 'Hà'])[1 + i % 5] || ' ' || i,
    'user' || i || '@example.com',
    CASE WHEN i % 10 = 0 THEN NULL
         ELSE (ARRAY['Hà Nội', 'Đà Nẵng', 'Huế', 'TP. Hồ Chí Minh'])[1 + (i / 1000) % 4] END,
    round(((i - 1) % 100000) / 7.0, 2),
    i % 3 <> 0,
    CASE WHEN i % 97 = 0 THEN repeat('Ghi chú dài. ', 6000) END,
    TIMESTAMPTZ '2026-01-01 00:00:00+07' + (i - 1) * INTERVAL '1 minute'
FROM generate_series(1, 1000000) AS i;

ANALYZE nc_seed.customers;
SELECT count(*) AS rows_seeded FROM nc_seed.customers;
