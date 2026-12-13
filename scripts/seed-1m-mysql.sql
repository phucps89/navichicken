-- 1,000,000 rows for checking the table data viewer by hand (MySQL 8.0+).
-- Run:  mysql -u root -p < scripts/seed-1m-mysql.sql
-- Creates the database `nc_seed` and its table `customers` (dropped first).

DROP DATABASE IF EXISTS nc_seed;
CREATE DATABASE nc_seed CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
USE nc_seed;

CREATE TABLE customers (
    id          BIGINT UNSIGNED NOT NULL PRIMARY KEY,
    `tên khách` VARCHAR(100)    NOT NULL,
    email       VARCHAR(120)    NOT NULL,
    city        VARCHAR(60)     NULL,
    balance     DECIMAL(14, 2)  NOT NULL DEFAULT 0,
    active      BOOLEAN         NOT NULL DEFAULT TRUE,
    note        MEDIUMTEXT      NULL,
    created_at  DATETIME        NOT NULL
);

-- Recursive CTEs stop at cte_max_recursion_depth (1000 by default):
-- build 0..999 once, then cross it with itself.
SET SESSION cte_max_recursion_depth = 1000;
-- A plain table: MySQL cannot read a temporary table twice in one query.
CREATE TABLE seq (n INT NOT NULL PRIMARY KEY);
INSERT INTO seq (n)
WITH RECURSIVE s (n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM s WHERE n < 999)
SELECT n FROM s;

INSERT INTO customers (id, `tên khách`, email, city, balance, active, note, created_at)
SELECT
    a.n * 1000 + b.n + 1,
    CONCAT(ELT(1 + (a.n + b.n) % 6, 'Nguyễn', 'Trần', 'Lê', 'Phạm', 'Hoàng', 'Võ'),
           ' ', ELT(1 + b.n % 5, 'An', 'Bình', 'Chi', 'Dũng', 'Hà'), ' ', a.n * 1000 + b.n + 1),
    CONCAT('user', a.n * 1000 + b.n + 1, '@example.com'),
    IF(b.n % 10 = 0, NULL, ELT(1 + a.n % 4, 'Hà Nội', 'Đà Nẵng', 'Huế', 'TP. Hồ Chí Minh')),
    ROUND((a.n * 1000 + b.n) % 100000 / 7, 2),
    (a.n + b.n) % 3 <> 0,
    IF(b.n % 97 = 0, REPEAT('Ghi chú dài. ', 6000), NULL),
    TIMESTAMP('2026-01-01 00:00:00') + INTERVAL (a.n * 1000 + b.n) MINUTE
FROM seq a CROSS JOIN seq b;

DROP TABLE seq;
SELECT COUNT(*) AS rows_seeded FROM customers;
