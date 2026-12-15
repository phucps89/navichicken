/**
 * Databases the E2E specs connect to. CI creates the `nc_e2e` users,
 * databases and the Mongo collection (see the `e2e` job in
 * .github/workflows/ci.yml); locally, point these at throwaway MySQL 8 /
 * PostgreSQL / Redis 7 / MongoDB 7 servers (never a server holding real data):
 *
 * - `NC_E2E_MYSQL_URI`    (default `mysql://nc_e2e:<password>@127.0.0.1:3306/nc_e2e`)
 * - `NC_E2E_POSTGRES_URI` (default `postgres://nc_e2e:<password>@127.0.0.1:5432/nc_e2e`)
 * - `NC_E2E_REDIS_URI`    (default `redis://127.0.0.1:6379/0`)
 * - `NC_E2E_MONGO_URI`    (default `mongodb://127.0.0.1:27017/nc_e2e`)
 *
 * The SQL users need to create tables in the database. Every run creates new
 * tables, Redis keys and Mongo documents (unique names), so nothing has to be
 * cleaned up between runs. The Mongo database must already hold the
 * collection `MONGO_COLLECTION` (the app has no "create collection"):
 * `mongosh "$NC_E2E_MONGO_URI" --eval 'db.createCollection("e2e_items")'`.
 */

/** The password CI gives the `nc_e2e` users (a throwaway test value). */
export const DEFAULT_DB_PASSWORD = "ncE2ePassw0rd7319";

export interface TestDb {
  /** Label used in connection names. */
  label: string;
  /** Connection URI pasted into the connection form. */
  uri: string;
  /** The password inside the URI: must never be found on disk in clear. */
  password: string;
}

function db(label: string, envVar: string, fallback: string): TestDb {
  const uri = process.env[envVar] || fallback;
  return { label, uri, password: decodeURIComponent(new URL(uri).password) };
}

export const MYSQL = db("MySQL", "NC_E2E_MYSQL_URI", `mysql://nc_e2e:${DEFAULT_DB_PASSWORD}@127.0.0.1:3306/nc_e2e`);
export const POSTGRES = db(
  "Postgres",
  "NC_E2E_POSTGRES_URI",
  `postgres://nc_e2e:${DEFAULT_DB_PASSWORD}@127.0.0.1:5432/nc_e2e`,
);

export const REDIS = db("Redis", "NC_E2E_REDIS_URI", "redis://127.0.0.1:6379/0");
export const MONGO = db("MongoDB", "NC_E2E_MONGO_URI", "mongodb://127.0.0.1:27017/nc_e2e");

/** The collection of `MONGO`'s database the Mongo spec writes to (created beforehand, see above). */
export const MONGO_COLLECTION = "e2e_items";

/** The data dir of this session (set by wdio.conf.ts before the app starts). */
export function dataDir(): string {
  const dir = process.env.NC_DATA_DIR;
  if (!dir) throw new Error("NC_DATA_DIR is not set: run the specs through `pnpm e2e`");
  return dir;
}
