# Navichicken Phase 2 (Redis and MongoDB) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make Navichicken the daily tool for Redis and MongoDB, as spec §1 promises ("cho Redis/Mongo sau Phase 2"): Redis standalone/TLS/ACL/db index/SSH and direct Cluster, a SCAN-only key browser with a separator tree, type-specific viewers and editors (string, hash, list, set, zset, stream), TTL, a command console with history, INFO/clients/slowlog; MongoDB by URI (`mongodb://`, `mongodb+srv://`) or form with TLS, authSource, replica set and SSH (one node, `directConnection`), an explorer of databases/collections/views/indexes, documents as a table and a JSON tree, find/aggregate editors with `explain`, document and index editing with confirmation, and JSON/CSV export. Every Phase 1 safety rule (§10) and secret rule (§11) applies to both. Runs on macOS, Windows and Linux.

**Architecture:** Two new driver crates (`nc-driver-redis`, `nc-driver-mongo`) plug into the existing `DriverRegistry` through two new paradigm traits defined in `nc-core` (`KeyValueConnection`, `DocumentConnection`), reached from `Connection::as_key_value()` / `as_document()` exactly as SQL drivers are reached through `as_sql()`. The app engine (`src-tauri/src/engine`) gains a Redis and a Mongo module that reuse the Phase 1 connect pipeline (tunnel → TLS → auth → ping), the safety gate (`evaluate`, single-use confirmation tokens), the `ResultStore` and history; drivers enforce read-only themselves as the second layer. The UI adds a Redis browser tab and Mongo collection/query tabs, chosen by the driver's `paradigm`, not by kind.

**Tech Stack:** Phase 1 stack unchanged, plus: `redis` (redis-rs; features `tokio-comp`, `cluster-async`, `tokio-rustls-comp`), `tokio-rustls` 0.26 (rustls 0.23, `aws_lc_rs`), `mongodb` 3 with its default rustls TLS (no `openssl-tls`), `bson` through `mongodb::bson`, `webpki-roots` 1 (moved into `nc-core`), `testcontainers-modules` features `redis` + `mongo`. Frontend: `@codemirror/lang-json`, `@tanstack/react-virtual`.

**Spec:** `docs/superpowers/specs/2026-12-12-navichicken-design.md`. Read §2, §3, §5–§8, §10, §11, §13–§16, §19 and §15 "Phase 2: Redis và MongoDB" before starting. This plan cites sections as "spec §N".

## Pre-flight amendments

Applied from `.superpowers/sdd/2026-12-13-navichicken-phase-2/preflight.md` per the rulings in `progress.md` ("Pre-flight"):
- F01: Tasks 1, 4, 16, 17 (and 18, 19) regenerate `bindings.ts` and fix UI callers so `pnpm -C ui typecheck` passes in the same commit.
- F02: `KeyValueConnection::classify(db, argv)` (Tasks 1, 10, 18).
- F03: `KvConsole::stopper()` closes the console connection from outside its mutex (Tasks 1, 10, 18).
- F04: cluster console gets its own `ClusterConnection`; `MULTI`/`EXEC`/`DISCARD`/`WATCH`/`UNWATCH` refused in cluster mode (Task 10).
- F05: `KvOverview.nodes` from `CLUSTER NODES`; `overview()` tested on Redis 6.2 (Task 8).
- F06: READ = no `write` flag and not in the admin-write list; `INFO`/`TIME`/`ROLE` are reads (Task 6).
- F07: console refuses `KEYS` (Task 6).
- F08: Mongo URIs are split by hand before `Url::parse` via `split_mongo_uri` (Tasks 3, 16).
- F09: single-host Mongo URIs with other parameters stay `Endpoint::Uri` (Task 16).
- F10: Mongo split keeps the secret-parameter refusal, adds `tlsCertificateKeyFilePassword` (Task 3).
- F11: the op-confirm slot is touched only by calls that present or issue a token (Task 17).
- F12: `DocWrite::preview` (Tasks 1, 19, 25).
- F13: dangerous Mongo ops show only the gate dialog with `DocWrite::preview` text (Tasks 25, 26).
- F14: `mongo_find` takes `origin: FindOrigin` (Tasks 19, 25, 26).
- F15: the collection tab releases the previous page result (Task 25).
- F16: grid edits of keys containing `.` or starting with `$` use `ReplaceById` (Tasks 1, 25).
- F17: `$date` cells use the Phase 1 `Timestamp` format (`+00:00`) (Task 1).
- F18: compile fixes for exhaustive `DataSourceKind` matches (Task 1).
- F19: `nc-core` (`base64`) and `nc-testkit` (`serde_json`) `Cargo.toml` (Task 1).
- F20: Redis parser/classifier live in `nc-core::kv` (Task 6); FakeDocs uses strict JSON (Task 1).
- F21: valid cargo filters; integration tests grouped in modules (Tasks 3, 7–10, 13–15).
- F22: already-passing tests kept as regression tests (Tasks 3, 4).
- F23: `ACL SETUSER` redaction is a separate pass (Task 3).
- F24: `transfer/export.rs` passes `None` (Task 4).
- F25: `TlsFixture { cert_pem, key_pem, ca_pem }` (Task 5).
- F26: fixed `REDIS_TLS_SAN_HOST` + `tcp_override` (Task 7).
- F27: `ensure_crypto_provider()` before every connect (Tasks 7, 13).
- F28: SRV failure test rewritten as an integration test (Task 13).
- F29: Mongo read-only flag captured (Task 13).
- F30: reopen-warning test stops inside `MULTI` (Task 24).
- F31: `ValueEditor` mounted in `RedisTab` (Task 23).
- F32: `autosave.ts`, `history/queries.ts`, vitest paths (Tasks 4, 21).
- F33: shell fixtures use `pretty = false`; non-constructor values format as canonical EJSON (Tasks 11, 25).
- F34: `kind_from_flags` fallback is built in Task 10.
- F35: `engine/data.rs` returns `session.wrong_paradigm` (Task 16).
- F36: `NC_E2E_REDIS_URI` / `NC_E2E_MONGO_URI` (Task 27).
- F37: Redis items: binary > 1 KiB and text > 64 KiB are previews (spec §7.1); inline `DocRow.ejson` follows the same rule (Tasks 1, 8, 10, 19, 23).
- F38: Redis console unsent line not autosaved; Mongo collection-tab QueryBar state persisted with the tab (Tasks 4, 21, 25).
- F39: console `DEL`/`UNLINK` are ordinary writes (Prod-only confirm); browser Delete always confirms; README documents it (Tasks 1, 6, 24, 27).
- F40: `FlushAll.name` filled from `OpenConnection.config.name` (Task 18).
- F41: form disables `VerifyCa` for Redis cluster (Task 20).
- F42: `lib.rs` in Modify lists (Tasks 8–10, 12, 14, 15).
- F43: bindings test names (Task 18).
- F44: engine edits in `sessions.rs` / `run.rs` (Task 17).
- F45: default-port claim dropped, port test kept (Task 16).

## Global Constraints

- Platforms: macOS (arm64 + x64, `.dmg` universal), Windows (`.msi`), Linux (`.AppImage` + `.deb`); CI build + unit test + lint on all three. New drivers use rustls only (no system OpenSSL), so they build on all three.
- Supported servers (spec §6.3): "Redis 6–7, MongoDB 5–8". Integration tests run Redis 7 and Mongo 7 (spec §16) plus one smoke test each on Redis 6.2 and Mongo 5.0. Redis commands used by the app stay within the Redis 6.0 command set.
- Passwords, private keys and passphrases never appear in plaintext in config files, logs, export files, frontend memory or error messages (spec §2). A password pasted inside a `redis://`, `rediss://`, `mongodb://` or `mongodb+srv://` URI goes to `SecretStore`; the stored URI has none. Frontend only sees `has_secret`.
- Key browsing uses `SCAN` only: the app never sends `KEYS` (spec §15 "không bao giờ dùng `KEYS *`").
- Read-only (spec §10) is enforced in two layers: the app gate (`evaluate`) and the driver itself. Redis: write-command table; Mongo: insert/update/delete/drop and `$out`/`$merge` stages. A command or operation that cannot be classified counts as a **write**.
- `FLUSHDB`/`FLUSHALL` always need confirmation (every environment); on Prod every write needs confirmation and `FLUSHALL` needs the connection name typed back (spec §10).
- IPC errors are `{ code, params, detail }`; every new code is added to `nc_core::codes` and translated as `errors.<code>` in `en.json` and `vi.json` (checked by `src-tauri/tests/error_codes_translated.rs`).
- IPC values: `Bytes` > **1 KB** and `Text` > **64 KB** are previews; integers beyond ±(2^53 − 1) and every Decimal/Decimal128 cross as strings. Redis keys, fields, members and values are binary-safe end to end (`IpcBytes`).
- Defaults: connect timeout **10 s**; SSH keepalive **30 s**; result buffer **100,000 rows or 256 MB**; first page **500**; Redis key separator **`:`** (spec §15).
- DNS uses the OS resolver (`getaddrinfo`); only the SRV/TXT lookup of `mongodb+srv://` goes through the Mongo driver's resolver, and its failure must point the user to entering a host list (spec §8.2).
- SSH tunnel listens on `127.0.0.1`, random port. Mongo through SSH is one node with `directConnection=true`; Redis Cluster is never tunnelled; the form shows both warnings (spec §8.3).
- Cancel (spec §8.4): Mongo uses `killOp`; Redis has no server-side cancel (bounded SCAN batches; a running console command is abandoned by dropping its connection).
- No JavaScript/mongosh shell (spec §15, §19): every Mongo operation goes through structured JSON editors.
- A new IPC command is registered in `src-tauri/src/bindings.rs`, `src-tauri/build.rs` (`COMMANDS`) and `src-tauri/capabilities/default.json`; `ui/src/ipc/bindings.ts` is regenerated (`cargo test -p nc-app -- --ignored export_bindings`) and CI fails on drift. Every task that changes an IPC-visible type or command regenerates it in the same commit and makes the minimal UI fix so `pnpm -C ui typecheck` passes.
- `profile.db` migrations are append-only; this phase adds V4 (`user_version` 3 → 4).
- i18n `vi` + `en`, same key set (`pnpm -C ui check-i18n`); no hard-coded display strings in JSX.
- Coverage of `nc-core`, `nc-secrets`, `nc-profile` ≥ **80%** line; `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, `tsc --noEmit`, ESLint clean.
- Integration tests: `cargo test --workspace --features integration` (Docker; images from `scripts/build-test-images.sh`), each driver crate forwarding `integration` to `nc-testkit/integration`.
- Drivers never log commands, arguments, URIs or documents; console lines and Mongo queries reach history only through `HistoryRepo` (which redacts).

## Review Focus

1. **Huge Redis keys and values** (100 MB string, hash with 1M fields, list with 10M elements, a 10 MB hash value): viewers read windows (`HSCAN`/`SSCAN`/`LRANGE`/`ZRANGE`/`XRANGE` with a count), never `HGETALL`/`SMEMBERS`/`LRANGE 0 -1`; text items over 64 KiB and binary items over 1 KiB arrive as previews carrying their full length (spec §7.1); a full load is capped at 64 MiB (`run.cell_too_large`); deleting uses `UNLINK`. Tests: Task 8 `redis_huge_values_are_paged_and_previewed`, Task 9 `redis_delete_uses_unlink`.
2. **Binary-unsafe keys and values** (key `b"\xff\xfe:\x00k"`, value with NUL bytes and invalid UTF-8): cross IPC as `IpcBytes::Base64`, never lossy UTF-8; edit, rename, TTL and delete hit the exact bytes; the key tree keeps such keys as unsplit leaves. Tests: Task 1 `ipc_bytes_roundtrip_non_utf8`, Task 9 `redis_binary_key_edit_rename_delete_roundtrip`, Task 22 `keyTree_keeps_non_utf8_keys_as_leaves`.
3. **BSON types through an edit** (ObjectId, Decimal128 `"0.1"`, Int64 `9007199254740993`, Int32 `1` vs Double `1.0`, dates before 1970 and with milliseconds, Binary subtype 0 and 4, Timestamp, Regex, MinKey/MaxKey, `null` vs missing, nested arrays, field order, keys containing `.` or `$`): a document opened in the editor and saved unchanged is BSON-identical on the server. Tests: Task 11 `shell_json_roundtrip_preserves_every_bson_type` (proptest), Task 15 `mongo_edit_unchanged_document_is_bson_identical`, Task 25 `ejsonDisplay_matches_rust_fixture`.
4. **Read-only bypass attempts** (Redis `MULTI` + queued `SET`, `EVAL`/`EVALSHA`/`FCALL`, `sort k store d`, `GEORADIUS … STORE`, mixed-case names, unknown/module commands, `CONFIG SET`, `SCRIPT LOAD`; Mongo `$out`/`$merge` as last stage, inside `$facet`, `$lookup.pipeline` or `$unionWith`, or written `"$merge"`): each is refused with `safety.read_only_blocked` by the driver even when the app gate is skipped. Tests: Task 6 `classify_read_only_bypass_attempts`, Task 10 `console_read_only_blocks_queued_write_in_multi`, Task 12 `guard_blocks_out_merge_anywhere`, Task 15 `mongo_read_only_driver_refuses_writes_and_merge`.
5. **Mongo URIs with a password in multi-host or SRV form** (`mongodb://u:p%40ss@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin`, `mongodb+srv://u:p@cluster0.example.net/`): the password moves to `SecretStore`, the stored URI and every log line lack it, the endpoint stays a URI; an SRV name the resolver cannot answer (zero-trust DNS) fails with `mongo.srv_lookup_failed` and the UI suggests a host list. Tests: Task 3 `split_mongo_multi_host_uri_password` + `redact_mongo_multi_host_uri`, Task 13 `mongo_srv_lookup_failure_maps_code`, Task 16 `parse_mongo_srv_uri_keeps_uri_endpoint_and_splits_password`.

---

## File Structure

```
navichicken/
├── Cargo.toml                                   # + members nc-driver-redis, nc-driver-mongo
├── scripts/build-test-images.sh                 # + nc-test-redis-cluster image
├── crates/
│   ├── nc-core/src/
│   │   ├── config.rs                            # DataSourceKind::{Redis, Mongo}; split_mongo_uri, Mongo-aware split_uri_password
│   │   ├── driver.rs                            # Connection::as_key_value / as_document; Paradigm serde
│   │   ├── value.rs                             # IpcBytes
│   │   ├── kv.rs              (new)             # KeyValueConnection, KvConsole, KvBytes, KvOp, KvReply, scan/value types
│   │   ├── kv/cmdline.rs      (new)             # redis-cli style line → argv (no redis dependency)
│   │   ├── kv/commands.rs     (new)             # Redis command table → StatementKind / refused
│   │   ├── document.rs        (new)             # DocumentConnection, FindRequest, DocWrite, ejson_cell, flatten_page
│   │   ├── sql/classify.rs                      # DangerReason::{FlushDb, FlushAll, DeleteKeys, DeleteDocuments}
│   │   ├── error.rs                             # new codes (Task 1 list)
│   │   ├── redact.rs                            # HELLO AUTH, ACL SETUSER, MIGRATE AUTH/AUTH2, CONFIG SET pairs
│   │   └── tls.rs                               # client_config / server_verifier moved from nc-driver-postgres
│   ├── nc-driver-postgres/src/tls.rs            # thin wrapper over nc_core::tls::client_config
│   ├── nc-profile/src/
│   │   ├── migrations.rs                        # V4: query_history.language, editor_tabs.kind (sql | mongo_query | mongo_collection)
│   │   ├── repo/{history,tabs}.rs               # HistoryLanguage, EditorTabKind
│   │   └── transfer/{bundle,import,export}.rs   # history language (serde default) in .ncprofile
│   ├── nc-driver-redis/
│   │   ├── Cargo.toml
│   │   ├── src/lib.rs                           # driver(), validate
│   │   ├── src/connect.rs                       # standalone (own TLS stream) + cluster; RedisConnection
│   │   ├── src/errors.rs                        # RedisError → NcError
│   │   ├── src/browse.rs                        # overview, scan, key_info, read_value
│   │   ├── src/write.rs                         # KvOp → commands / Lua scripts
│   │   ├── src/console.rs                       # RedisConsole (KvConsole)
│   │   ├── src/server.rs                        # INFO, CLIENT LIST, SLOWLOG parsing
│   │   └── tests/redis.rs                       # integration
│   ├── nc-driver-mongo/
│   │   ├── Cargo.toml
│   │   ├── src/lib.rs                           # driver(), validate
│   │   ├── src/shell_json.rs                    # relaxed JSON + shell constructors ↔ BSON, canonical EJSON
│   │   ├── src/guard.rs                         # $out/$merge detection, aggregate classification
│   │   ├── src/connect.rs                       # ClientOptions, TLS, SSH override; MongoConnection
│   │   ├── src/errors.rs                        # mongodb::error::Error → NcError
│   │   ├── src/read.rs                          # explorer, find, aggregate, explain, count, killOp canceller
│   │   ├── src/write.rs                         # DocWrite execution
│   │   ├── tests/fixtures/shell_syntax.json     # canonical EJSON ↔ shell text pairs (shared with UI tests)
│   │   └── tests/mongo.rs                       # integration
│   └── nc-testkit/
│       ├── src/{fake_kv,fake_docs}.rs (new)     # FakeKv, FakeDocs drivers
│       ├── src/containers.rs                    # redis, redis_cluster, mongo fixtures
│       └── docker/redis-cluster/{Dockerfile,start.sh}
├── src-tauri/
│   ├── build.rs, capabilities/default.json, src/bindings.rs   # 25 new commands
│   └── src/
│       ├── state.rs                             # register redis + mongo drivers
│       ├── ipc/types.rs                         # DriverInfoView.paradigm
│       ├── commands/uri.rs                      # redis/rediss/mongodb/mongodb+srv parsing
│       ├── commands/{redis,mongo}.rs (new)      # thin Tauri commands
│       ├── commands/history.rs                  # search_history language filter
│       └── engine/
│           ├── connect.rs                       # tunnel_target for multi-host Mongo URIs
│           ├── data.rs                          # dialect_of / sql_conn: session.wrong_paradigm for non-SQL
│           ├── run.rs                           # gate_kinds, GatedOutcome, ResultOwner, ResultStore
│           ├── sessions.rs                      # Engine::close, kv()/doc() accessors, console sessions, op confirm slot
│           ├── redis.rs, redis/tests.rs (new)   # Redis engine (FakeKv tests)
│           └── mongo.rs, mongo/tests.rs (new)   # Mongo engine (FakeDocs tests)
├── ui/src/
│   ├── app/{tabsStore,TabsHost,tabActions}.ts(x)          # tab kinds redis, mongo_collection, mongo_query
│   ├── features/safety/{ConfirmDialog.tsx,useGatedCall.ts}
│   ├── features/sql-editor/autosave.ts                    # EditorTab.kind; mongo_query / mongo_collection tabs
│   ├── features/history/queries.ts                        # search_history language
│   ├── features/table-data/WhereInput.tsx                 # RESERVED per SQL kind only
│   ├── features/connections/{ConnectionForm,RedisOptions,MongoOptions,formModel}.tsx|ts
│   ├── features/explorer/{RedisTree,MongoTree}.tsx
│   ├── features/redis/                          # RedisTab, KeyBrowser, keyTree, KeyHeader, NewKeyDialog,
│   │                                            # ValueEditor, viewers/*, bytes, Console, consoleModel, ServerPanel, queries
│   ├── features/mongo/                          # MongoCollectionTab, QueryBar, DocResultView, DocGrid, JsonTree,
│   │                                            # ejsonDisplay, DocumentDialog, MongoQueryTab, ExplainView,
│   │                                            # IndexManager, mongoTabState, queries
│   └── i18n/{en,vi}.json
├── ui/e2e/{redis.e2e.ts,mongo.e2e.ts}
└── docs/{INSTALL.md, acceptance/phase-2.md}, README.md, README.vi.md
```

---

## Milestone A: Core contracts (no database, no UI)

### Task 1: `nc-core` paradigm contracts, danger reasons, error codes and fake drivers

**Files:**
- Create: `crates/nc-core/src/{kv,document}.rs`, `crates/nc-testkit/src/{fake_kv,fake_docs}.rs`
- Modify: `crates/nc-core/src/{lib,config,driver,value,error}.rs`, `crates/nc-core/src/sql/classify.rs`, `crates/nc-core/src/safety.rs`, `crates/nc-core/Cargo.toml` (`base64`), `crates/nc-testkit/src/{lib,fake_driver}.rs`, `crates/nc-testkit/Cargo.toml` (`serde_json`), `src-tauri/src/commands/uri.rs`, `src-tauri/src/engine/data.rs`, `ui/src/i18n/{en,vi}.json` (translations of the new codes and confirm reasons), `ui/src/ipc/bindings.ts` (regenerated), `ui/src/features/table-data/WhereInput.tsx`, `ui/src/features/safety/{ConfirmDialog.tsx,ConfirmDialog.test.tsx}`
- Test: `#[cfg(test)]` modules in the same files, `crates/nc-testkit/tests/{fake_kv,fake_docs}.rs`, `ui/src/features/safety/ConfirmDialog.test.tsx`

**Interfaces:**
- Consumes: `Connection`, `ExecSink`/`ExecEvent`, `QueryCanceller`, `StatementKind`, `evaluate`, `Value::to_ipc`, `BYTES_PREVIEW_LIMIT`/`TEXT_PREVIEW_LIMIT`, `confirmReasonText` (Phase 1).
- Produces (all IPC-facing types derive `Serialize`/`Deserialize` and `#[cfg_attr(feature = "specta", derive(specta::Type))]`):
  - `DataSourceKind::{MySql, Postgres, Redis, Mongo}`; `Paradigm` gains `Serialize` + specta, `rename_all = "snake_case"`.
  - `Connection::as_key_value(&self) -> Option<&dyn KeyValueConnection> { None }`, `Connection::as_document(&self) -> Option<&dyn DocumentConnection> { None }`.
  - `value.rs`: `pub enum IpcBytes { Utf8(String), Base64(String) }` (tag `t`, content `v`); `IpcBytes::from_bytes(&[u8]) -> IpcBytes` (`Utf8` only when valid UTF-8); `IpcBytes::to_bytes(&self) -> NcResult<Vec<u8>>` (bad base64 → `ipc.invalid_bytes`).
  - `kv.rs`:
    - `pub struct KvBytes(pub Vec<u8>)` with `#[serde(into = "IpcBytes", try_from = "IpcBytes")]`; its specta type is `IpcBytes`.
    - Constants: `KV_TEXT_PREVIEW: usize = TEXT_PREVIEW_LIMIT` (65,536), `KV_BYTES_PREVIEW: usize = BYTES_PREVIEW_LIMIT` (1,024), `KV_FULL_VALUE_MAX: usize = 64 * 1024 * 1024`, `DEFAULT_SCAN_LIMIT: u32 = 1000`, `MAX_SCAN_LIMIT: u32 = 10_000`, `SCAN_COUNT: u32 = 1000`, `MAX_SCAN_CALLS: u32 = 100`, `CONSOLE_MAX_ELEMENTS: usize = 10_000`, `DEFAULT_KEY_SEPARATOR: &str = ":"`.
    - `KeyType::{String, Hash, List, Set, ZSet, Stream, Other(String)}`; `KvMode::{Standalone, Cluster}`; `KvNode { id: String, addr: String, primary: bool }`; `KvDatabase { index: u32, keys: u64 }`; `KvOverview { mode: KvMode, nodes: Vec<KvNode>, databases: Vec<KvDatabase>, separator: String }`.
    - `ScanRequest { db: u32, cursor: Option<String>, pattern: Option<KvBytes>, key_type: Option<KeyType>, limit: u32 }`; `ScanPage { keys: Vec<KeyEntry>, cursor: Option<String> }` (`None` = scan finished); `KeyEntry { key: KvBytes, key_type: KeyType }`.
    - `KeyInfo { key: KvBytes, key_type: KeyType, ttl_ms: Option<i64>, length: u64, encoding: Option<String>, memory_bytes: Option<u64> }`.
    - `KvItem { bytes: KvBytes, len: u64 }` (`len` is the full length); `KvItem::from_prefix(prefix: Vec<u8>, len: u64) -> KvItem` is the one preview rule (spec §7.1): a prefix that is UTF-8 text (a cut final character allowed) keeps up to `KV_TEXT_PREVIEW` bytes, cut at a character boundary; anything else keeps `KV_BYTES_PREVIEW` bytes; `ZItem { member: KvItem, score: String }`; `StreamEntry { id: String, fields: Vec<(KvItem, KvItem)> }`; `StreamGroup { name: String, consumers: u64, pending: u64, last_delivered_id: String }`.
    - `ValueRequest::{String { full: bool }, HashField { field: KvBytes }, Hash { cursor: Option<String>, count: u32, pattern: Option<KvBytes> }, List { start: i64, count: u32 }, Set { cursor: Option<String>, count: u32, pattern: Option<KvBytes> }, ZSet { start: u64, count: u32, rev: bool }, Stream { from: Option<String>, count: u32, rev: bool }}`.
    - `ValuePage::{String { value: KvItem }, Field { value: KvItem }, Hash { entries: Vec<(KvItem, KvItem)>, cursor: Option<String> }, List { start: i64, items: Vec<KvItem>, total: u64 }, Set { members: Vec<KvItem>, cursor: Option<String> }, ZSet { start: u64, items: Vec<ZItem>, total: u64 }, Stream { entries: Vec<StreamEntry>, next: Option<String>, total: u64, groups: Vec<StreamGroup> }}`.
    - `NewKeyValue::{String(KvBytes), Hash(Vec<(KvBytes, KvBytes)>), List(Vec<KvBytes>), Set(Vec<KvBytes>), ZSet(Vec<(KvBytes, String)>), Stream(Vec<(KvBytes, KvBytes)>)}`.
    - `KvOp::{SetString { key, value, keep_ttl: bool }, HashSet { key, field, value }, HashDel { key, fields: Vec<KvBytes> }, ListSet { key, index: i64, expected: KvBytes, value }, ListPush { key, values: Vec<KvBytes>, head: bool }, ListRemoveAt { key, index: i64, expected: KvBytes }, SetAdd { key, members }, SetRem { key, members }, SetReplace { key, old, new }, ZAdd { key, member, score: String }, ZRem { key, members }, ZReplace { key, old, new, score: String }, StreamAdd { key, id: Option<String>, fields: Vec<(KvBytes, KvBytes)> }, StreamDel { key, ids: Vec<String> }, Expire { key, ttl_ms: u64 }, Persist { key }, Rename { key, new_key }, Delete { keys: Vec<KvBytes> }, Create { key, value: NewKeyValue, ttl_ms: Option<u64> }}` (all keys/values `KvBytes`).
    - `impl KvOp { pub fn kind(&self) -> StatementKind; pub fn preview(&self) -> String }`. `Delete` → `Dangerous(DeleteKeys { count })` so the gate confirms browser deletes in every environment **(plan decision: one confirmation path for deletes instead of an extra UI-only dialog; console `DEL`/`UNLINK` stay ordinary writes, confirmed only on Prod per spec §10, and the README states the difference)**; every other op → `Write`. `preview` renders redis-cli syntax with redis-cli quoting (`"\xff"`, `"\x00"`), each argument cut at 200 chars.
    - `KvReply::{Nil, Int(i64), Simple(String), Bulk(KvItem), Double(String), Bool(bool), Error(String), Array(Vec<KvReply>), Map(Vec<(KvReply, KvReply)>), Set(Vec<KvReply>), Omitted { count: u64 }}`.
    - `InfoSection { name: String, entries: Vec<(String, String)> }`; `ClientEntry { fields: Vec<(String, String)> }`; `SlowlogEntry { id: u64, timestamp: i64, duration_us: u64, args: Vec<String>, client: Option<String>, client_name: Option<String> }`.
    - `#[async_trait] pub trait KvConsole: Send { async fn run(&mut self, argv: &[Vec<u8>]) -> NcResult<KvReply>; fn db(&self) -> u32; fn in_multi(&self) -> bool; async fn is_alive(&mut self) -> bool; fn stopper(&self) -> Arc<dyn QueryCanceller>; }`. `stopper()` is taken once when the console opens and kept outside the console's mutex; cancelling it closes the console's own connection, so a running `run` (e.g. `BLPOP k 0`) ends with `session.connection_lost` and the console is dead.
    - `#[async_trait] pub trait KeyValueConnection: Send + Sync { async fn overview(&self) -> NcResult<KvOverview>; async fn scan(&self, req: &ScanRequest) -> NcResult<ScanPage>; async fn key_info(&self, db: u32, key: &[u8]) -> NcResult<Option<KeyInfo>>; async fn read_value(&self, db: u32, key: &[u8], req: &ValueRequest) -> NcResult<ValuePage>; async fn apply(&self, db: u32, op: &KvOp) -> NcResult<KvReply>; async fn classify(&self, db: u32, argv: &[Vec<u8>]) -> NcResult<StatementKind>; async fn open_console(&self, db: u32) -> NcResult<Box<dyn KvConsole>>; async fn info(&self, node: Option<&str>) -> NcResult<Vec<InfoSection>>; async fn client_list(&self, node: Option<&str>) -> NcResult<Vec<ClientEntry>>; async fn slowlog(&self, node: Option<&str>, count: u32) -> NcResult<Vec<SlowlogEntry>>; }`. `classify` fails only with `redis.parse_error`/`redis.command_refused`; its `db` is the database the command runs in (a console passes `console.db()`), so `FlushDb { db }` reflects a `SELECT`.
  - `document.rs`:
    - `CollectionKind::{Collection, View, TimeSeries}`; `CollectionInfo { name: String, kind: CollectionKind }`; `IndexInfo { name: String, keys: String /*canonical EJSON*/, unique: bool, sparse: bool, ttl_secs: Option<i64> }`; `DocTarget { database: String, collection: String }`.
    - `FindRequest { target: DocTarget, filter: String, projection: String, sort: String, skip: u64, limit: Option<u64> }`; `AggregateRequest { target: DocTarget, pipeline: String }`; `ExplainTarget::{Find(FindRequest), Aggregate(AggregateRequest)}`; `ExplainVerbosity::{QueryPlanner, ExecutionStats}`. Query texts are shell-JSON (Task 11); empty filter/projection/sort mean `{}`.
    - `IndexOptions { name: Option<String>, unique: bool, sparse: bool, ttl_secs: Option<u64> }`; `DocWrite::{Insert { documents: String }, ReplaceById { id: String, document: String }, SetFields { id: String, set: Vec<(String, String)>, unset: Vec<String> }, DeleteByIds { ids: Vec<String> }, CreateIndex { keys: String, options: IndexOptions }, DropIndex { name: String }}` (`id`/`ids` are canonical EJSON of `_id`; `set` pairs are dotted path + shell-JSON value, so a top-level key containing `.` or starting with `$` cannot be addressed by `SetFields` and is edited with `ReplaceById`).
    - `impl DocWrite { pub fn kind(&self, target: &DocTarget) -> StatementKind; pub fn preview(&self, target: &DocTarget) -> String }`: `DeleteByIds` → `Dangerous(DeleteDocuments { collection, count })`; `DropIndex` → `Dangerous(DropOther { kind: "index", name })`; `CreateIndex` → `Ddl`; others → `Write`. `preview` renders mongosh-like text (`db.orders.deleteMany({_id: {$in: […]}})`, `db.orders.replaceOne({_id: …}, …)`, `db.orders.updateOne({_id: …}, {$set: …, $unset: …})`, `db.orders.insertMany([…])`, `db.orders.createIndex(…)`, `db.orders.dropIndex("…")`), each argument cut at 200 chars; it fills `ConfirmItem.sql_preview` for Mongo writes.
    - `DocWriteResult::{Inserted { count: u64 }, Updated { matched: u64, modified: u64 }, Deleted { count: u64 }, IndexCreated { name: String }, IndexDropped}`; `JsonInput::{Filter, Projection, Sort, Pipeline, Document, Documents, IndexKeys, Value}`.
    - `#[async_trait] pub trait DocumentConnection: Send + Sync { async fn list_databases(&self) -> NcResult<Vec<String>>; async fn list_collections(&self, db: &str) -> NcResult<Vec<CollectionInfo>>; async fn list_indexes(&self, t: &DocTarget) -> NcResult<Vec<IndexInfo>>; async fn find(&self, req: &FindRequest, opts: &ExecOptions, sink: &mut dyn ExecSink, op_tag: &str) -> NcResult<()>; async fn aggregate(&self, req: &AggregateRequest, opts: &ExecOptions, sink: &mut dyn ExecSink, op_tag: &str) -> NcResult<()>; async fn explain(&self, target: &ExplainTarget, v: ExplainVerbosity) -> NcResult<serde_json::Value>; async fn count(&self, t: &DocTarget, filter: &str) -> NcResult<u64>; async fn write(&self, t: &DocTarget, op: &DocWrite) -> NcResult<DocWriteResult>; fn classify_aggregate(&self, pipeline: &str) -> NcResult<StatementKind>; fn canceller(&self, op_tag: &str) -> Arc<dyn QueryCanceller>; fn render_document(&self, canonical: &serde_json::Value) -> NcResult<String>; fn check_json(&self, text: &str, what: JsonInput) -> NcResult<()>; }`.
    - Documents travel through the existing `ExecSink`: one column from `pub fn doc_column() -> ColumnMeta` (`name: "document"`, `db_type: "bson"`), each row `vec![Value::Json(canonical_ejson)]`, so `ResultBuffer` caps and paging apply unchanged **(plan decision: reuse the SQL result pipeline rather than a second buffer)**.
    - `pub fn ejson_cell(v: &serde_json::Value) -> IpcValue` (`$oid` → `Other { type_name: "objectId" }`, `$numberLong`/`$numberInt` → `Int`/`BigInt`, `$numberDouble` → `Float` or `Other` for NaN/Infinity, `$numberDecimal` → `Decimal`, `$date` → `Value::Timestamp(..).to_ipc()` (same text as Phase 1 grid cells, `…+00:00`), `$binary` → `Bytes`/`BytesPreview`, `$timestamp`/`$regularExpression`/`$minKey`/`$maxKey`/`$symbol`/`$code` → `Other`, object/array → `Json` (preview over 64 KB)); `pub fn flatten_page(docs: &[serde_json::Value]) -> (Vec<String>, Vec<Vec<IpcValue>>)` (columns: `_id` first, then top-level keys in first-seen order; a missing field is `IpcValue::Other { type_name: "missing", text: "" }`, distinct from `Null`).
  - `DangerReason` gains `FlushDb { db: u32 }`, `FlushAll { name: String }` (the connection name, filled by the classifier caller; **(plan decision: spec §10 asks to type back "tên đối tượng" for `FLUSHALL`, whose object is the whole server, so the user types the connection name)**), `DeleteKeys { count: u64 }`, `DeleteDocuments { collection: String, count: u64 }`; `confirm_name()` returns `Some(name)` for `FlushAll`.
  - New codes in `nc_core::codes`: `config.invalid_option`, `config.tls_mode_unsupported`, `config.redis_cluster_via_ssh_unsupported`, `config.redis_cluster_single_db`, `config.mongo_client_cert_unsupported`, `config.mongo_ssh_needs_direct_connection`, `session.wrong_paradigm`, `ipc.invalid_bytes`, `redis.parse_error`, `redis.command_refused`, `redis.wrong_type`, `redis.key_exists`, `redis.key_not_found`, `redis.list_changed`, `redis.crossslot`, `redis.noperm`, `mongo.srv_lookup_failed`, `mongo.json_invalid`, `mongo.id_changed`, `mongo.cannot_drop_id_index`, `mongo.documents_missing`, `mongo.view_read_only`. Each gets a doc comment naming its `params`, and `errors.*` text in en/vi.
  - `nc-testkit`: `FakeKv::new().with_key(db, key, NewKeyValue)` implements `Driver` + `Connection` + `KeyValueConnection` in memory (SCAN pages of 10 keys, `read_value` windows with `KvItem::from_prefix`, `apply` semantics incl. `redis.key_exists`/`redis.list_changed`), records `ops() -> Vec<KvOp>` and `console_lines() -> Vec<Vec<Vec<u8>>>`, `.drop_console_after(n)`, `.slow_console(Duration)` (console runs wait until done or until the console's `stopper()` is cancelled); its `classify` returns `Write` for every command until Task 6 switches it to `nc_core::kv::classify_command`. `FakeDocs::new().with_collection(target, docs)` implements `DocumentConnection` with strict JSON only (`serde_json`; equality filters only; `classify_aggregate` = a top-level `$out`/`$merge` key check; documented as test-only, the real parser and guard are Tasks 11–12), records `writes() -> Vec<(DocTarget, DocWrite)>`, `.slow_find(Duration)` honouring its canceller. Both take a `read_only` flag and refuse writes like real drivers.
  - Compile fixes for exhaustive `DataSourceKind` matches: `commands/uri.rs::scheme_matches` gains `Redis | Mongo => false` (the caller already builds `config.invalid_uri`; real parsing lands in Task 16); `engine/data.rs::dialect_of` becomes `NcResult<Box<dyn SqlDialect>>` with `Redis | Mongo` → `session.wrong_paradigm` (callers use `?`); `nc-testkit/src/fake_driver.rs` `flavor_of`/`info_for` gain Redis/Mongo arms (`SqlFlavor::MySql`, ports 6379/27017; the SQL fake is never built with them).
  - IPC/UI (bindings change through `DataSourceKind` and `DangerReason`): regenerate `ui/src/ipc/bindings.ts`; `WhereInput.tsx` `RESERVED` becomes `Partial<Record<DataSourceKind, Set<string>>>` (looked up with `?.`); `confirmReasonText` covers `flush_db`, `flush_all`, `delete_keys`, `delete_documents` with `safety.confirm.reason.*` en/vi.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn ipc_bytes_roundtrip_non_utf8() {
      let raw = b"\xff\xfe:\x00k".to_vec();
      let ipc = IpcBytes::from_bytes(&raw);
      assert!(matches!(ipc, IpcBytes::Base64(_)));
      assert_eq!(ipc.to_bytes().unwrap(), raw);
      assert_eq!(IpcBytes::from_bytes(b"user:1"), IpcBytes::Utf8("user:1".into()));
      assert_eq!(IpcBytes::Base64("!!".into()).to_bytes().unwrap_err().code, "ipc.invalid_bytes");
  }
  #[test] fn kv_bytes_serializes_as_ipc_bytes() // json == {"t":"base64","v":"//46AGs="} and back
  #[test] fn kv_op_kind_and_preview() {
      let del = KvOp::Delete { keys: vec![KvBytes(b"a".into()), KvBytes(b"\xff".into())] };
      assert_eq!(del.kind(), StatementKind::Dangerous(DangerReason::DeleteKeys { count: 2 }));
      assert_eq!(del.preview(), r#"UNLINK "a" "\xff""#);
  }
  #[test] fn kv_item_preview_caps_text_64k_binary_1k() // from_prefix: 70_000 'a' → 65_536 bytes; 2_048 bytes of 0xff → 1_024 bytes; len kept; a cut UTF-8 char stays text
  #[test] fn doc_write_kind_and_preview() // DeleteByIds{2 ids} → DeleteDocuments{collection:"orders",count:2}, preview starts "db.orders.deleteMany({_id: {$in: ["; DropIndex → DropOther{kind:"index"}; CreateIndex → Ddl; Insert → Write; each preview argument ≤ 200 chars
  #[test] fn evaluate_flush_rules() {
      let all = StatementKind::Dangerous(DangerReason::FlushAll { name: "prod-redis".into() });
      assert!(matches!(evaluate(&all, Environment::Prod, false), SafetyDecision::ConfirmTypeName { name, .. } if name == "prod-redis"));
      let db = StatementKind::Dangerous(DangerReason::FlushDb { db: 3 });
      assert!(matches!(evaluate(&db, Environment::Dev, false), SafetyDecision::Confirm { .. }));
      assert!(matches!(evaluate(&all, Environment::Dev, true), SafetyDecision::Block { .. }));
  }
  #[test] fn ejson_cell_maps_types()   // {"$numberLong":"9007199254740993"} → BigInt; {"$numberDecimal":"0.1"} → Decimal("0.1"); {"$oid":..} → Other{objectId}; {"$date":{"$numberLong":"-1000"}} → Timestamp("1969-12-31T23:59:59+00:00") (== Value::Timestamp(..).to_ipc())
  #[test] fn flatten_page_id_first_union_order() // docs {b,_id},{a} → columns ["_id","b","a"], missing ≠ Null
  #[test] fn connection_paradigm_accessors_default_none()
  #[test] fn data_source_kind_serde_includes_redis_mongo()
  // nc-testkit
  #[tokio::test] async fn fake_kv_scan_pages_and_records_ops()
  #[tokio::test] async fn fake_kv_console_stopper_ends_slow_run() // slow_console(10 s); cancel stopper → run returns "session.connection_lost" at once
  #[tokio::test] async fn fake_docs_find_filters_by_equality_and_records_writes()
  ```
  UI (vitest): `confirmReasonText_covers_flush_and_delete_reasons` in `ConfirmDialog.test.tsx`.
- [ ] **Step 2:** Run `cargo test -p nc-core -p nc-testkit`. Expected: FAIL (types missing).
- [ ] **Step 3:** Implement in the files above, including the compile fixes (`scheme_matches`, `dialect_of`, `fake_driver.rs`). Regenerate bindings with `cargo test -p nc-app -- --ignored export_bindings`, then make the UI fixes (`WhereInput.tsx`, `confirmReasonText`, i18n).
- [ ] **Step 4:** Run `cargo test -p nc-core -p nc-testkit && cargo test -p nc-app && pnpm -C ui exec vitest run src/features/safety src/features/table-data && pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add Cargo.lock crates/nc-core crates/nc-testkit src-tauri/src/commands/uri.rs src-tauri/src/engine/data.rs ui/src/i18n ui/src/ipc/bindings.ts ui/src/features/table-data/WhereInput.tsx ui/src/features/safety && git commit -m "feat(core): key-value and document paradigm contracts, fake drivers"`

### Task 2: `nc-core::tls`: shared rustls client settings

**Files:**
- Modify: `crates/nc-core/src/tls.rs`, `crates/nc-core/Cargo.toml` (`webpki-roots = "1"`, dev `rcgen` 0.14), `crates/nc-driver-postgres/src/tls.rs`, `crates/nc-driver-postgres/Cargo.toml`
- Test: tests move from `nc-driver-postgres/src/tls.rs` into `nc-core/src/tls.rs`

**Interfaces:**
- Produces: `pub fn client_config(mode: TlsMode, m: Option<&TlsMaterial>) -> NcResult<rustls::ClientConfig>` and `pub fn server_verifier(mode: TlsMode, roots_pem: &[Vec<u8>]) -> NcResult<Arc<dyn ServerCertVerifier>>` with exactly the Phase 1 mode table (`Prefer`/`Require`: any cert; `VerifyCa`: chain only; `VerifyFull`: chain + host name; profile roots replace web PKI roots; `Disable` → `tls.invalid_material`, `what = mode`; key parse errors never quote the key). Redis (Task 7) builds its TLS stream from it **(plan decision: Redis dials TLS itself so all five modes and the "check the configured host through a tunnel" rule match Postgres; driver crates cannot depend on each other, so the code moves to `nc-core`)**.
- `nc-driver-postgres`: `connector(mode, m)` becomes `MakeRustlsConnect::new(nc_core::tls::client_config(mode, m)?)`; public API unchanged.

- [ ] **Step 1:** Move the tests (`verify_ca_accepts_name_mismatch_rejects_unknown_ca`, `verify_full_without_roots_uses_public_web_pki`, `invalid_material_is_reported_without_key_contents`, `disable_mode_has_no_connector`) into `nc-core` against `client_config`/`server_verifier`, plus `client_config_builds_for_every_mode_but_disable`.
- [ ] **Step 2:** Run `cargo test -p nc-core tls::`. Expected: FAIL (functions not in nc-core).
- [ ] **Step 3:** Move the implementation; leave the thin wrapper in postgres.
- [ ] **Step 4:** Run `cargo test -p nc-core tls:: && cargo test -p nc-driver-postgres && cargo test -p nc-driver-postgres --features integration pg_tls`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-core crates/nc-driver-postgres Cargo.lock && git commit -m "refactor(core): share rustls client settings across drivers"`

### Task 3: `nc-core`: Mongo URI password split and Redis/Mongo redaction

**Files:**
- Modify: `crates/nc-core/src/{config,redact}.rs`

**Interfaces:**
- Produces:
  - `pub fn split_mongo_uri(uri: &str) -> NcResult<MongoUriParts>` (shared with Task 16; the `url` crate rejects `h1:27017,h2:27017`): `MongoUriParts { srv: bool, username: Option<String>, password: Option<SecretString>, hosts: Vec<String>, path: String, query: Vec<(String, String)> }` (query pairs raw, in order); user info runs to the last `@` before the first `/` after `://`, the password is what follows the first `:` in it, percent-decoded; `MongoUriParts::to_uri(&self) -> String` rebuilds the URI without the password, byte for byte otherwise. Bad syntax → `config.invalid_uri`.
  - `split_uri_password(uri)` keeps its signature; for schemes `mongodb` / `mongodb+srv` it uses `split_mongo_uri`. The secret-parameter refusal still runs on the Mongo path: `UNSUPPORTED_SECRET_PARAMS` gains `tlsCertificateKeyFilePassword` (names compared case-insensitively) → `config.uri_secret_param_unsupported`. Every other scheme keeps the Phase 1 path.
  - `redact_sql` rules added (all case-insensitive, run before the URI rules):
    - `HELLO … AUTH <user> <pass>`: everything after `AUTH` on that line → `'***'`.
    - `ACL SETUSER` lines: every token starting with `>`, `<`, `#` or `!` → that prefix + `***`.
    - `MIGRATE … AUTH <pass>` → one token masked; `AUTH2 <user> <pass>` → both masked.
    - `CONFIG SET` with several pairs: the value after any `requirepass` or `masterauth` token is masked (not only when it follows `SET` directly).

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn split_mongo_multi_host_uri_password() {
      let (u, p) = split_uri_password("mongodb://u:p%40ss@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin").unwrap();
      assert_eq!(u, "mongodb://u@h1:27017,h2:27017/db?replicaSet=rs0&authSource=admin");
      assert_eq!(p.unwrap().expose_secret(), "p@ss");
      let (u, p) = split_uri_password("mongodb+srv://u:p@cluster0.example.net/").unwrap();
      assert_eq!(u, "mongodb+srv://u@cluster0.example.net/");
      assert_eq!(p.unwrap().expose_secret(), "p");
      // '@' inside the password, no password, no user info
      assert_eq!(split_uri_password("mongodb://u:a@b@h/").unwrap().1.unwrap().expose_secret(), "a@b");
      assert!(split_uri_password("mongodb://h1,h2/").unwrap().1.is_none());
  }
  #[test] fn split_mongo_uri_parts_and_rebuild()   // hosts ["h1:27017","h2:27017"], query [("replicaSet","rs0"),("authSource","admin")], to_uri has no password
  #[test] fn split_mongo_uri_refuses_secret_params() // "mongodb://u@h/?tlsCertificateKeyFilePassword=x" and "...?sslPassword=x" → "config.uri_secret_param_unsupported"
  #[test] fn redact_mongo_multi_host_uri()   // regression (already passes on the Phase 1 URI rule): redact_uri("mongodb://u:s3cr3t@h1:1,h2:2/x") has no "s3cr3t"
  #[test] fn redact_redis_hello_acl_migrate_config() {
      for line in ["HELLO 3 AUTH alice s3cr3t", "acl setuser bob on >s3cr3t ~* +@all",
                   "MIGRATE h 6379 k 0 5000 AUTH s3cr3t", "MIGRATE h 6379 k 0 5000 AUTH2 bob s3cr3t",
                   "CONFIG SET maxmemory 1gb requirepass s3cr3t"] {
          assert!(!redact_sql(line).contains("s3cr3t"), "{line}");
      }
      assert_eq!(redact_sql("HGET user:1 auth"), "HGET user:1 auth"); // not a credential
  }
  ```
- [ ] **Step 2:** Run `cargo test -p nc-core -- config:: redact::`. Expected: FAIL (except the regression test `redact_mongo_multi_host_uri`, which already passes).
- [ ] **Step 3:** Implement (new string-replacement regexes in the `SQL_RULES` `LazyLock`; `ACL SETUSER` is a separate pass with a replacement closure, like `redact_dollar_quoted`, called from `redact_sql`).
- [ ] **Step 4:** Run the same command. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-core/src && git commit -m "feat(core): mongo uri password split, redis credential redaction"`

### Task 4: `nc-profile`: migration V4 (history language, tab kind)

**Files:**
- Modify: `crates/nc-profile/src/migrations.rs`, `crates/nc-profile/src/repo/{history,tabs}.rs`, `crates/nc-profile/src/transfer/{bundle,import,export}.rs`, `src-tauri/src/commands/history.rs`, `src-tauri/src/commands/tabs.rs`, `ui/src/ipc/bindings.ts` (regenerated), `ui/src/features/history/{queries.ts,HistoryPanel.test.tsx}`, `ui/src/features/sql-editor/{autosave.ts,autosave.test.ts,useAutosaveTabs.test.tsx}`
- Test: `crates/nc-profile/src/migrations.rs`, `crates/nc-profile/src/repo/tests.rs`, `crates/nc-profile/src/transfer/tests.rs`

**Interfaces:**
- Produces:
  - `V4`: `ALTER TABLE query_history ADD COLUMN language TEXT NOT NULL DEFAULT 'sql'; ALTER TABLE editor_tabs ADD COLUMN kind TEXT NOT NULL DEFAULT 'sql';`.
  - `pub enum HistoryLanguage { Sql, Redis, Mongo }` (snake_case, `Default = Sql`, specta `Type`); `HistoryEntry.language: HistoryLanguage` with `#[serde(default)]`, so `.ncprofile` files from Phase 1 import unchanged (`format_version` stays 1).
  - `HistoryRepo::search(db, text, limit, language: Option<HistoryLanguage>) -> NcResult<Vec<HistoryEntry>>` (`None` = all); `search_on` takes the same `language`; `transfer/export.rs` passes `None` (every language goes into the bundle).
  - `pub enum EditorTabKind { Sql, MongoQuery, MongoCollection }` (snake_case, stored as `'sql'` / `'mongo_query'` / `'mongo_collection'`, `Default = Sql`, specta `Type`); `EditorTab.kind: EditorTabKind` (`#[serde(default)]`). A `MongoQuery` tab keeps its editor state as JSON in `content` (Task 26); a `MongoCollection` tab keeps its QueryBar state (filter/projection/sort/skip/limit) the same way (Task 25) **(ruling: spec §2 "no lost queries"; the Redis console's unsent line is not autosaved, history keeps sent lines)**.
  - Command `search_history(text: String, limit: u32, language: Option<HistoryLanguage>)`.
  - Saved queries stay SQL-only this phase **(plan decision: spec §15 Phase 2 lists no favorites for Redis/Mongo; history covers recall)**.
  - IPC/UI: regenerate `bindings.ts`; `history/queries.ts` calls `commands.searchHistory(text, HISTORY_LIMIT, "sql")`; `autosave.ts` `toEditorTabs` sets `kind: "sql"` and `fromEditorTab` restores only `kind === "sql"` rows for now (Task 21 adds the Mongo kinds); test fixtures gain `language` / `kind`.

- [ ] **Step 1: Write failing tests:** `v4_defaults_existing_rows_to_sql` (insert history + tab at V3, migrate, read `language == Sql`, `kind == Sql`); `history_search_filters_by_language`; `tabs_roundtrip_mongo_query_and_collection_kinds`; `import_phase1_bundle_without_language_defaults_sql`; `export_bundle_includes_every_language`; `history_redis_line_is_redacted` (regression of Task 3's rule: record `CONFIG SET maxmemory 1gb requirepass s3cr3t` with `language: Redis` → stored text has no `s3cr3t`).
- [ ] **Step 2:** Run `cargo test -p nc-profile`. Expected: FAIL (except the regression test `history_redis_line_is_redacted`, which passes once Task 3 is in).
- [ ] **Step 3:** Implement; update `src-tauri` call sites; regenerate bindings with `cargo test -p nc-app -- --ignored export_bindings`; make the UI fixes above.
- [ ] **Step 4:** Run `cargo test -p nc-profile -p nc-app && pnpm -C ui exec vitest run src/features/history src/features/sql-editor && pnpm -C ui typecheck && pnpm -C ui lint`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-profile src-tauri/src/commands ui/src/ipc/bindings.ts ui/src/features/history ui/src/features/sql-editor && git commit -m "feat(profile): v4 migration for history language and tab kind"`

### Task 5: `nc-testkit`: Redis and Mongo containers

**Files:**
- Create: `crates/nc-testkit/docker/redis-cluster/{Dockerfile,start.sh}`
- Modify: `crates/nc-testkit/src/containers.rs`, `crates/nc-testkit/Cargo.toml` (`testcontainers-modules` features `redis`, `mongo`; dev `rcgen` 0.14), `crates/nc-testkit/tests/containers.rs`, `scripts/build-test-images.sh`

**Interfaces:**
- Produces (feature `integration`, all containers on network `nc-test-net` with a unique alias):
  - `pub struct TlsFixture<'a> { pub cert_pem: &'a str, pub key_pem: &'a str, pub ca_pem: &'a str }` (server certificate, its key, the CA that signed it).
  - `pub struct RedisOpts<'a> { pub version: &'a str, pub password: Option<&'a str>, pub tls: Option<TlsFixture<'a>>, pub debug_command: bool }` with `Default` (`version: "7.2"`); `pub async fn redis(opts: RedisOpts<'_>) -> TestRedis { host, port, tls_port: Option<u16>, password: Option<String>, network_alias, .. }`. TLS runs `--tls-port 6380` next to plaintext `6379` with `--tls-cert-file`, `--tls-key-file`, `--tls-ca-cert-file` and `--tls-auth-clients no`; `debug_command` adds `--enable-debug-command yes` (for `DEBUG POPULATE`).
  - `pub async fn redis_cluster() -> TestRedisCluster { seeds: Vec<(String, u16)> }`: image `nc-test-redis-cluster:latest` (redis:7.2, three primaries on ports 7000–7002, `cluster-announce-ip` = container IP, `redis-cli --cluster create … --cluster-yes`). Linux only (`#[cfg(target_os = "linux")]`): Docker Desktop does not route container IPs to the host **(plan decision: the cluster test runs on the Linux integration job only; macOS/Windows cover it in the manual checklist)**.
  - `pub struct MongoOpts<'a> { pub version: &'a str, pub root: Option<(&'a str, &'a str)>, pub tls: Option<TlsFixture<'a>>, pub repl_set: bool }` (`version: "7.0"`); `pub async fn mongo(opts: MongoOpts<'_>) -> TestMongo { host, port, user: Option<String>, password: Option<String>, network_alias, .. }`; TLS writes `cert_pem + key_pem` as one combined PEM for `--tlsCertificateKeyFile` and `ca_pem` for `--tlsCAFile`, with `--tlsMode allowTLS --tlsAllowConnectionsWithoutCertificates`; `repl_set` uses `Mongo::repl_set()` (set name `rs`).
  - `build-test-images.sh` adds `docker build -t nc-test-redis-cluster:latest crates/nc-testkit/docker/redis-cluster`.

- [ ] **Step 1:** Write `redis_and_mongo_containers_accept_tcp` (Redis 7.2 `PING` → `PONG` over raw TCP; Mongo 7.0 port accepts TCP), `tls_fixtures_start_redis_and_mongo` (rcgen CA + server cert as `TlsFixture`; both containers start and `tls_port` is set for Redis) and `#[cfg(target_os = "linux")] redis_cluster_reports_ok` (`CLUSTER INFO` contains `cluster_state:ok`).
- [ ] **Step 2:** Run `scripts/build-test-images.sh && cargo test -p nc-testkit --features integration`. Expected: FAIL (fixtures missing).
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-testkit scripts/build-test-images.sh && git commit -m "test: redis, redis cluster and mongo integration containers"`

---

## Milestone B: Redis driver

### Task 6: `nc-core::kv`: Redis command-line parser and command classifier

**Files:**
- Create: `crates/nc-core/src/kv/{cmdline,commands}.rs`
- Modify: `crates/nc-core/src/kv.rs` (`pub mod cmdline; pub mod commands;` + re-exports), `crates/nc-testkit/src/fake_kv.rs` (its `classify` and console use `classify_command`)

**Interfaces:**
- Consumes: Task 1 `StatementKind`, `DangerReason::{FlushDb, FlushAll}`, codes `redis.parse_error`, `FakeKv`.
- Produces (pure functions in `nc-core`, no redis dependency, used by the Redis driver (Task 10), `FakeKv` and the app engine (Task 18) **(ruling: spec §5.2, the app reaches drivers through traits; one classifier instead of a copy in the fake)**):
  - `pub fn parse_command_line(line: &str) -> NcResult<Vec<Vec<u8>>>`: redis-cli `sdssplitargs` rules: whitespace separates; `"…"` with `\n \r \t \b \a \\ \" \xHH`; `'…'` with only `\'`; a closing quote must be followed by whitespace or end; unbalanced → `redis.parse_error` with `params.position` (UTF-16 offset, for the editor). Empty line → `Ok(vec![])`.
  - `pub enum Classified { Kind(StatementKind), Refused { command: String }, NotInTable }`.
  - `pub fn classify_command(argv: &[Vec<u8>], db: u32, connection_name: &str) -> Classified`, case-insensitive on the command and subcommand:
    - Refused (console never sends them): `SUBSCRIBE PSUBSCRIBE SSUBSCRIBE UNSUBSCRIBE PUNSUBSCRIBE SUNSUBSCRIBE MONITOR SYNC PSYNC REPLCONF QUIT RESET HELLO AUTH KEYS`, `CLIENT REPLY` **(plan decision: `AUTH`/`HELLO` would switch the console's identity outside the saved connection and put credentials in history; `KEYS` can block a large server, spec §15, and its `errors.redis.command_refused` text points to the key browser)**.
    - `FLUSHDB` → `Dangerous(FlushDb { db })`; `FLUSHALL` → `Dangerous(FlushAll { name: connection_name })`.
    - Argument-dependent: `SORT` with `STORE`, `GEORADIUS`/`GEORADIUSBYMEMBER` with `STORE`/`STOREDIST` → `Write`, otherwise `Read`; `EVAL EVALSHA FCALL` → `Write`; `EVAL_RO EVALSHA_RO FCALL_RO SORT_RO` → `Read`.
    - Container commands by subcommand: `CONFIG GET` read / `SET REWRITE RESETSTAT` write; `CLIENT LIST INFO GETNAME ID` read / others write; `SCRIPT EXISTS` read / `LOAD FLUSH KILL` write; `FUNCTION LIST DUMP STATS` read / others write; `ACL WHOAMI LIST USERS CAT GETUSER LOG` read / others write; `CLUSTER INFO NODES SHARDS SLOTS KEYSLOT COUNTKEYSINSLOT GETKEYSINSLOT MYID` read / others write; `XINFO OBJECT MEMORY COMMAND LATENCY(DOCTOR HISTORY LATEST GRAPH) SLOWLOG(GET LEN) PUBSUB` read; `SLOWLOG RESET`, `LATENCY RESET`, `XGROUP *`, `MODULE *`, `DEBUG *` write.
    - `MULTI EXEC DISCARD WATCH UNWATCH SELECT PING ECHO` → `Read` (each queued command is judged when it is sent).
    - Static tables from the Redis 7.2 command flags: `WRITE_COMMANDS` = commands with the `write` flag plus the admin-write list `SHUTDOWN SAVE BGSAVE BGREWRITEAOF REPLICAOF SLAVEOF FAILOVER SWAPDB`; `READ_COMMANDS` = every other core command without the `write` flag (so server-info commands such as `INFO TIME LASTSAVE ROLE DBSIZE WAIT LOLWUT PUBLISH` are reads, listed explicitly). `DEL`/`UNLINK` are ordinary `Write`s (Prod-only confirmation, spec §10), unlike the browser's `KvOp::Delete`.
    - Anything else → `NotInTable`.
  - `pub fn kind_from_flags(flags: &[String]) -> StatementKind`: `readonly` and not `write` → `Read`, else `Write`. Task 10 uses it as fallback through a per-connection cached `COMMAND INFO <name>` (modules); no answer → `Write` **(plan decision: static table first so the rule works offline and is unit-tested; `COMMAND INFO` only widens reads for module commands)**.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn parse_quotes_and_escapes() {
      assert_eq!(parse_command_line(r#"SET "a b" "\xff\x00\n" 'it\'s'"#).unwrap(),
                 vec![b"SET".to_vec(), b"a b".to_vec(), b"\xff\x00\n".to_vec(), b"it's".to_vec()]);
      assert_eq!(parse_command_line(r#"GET "abc"#).unwrap_err().code, "redis.parse_error");
      assert_eq!(parse_command_line(r#"GET "a"b"#).unwrap_err().code, "redis.parse_error");
  }
  #[test] fn classify_read_only_bypass_attempts() {
      let w = |l: &str| matches!(classify_command(&parse_command_line(l).unwrap(), 0, "c"),
                                 Classified::Kind(k) if k.is_write());
      for l in ["set k v", "SeT k v", "eval \"return 1\" 0", "EVALSHA abc 0", "FCALL f 0",
                "sort k store d", "GEORADIUS g 0 0 1 km STORE d", "config set maxmemory 1",
                "SCRIPT LOAD x", "xgroup create s g $", "client kill id 1", "FLUSHDB", "flushall"] {
          assert!(w(l), "{l} must be a write");
      }
      for l in ["get k", "sort k", "eval_ro \"return 1\" 0", "CONFIG GET maxmemory", "MULTI", "EXEC", "scan 0",
                "INFO", "info keyspace", "TIME", "ROLE"] {
          assert!(!w(l), "{l} must be a read");
      }
      assert!(matches!(classify_command(&parse_command_line("JSON.SET k $ 1").unwrap(), 0, "c"), Classified::NotInTable));
      for l in ["monitor", "keys *", "KEYS user:*"] {
          assert!(matches!(classify_command(&parse_command_line(l).unwrap(), 0, "c"), Classified::Refused { .. }), "{l}");
      }
  }
  #[test] fn classify_flush_reasons()   // FLUSHDB at db 3 → FlushDb{db:3}; FLUSHALL ASYNC → FlushAll{name:"c"}
  #[test] fn classify_del_unlink_is_plain_write() // "DEL a b", "unlink a" → Kind(Write), not Dangerous
  #[test] fn kind_from_flags_defaults_to_write()
  #[test] fn proptest_parse_never_panics()
  // nc-testkit
  #[tokio::test] async fn fake_kv_classify_uses_core_table() // GET → Read, SET → Write, MONITOR → "redis.command_refused"
  ```
- [ ] **Step 2:** Run `cargo test -p nc-core kv:: && cargo test -p nc-testkit`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-core crates/nc-testkit && git commit -m "feat(core): redis command line parser and write-command classifier"`

### Task 7: `nc-driver-redis`: connect (standalone, TLS, ACL, db index, SSH, Cluster)

**Files:**
- Create: `crates/nc-driver-redis/{Cargo.toml,src/lib.rs,src/connect.rs,src/errors.rs,tests/redis.rs}`
- Modify: `Cargo.toml` (workspace member)

**Interfaces:**
- Consumes: `nc_core::tls::{client_config, ensure_crypto_provider}`, `ConnectParams`, Task 1 `KeyValueConnection` types, Task 5 fixtures (`redis`, `RedisOpts`, `TlsFixture`, `redis_cluster`, `sshd`), `nc_tunnel::Tunnel` (tests).
- Produces:
  - `pub fn driver() -> Arc<dyn Driver>`: `kind: Redis`, `display_name: "Redis"`, `default_port: 6379`, `paradigm: KeyValue`, `capabilities: QUERY | BROWSE | EDIT_DATA`.
  - Options (spec §8.1 `options`): `db` (u32, default 0), `mode` (`standalone` | `cluster`, default standalone), `key_separator` (1–8 chars, default `:`). Unknown or malformed → `config.invalid_option` (`params.key`, `params.value`).
  - `validate`: `Tcp` needs host and port; `Uri` scheme `redis`/`rediss`; `UnixSocket` → `config.unix_socket_unsupported` **(plan decision: not in the Phase 2 list)**; cluster + `ssh` → `config.redis_cluster_via_ssh_unsupported`; cluster + `db != 0` → `config.redis_cluster_single_db`; cluster + `VerifyCa` → `config.tls_mode_unsupported` (`reason = cluster`; redis-rs cluster TLS is either secure or insecure).
  - `RedisConnection::connect(params) -> NcResult<RedisConnection>`:
    - First calls `nc_core::tls::ensure_crypto_provider()` (redis-rs cluster TLS builds its own rustls config; a second provider would panic).
    - Standalone: dial TCP to `tcp_override` or the configured host (OS resolver); TLS through `tokio_rustls::TlsConnector` with `client_config(mode, tls)` and `ServerName` = the **configured** host, so `VerifyFull` keeps its meaning through SSH; then `redis::aio::MultiplexedConnection::new(&RedisConnectionInfo { db, username, password, protocol: RESP2 }, stream)` and spawn its driver future. `Prefer`: TLS first; on handshake failure redial plaintext and add warning `tls.prefer_plaintext_fallback` (Redis has no STARTTLS) **(plan decision: same meaning as MySQL `Prefer`)**.
    - The browser connection re-dials once on an I/O error per call; console sessions never re-dial (Task 10).
    - Cluster: `ClusterClientBuilder` with the seed node, username/password, `connection_timeout` = connect timeout, TLS `Secure` (VerifyFull, roots from `TlsMaterial`) or `Insecure` (Require/Prefer); `Prefer` falls back to plaintext like standalone.
    - `server_info`: `INFO server` → `product` `"Redis"` (`"Valkey"` when `server_name:valkey`), `version` = `redis_version`.
    - Read-only flag captured from `params.config.read_only` (used by Tasks 9 and 10).
  - `errors.rs`: `pub(crate) fn map_err(e: &redis::RedisError) -> NcError`: `WRONGPASS`/`NOAUTH`/`AuthenticationFailed` → `db.auth_failed`; `ERR DB index is out of range` → `db.unknown_database`; refused/unreachable → `db.connect_failed`; I/O timeout → `db.timeout`; rustls error → `tls.handshake_failed`; `WRONGTYPE` → `redis.wrong_type`; `NOPERM` → `redis.noperm`; `CROSSSLOT` → `redis.crossslot`; dropped connection → `session.connection_lost`; other server errors → `db.server_error` (`params.prefix` = error kind); `detail` keeps the server text.

- [ ] **Step 1: Write failing tests.** Unit: `validate_rejects_cluster_via_ssh`, `validate_rejects_cluster_db_nonzero`, `validate_rejects_bad_options`, `validate_rejects_verify_ca_in_cluster`, `validate_rejects_unix_socket`. Integration (`--features integration`, inside `mod connect {}` in `tests/redis.rs`; TLS tests follow the Phase 1 pattern: `const REDIS_TLS_SAN_HOST: &str = "redis-tls.nc.test"`, an rcgen CA + server cert for `localhost` and that name passed as `TlsFixture`, the configured host is `REDIS_TLS_SAN_HOST` and `tcp_override` points at the real port):
  ```rust
  #[tokio::test] async fn redis_connect_ping_server_info()       // product "Redis", version starts "7."
  #[tokio::test] async fn redis_acl_user_and_wrong_password()     // ACL SETUSER alice on >alice-pass ~* &* +@all; connect as alice OK; wrong pw → "db.auth_failed"
  #[tokio::test] async fn redis_db_index_selected()               // db=5: SET via driver, raw client SELECT 5 sees it; db=99 → "db.unknown_database"
  #[tokio::test] async fn redis_tls_modes()                       // host REDIS_TLS_SAN_HOST + tcp_override: VerifyFull with CA OK; VerifyFull wrong CA → "tls.handshake_failed"; Require OK
  #[tokio::test] async fn redis_prefer_plaintext_fallback_warns() // plaintext port + Prefer → warnings contain "tls.prefer_plaintext_fallback"
  #[tokio::test] async fn redis_tunnel_via_sshd_keeps_verify_full() // Tunnel to <network_alias>:6380; configured host REDIS_TLS_SAN_HOST, tcp_override = tunnel port → VerifyFull OK
  #[cfg(target_os = "linux")] #[tokio::test] async fn redis_cluster_direct_connect() // connect in cluster mode, ping OK, server_info product "Redis"
  #[tokio::test] async fn redis_smoke_on_6_2()                    // connect + ping on redis:6.2
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-redis --features integration --test redis -- connect::`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p nc-driver-redis && cargo test -p nc-driver-redis --features integration --test redis -- connect::`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add Cargo.toml Cargo.lock crates/nc-driver-redis && git commit -m "feat(redis): standalone, tls, acl, db index, ssh and cluster connections"`

### Task 8: `nc-driver-redis`: SCAN browsing and type-specific reads

**Files:**
- Create: `crates/nc-driver-redis/src/browse.rs`
- Modify: `crates/nc-driver-redis/src/lib.rs` (`mod browse`), `crates/nc-driver-redis/src/connect.rs` (trait wiring), `crates/nc-driver-redis/tests/redis.rs`

**Interfaces:**
- Consumes: Task 1 `KvOverview`, `ScanRequest`/`ScanPage`, `KeyInfo`, `ValueRequest`/`ValuePage`, `KvItem::from_prefix`, `KV_TEXT_PREVIEW`, `KV_BYTES_PREVIEW`, `KV_FULL_VALUE_MAX`, `MAX_SCAN_LIMIT`, `MAX_SCAN_CALLS`, `SCAN_COUNT`; Task 7 `RedisConnection`.
- Produces `KeyValueConnection::{overview, scan, key_info, read_value}` for `RedisConnection`:
  - `overview`: standalone → `CONFIG GET databases` (falls back to 16 when `CONFIG` is denied) + `INFO keyspace` counts; cluster → one database (0) whose count is the sum of `DBSIZE` over primaries; `nodes` from `CLUSTER NODES` (in Redis 6.0; `CLUSTER SHARDS` is 7.0+ and not used) (standalone: one node); `separator` from the `key_separator` option.
  - `scan` algorithm: `limit` clamped to `1..=MAX_SCAN_LIMIT`; loop `SCAN <c> MATCH <pattern> COUNT 1000 [TYPE <t>]` until `limit` keys are collected, the cursor returns to `0` (page cursor `None`), or `MAX_SCAN_CALLS` (100) calls were made (page cursor = the current cursor, so a sparse pattern returns early instead of walking 1M keys in one request); duplicates within a page dropped; key types fetched with one pipelined `TYPE` per key unless `key_type` was given. Cluster cursor is `"<primary index>:<cursor>"` over primaries sorted by address, each `SCAN` routed with `RoutingInfo::SingleNode(ByAddress)`.
  - `key_info`: `TYPE`, `PTTL` (`-2` → `Ok(None)`, `-1` → `ttl_ms: None`), length (`STRLEN HLEN LLEN SCARD ZCARD XLEN`), `OBJECT ENCODING`, `MEMORY USAGE` (default samples; `None` if denied).
  - `read_value`: `String` → `STRLEN`, then (when `full == false`) `GETRANGE 0 65535` when longer than `KV_BYTES_PREVIEW`, cut by `KvItem::from_prefix` (text keeps 64 KiB, binary 1 KiB, spec §7.1); `full == true` over `KV_FULL_VALUE_MAX` → `run.cell_too_large` (`params.len`). `HashField` → `HGET` (same caps, `redis.key_not_found` when absent). `Hash`/`Set` → `HSCAN`/`SSCAN` with count (default 100) and pattern; `List` → `LRANGE start start+count-1` + `LLEN`; `ZSet` → `ZRANGE`/`ZREVRANGE … WITHSCORES` + `ZCARD` (scores are Redis's own strings); `Stream` → `XRANGE`/`XREVRANGE` with `COUNT count+1` (extra entry gives `next`), `XLEN`, `XINFO GROUPS`. Every item goes through `KvItem::from_prefix` with its full `len`. Wrong type → `redis.wrong_type`.

- [ ] **Step 1: Write failing integration tests** (inside `mod browse {}` in `tests/redis.rs`)
  ```rust
  #[tokio::test] async fn redis_scan_1m_keys_never_blocks_server() {
      // debug_command: DEBUG POPULATE 1000000 key; CONFIG SET slowlog-log-slower-than 5000; SLOWLOG RESET
      // page through 20 scans of limit 1000; collect keys
      // INFO commandstats has no "cmdstat_keys"; SLOWLOG GET 128 has no entry for SCAN or TYPE
  }
  #[tokio::test] async fn redis_scan_sparse_pattern_is_bounded()  // 1M keys, pattern "nomatch:*" → returns ≤ 100 SCAN calls with cursor Some(_)
  #[tokio::test] async fn redis_scan_type_filter()
  #[tokio::test] async fn redis_read_each_type_pages()            // string/hash/list/set/zset/stream windows, totals, stream next id
  #[tokio::test] async fn redis_huge_values_are_paged_and_previewed() {
      // 100 MB text string: read_value(String{full:false}) → bytes.len()==65_536, len==104_857_600; full:true → "run.cell_too_large"
      // 2 KB binary string (0xff…): bytes.len()==1_024, len==2_048
      // hash with 1M fields (DEBUG-free: pipelined HSET batches): Hash{count:100} → ≤ ~100 entries + cursor
      // one 10 MB text hash value → item preview 65_536, len 10_485_760; commandstats has no hgetall/smembers/lrange-all
  }
  #[tokio::test] async fn redis_overview_on_6_2()                 // redis:6.2 standalone: overview() lists 16 databases with counts, one node
  #[cfg(target_os = "linux")] #[tokio::test] async fn redis_cluster_scan_covers_all_masters() // overview().mode == Cluster with 3 primary nodes (CLUSTER NODES); 300 keys over 3 slot ranges, full scan returns 300 distinct
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-redis --features integration --test redis -- browse::`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-redis && git commit -m "feat(redis): scan-only key browsing and windowed value reads"`

### Task 9: `nc-driver-redis`: typed writes with driver-level read-only

**Files:**
- Create: `crates/nc-driver-redis/src/write.rs`
- Modify: `crates/nc-driver-redis/src/lib.rs` (`mod write`), `crates/nc-driver-redis/src/connect.rs`, `crates/nc-driver-redis/tests/redis.rs`

**Interfaces:**
- Produces `KeyValueConnection::apply(db, op) -> NcResult<KvReply>`; when the connection is read-only every op returns `safety.read_only_blocked` before anything is sent. Mapping:
  - `SetString` → `SET k v [KEEPTTL]`; `HashSet` → `HSET`; `HashDel` → `HDEL`; `ListPush` → `LPUSH`/`RPUSH`; `SetAdd`/`SetRem` → `SADD`/`SREM`; `ZAdd` → `ZADD k <score> m`; `ZRem` → `ZREM`; `StreamAdd` → `XADD k <id|*> f v …`; `StreamDel` → `XDEL`; `Expire` → `PEXPIRE`; `Persist` → `PERSIST`.
  - `SetReplace` / `ZReplace` → atomic pipeline (`MULTI`/`EXEC`) of remove + add.
  - `ListSet` / `ListRemoveAt` → one Lua script each that first checks `LINDEX k i == expected` (else error `NC_LIST_CHANGED` → `redis.list_changed`); `ListRemoveAt` then `LSET` a random 16-byte sentinel and `LREM k 1 sentinel` **(plan decision: Redis has no remove-by-index; the check stops edits landing on a shifted element)**.
  - `Rename` → `RENAMENX` (`0` → `redis.key_exists`) **(plan decision: never overwrite another key silently)**.
  - `Delete` → `UNLINK` (cluster: one call per key) **(plan decision: `UNLINK` frees huge keys off the main thread)**.
  - `Create` → string: `SET k v NX [PX ttl]` (nil → `redis.key_exists`); other types: one Lua script that fails with `NC_KEY_EXISTS` when the key exists, then writes the values and optional `PEXPIRE` atomically.

- [ ] **Step 1: Write failing integration tests** (inside `mod write {}` in `tests/redis.rs`)
  ```rust
  #[tokio::test] async fn redis_edit_hash_and_zset() {  // spec acceptance
      // Create hash {name: "a"}; HashSet name="b"; HashDel; read back → {"name":"b"} then field gone
      // Create zset {m1: "1"}; ZAdd m1 "2.5"; ZReplace m1→m2 "3"; read → [("m2","3")]
  }
  #[tokio::test] async fn redis_binary_key_edit_rename_delete_roundtrip() {
      let k = KvBytes(b"\xff\xfe:\x00k".to_vec()); let v = KvBytes(b"\x00\xc3\x28".to_vec());
      // Create String(v) → raw GET equals v; Expire 60000 → PTTL > 0; Rename to b"\xffnew" → old gone, new GET == v; Delete → EXISTS 0
  }
  #[tokio::test] async fn redis_list_edit_detects_shifted_index()   // LPUSH by another client between read and ListSet → "redis.list_changed"
  #[tokio::test] async fn redis_rename_refuses_existing_target()     // "redis.key_exists", both keys unchanged
  #[tokio::test] async fn redis_create_refuses_existing_key()        // each NewKeyValue type
  #[tokio::test] async fn redis_ttl_set_and_persist()
  #[tokio::test] async fn redis_delete_uses_unlink()                 // INFO commandstats: cmdstat_unlink present, cmdstat_del absent
  #[tokio::test] async fn redis_read_only_connection_refuses_every_op() // read_only=true: each KvOp → "safety.read_only_blocked"; INFO commandstats shows no write command was received
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-redis --features integration --test redis -- write::`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-redis && git commit -m "feat(redis): typed key edits with driver-level read-only"`

### Task 10: `nc-driver-redis`: console session, INFO, clients, slowlog

**Files:**
- Create: `crates/nc-driver-redis/src/{console,server}.rs`
- Modify: `crates/nc-driver-redis/src/lib.rs` (`mod console; mod server;`), `crates/nc-driver-redis/src/connect.rs`, `crates/nc-driver-redis/tests/redis.rs`

**Interfaces:**
- Consumes: Task 1 `KvConsole` (incl. `stopper`), `KvReply`, `KvItem::from_prefix`, `CONSOLE_MAX_ELEMENTS`, `InfoSection`/`ClientEntry`/`SlowlogEntry`; Task 6 `nc_core::kv::{classify_command, kind_from_flags, Classified}`; Task 7 connect path; Task 8 `KvOverview.nodes` (`KvNode.id`).
- Produces:
  - `KeyValueConnection::classify(db, argv)`: `nc_core::kv::classify_command(argv, db, <connection name from config>)`, `NotInTable` → cached `COMMAND INFO` → `kind_from_flags`; `Refused` → `redis.command_refused` (`params.command`).
  - `open_console(db) -> Box<dyn KvConsole>` = `RedisConsole`, always on its **own** connection so stopping it never touches the browser: standalone → a dedicated multiplexed connection (same TLS/auth path, `SELECT db`); cluster → a dedicated `ClusterConnection` from the same client settings (routing by key); in cluster mode `SELECT`, `MULTI`, `EXEC`, `DISCARD`, `WATCH`, `UNWATCH` are refused with `redis.command_refused` (a routed cluster connection cannot hold a transaction).
  - `RedisConsole::stopper()`: a `QueryCanceller` that shuts down that console connection's driver task, so a pending `BLPOP k 0` ends with `session.connection_lost` and the multiplexed queue is dropped with it.
  - `RedisConsole::run(argv)`: re-classifies with `self.db()`; read-only + write → `safety.read_only_blocked` (also while inside `MULTI`); tracks `SELECT n` (on success) and `MULTI`/`EXEC`/`DISCARD`; converts replies to `KvReply` (bulk through `KvItem::from_prefix`: text 64 KiB, binary 1 KiB; arrays/maps/sets keep `CONSOLE_MAX_ELEMENTS` items then `Omitted { count }`); server error replies are `Ok(KvReply::Error)`, not `Err`. A dropped or stopped connection → `Err(session.connection_lost)` and every later `run` fails the same way; it never re-dials or re-sends.
  - `server.rs`: `parse_info(&str) -> Vec<InfoSection>`, `parse_client_list(&str) -> Vec<ClientEntry>`, `parse_slowlog(redis::Value) -> Vec<SlowlogEntry>`; `info`/`client_list`/`slowlog` accept `node` (a `KvNode.id`; `None` = standalone server or first primary).

- [ ] **Step 1: Write failing tests.** Unit: `parse_info_sections`, `parse_client_list_fields`, `parse_slowlog_entries` (fixtures captured from Redis 7.2 output). Integration (console tests inside `mod console {}`, the server test inside `mod server {}` in `tests/redis.rs`):
  ```rust
  #[tokio::test] async fn console_classify_uses_given_db()         // classify(3, ["FLUSHDB"]) → Dangerous(FlushDb{db:3})
  #[tokio::test] async fn console_select_switches_db()             // run SELECT 2; SET a 1; db()==2; raw SELECT 2 GET a == "1"
  #[tokio::test] async fn console_multi_exec_and_state()           // MULTI → in_multi(); SET; EXEC → Array([Simple("OK")]); !in_multi()
  #[tokio::test] async fn console_refuses_subscribe_monitor_auth() // each → "redis.command_refused"
  #[tokio::test] async fn console_read_only_blocks_queued_write_in_multi() {
      // read_only: MULTI ok; SET k v → Err("safety.read_only_blocked"); EXEC → empty array; key absent
  }
  #[tokio::test] async fn console_error_reply_is_ok_error()        // INCR on a string → Ok(KvReply::Error("ERR value is not an integer…"))
  #[tokio::test] async fn console_lost_connection_never_resends()  // CLIENT KILL the console's id from another client → Err("session.connection_lost") twice
  #[tokio::test] async fn console_stopper_ends_blocking_blpop()    // run BLPOP k 0 in a task; cancel stopper() → Err("session.connection_lost") in < 1 s; browser connection still answers PING
  #[cfg(target_os = "linux")] #[tokio::test] async fn console_cluster_refuses_multi_and_select() // cluster console: MULTI, SELECT 1 → "redis.command_refused"; GET routed OK
  #[tokio::test] async fn info_client_list_slowlog_from_server()
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-redis --features integration --test redis -- console:: server::`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p nc-driver-redis && cargo test -p nc-driver-redis --features integration`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-redis && git commit -m "feat(redis): console sessions, server info, clients and slowlog"`

---

## Milestone C: MongoDB driver

### Task 11: `nc-driver-mongo`: shell-JSON parser and formatter

**Files:**
- Create: `crates/nc-driver-mongo/{Cargo.toml,src/lib.rs,src/shell_json.rs,tests/fixtures/shell_syntax.json}`
- Modify: `Cargo.toml` (workspace member)

**Interfaces:**
- Produces:
  - Accepted input **(plan decision: Extended JSON v2 plus the mongosh constructors users paste from Compass/mongosh; still data only, no expressions, so no JS engine)**: JSON with unquoted keys (`[A-Za-z_$][A-Za-z0-9_$]*`), single-quoted strings, trailing commas, `//` and `/* */` comments, canonical/relaxed EJSON (`{"$oid": …}`, `{"$date": …}`, `{"$numberDecimal": …}`…), and constructors `ObjectId("…")`, `ISODate("…")`, `new Date("…")`, `NumberLong(…)`, `NumberInt(…)`, `NumberDecimal("…")`, `UUID("…")`, `BinData(sub, "base64")`, `Timestamp(t, i)`, `MinKey()`, `MaxKey()`, `/pattern/flags`. Integers that fit i32 → Int32, else Int64; numbers with `.`/exponent → Double.
  - `pub fn parse(text: &str, what: JsonInput) -> NcResult<Bson>`: `Filter`/`Projection`/`Sort`/`Document`/`IndexKeys` must be a document (empty text → `{}`), `Pipeline`/`Documents` an array (`Documents` also accepts one document), `Value` anything. Errors → `mongo.json_invalid` (`params.what`, `params.line`, `params.column`, 1-based).
  - `pub fn format(v: &Bson, pretty: bool) -> String`: inverse of `parse` using the constructor forms (`ObjectId("…")`, `ISODate("…Z")` with milliseconds, `NumberLong("…")`, `NumberDecimal("…")`, `BinData(4, "…")`, Double always with a `.` or exponent, `NumberInt` never needed because plain integers parse as Int32; Int32-range Int64 printed as `NumberLong("1")`), keys quoted only when needed, field order kept. Values without a constructor form print as canonical EJSON objects, which `parse` accepts: NaN/±Infinity as `{$numberDouble: "NaN"}` / `{$numberDouble: "Infinity"}` / `{$numberDouble: "-Infinity"}`, Symbol `{$symbol: "…"}`, Code `{$code: "…"}`, CodeWithScope `{$code: "…", $scope: {…}}`, Undefined `{$undefined: true}`, DBPointer `{$dbPointer: {…}}`; `-0.0` prints as `-0.0`.
  - `pub fn to_canonical(d: &Bson) -> serde_json::Value` (`into_canonical_extjson`) and `pub fn from_canonical(v: &serde_json::Value) -> NcResult<Bson>`.
  - `tests/fixtures/shell_syntax.json`: array of `{ "canonical": <ejson>, "shell": "<text>" }` covering every BSON type (incl. NaN, ±Infinity, -0.0 and the deprecated types above), `shell` written with `pretty = false`; the UI display formatter (Task 25) is tested against the same file.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn parses_shell_constructors() {
      let d = parse(r#"{_id: ObjectId("65a1b2c3d4e5f60718293a4b"), n: NumberLong(5), at: ISODate("1969-12-31T23:59:59.123Z"), 'x': 1.0,}"#, JsonInput::Filter).unwrap();
      // _id is ObjectId, n is Int64(5), at is DateTime(-877 ms), x is Double(1.0)
  }
  #[test] fn errors_carry_line_and_column()   // "{a: \n ObjectId(1)}" → code mongo.json_invalid, line "2", what "filter"
  #[test] fn fixture_pairs_match()             // for each pair: format(&from_canonical(c)?, false) == shell && to_canonical(&parse(shell, JsonInput::Value)?) == c
  #[test] fn formats_non_constructor_values_as_canonical() // NaN → {$numberDouble: "NaN"}, -0.0 → -0.0, Symbol → {$symbol: "s"}; each parses back
  proptest! { #[test] fn shell_json_roundtrip_preserves_every_bson_type(doc in arb_document(4)) {
      // arb_document: ObjectId, Decimal128, Int32, Int64 (incl. ±2^53+1), Double (incl. 1.0, -0.0, NaN, ±inf),
      // DateTime (pre-1970, ms), Binary subtypes 0/4, Timestamp, Regex, MinKey, MaxKey, Null, nested arrays/docs,
      // keys with '.', '$', unicode, repeated order
      let text = format(&Bson::Document(doc.clone()), true);
      prop_assert_eq!(bson::to_vec(&parse(&text, JsonInput::Document).unwrap())?, bson::to_vec(&doc)?);
  }}
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-mongo shell_json`. Expected: FAIL.
- [ ] **Step 3:** Implement a one-pass recursive-descent parser over chars with line/column tracking; formatter is a match over `Bson`.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add Cargo.toml Cargo.lock crates/nc-driver-mongo && git commit -m "feat(mongo): lossless shell-json parser and formatter"`

### Task 12: `nc-driver-mongo`: write guard and aggregate classification

**Files:**
- Create: `crates/nc-driver-mongo/src/guard.rs`
- Modify: `crates/nc-driver-mongo/src/lib.rs` (`mod guard`)

**Interfaces:**
- Produces:
  - `pub fn pipeline_write_stage(pipeline: &[Bson]) -> Option<&'static str>`: `Some("$out")`/`Some("$merge")` when any stage (any position) is `$out`/`$merge`, looking recursively into `$facet` branches, `$lookup.pipeline` and `$unionWith.pipeline`; a stage that is not a single-key document counts as a write (`Some("invalid")`) **(plan decision: unclassifiable = write, spec §10)**.
  - `pub fn classify_pipeline(text: &str) -> NcResult<StatementKind>`: parse as `Pipeline`, `Write` when a write stage exists, else `Read`. `MongoConnection::classify_aggregate` delegates here.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn guard_blocks_out_merge_anywhere() {
      for p in [r#"[{$match:{}},{$out:"x"}]"#, r#"[{$merge:{into:"x"}}]"#,
                r#"[{$facet:{a:[{$match:{}}],b:[{$out:"x"}]}}]"#,
                r#"[{$lookup:{from:"c",pipeline:[{$merge:"x"}],as:"y"}}]"#,
                r#"[{$unionWith:{coll:"c",pipeline:[{$out:"x"}]}}]"#,
                r#"[{"$merge":{into:"x"}}]"#, r#"[{$match:{}, $out:"x"}]"#] {
          assert_eq!(classify_pipeline(p).unwrap(), StatementKind::Write, "{p}");
      }
      assert_eq!(classify_pipeline(r#"[{$match:{out:"$out"}},{$group:{_id:"$a"}}]"#).unwrap(), StatementKind::Read);
  }
  #[test] fn classify_pipeline_rejects_non_array()   // "{}" → mongo.json_invalid
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-mongo guard`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-mongo && git commit -m "feat(mongo): detect write stages in aggregation pipelines"`

### Task 13: `nc-driver-mongo`: connect (URI/SRV/form, TLS, authSource, replica set, SSH)

**Files:**
- Create: `crates/nc-driver-mongo/src/{connect,errors}.rs`, `crates/nc-driver-mongo/tests/mongo.rs`
- Modify: `crates/nc-driver-mongo/src/lib.rs`, `crates/nc-driver-mongo/Cargo.toml`

**Interfaces:**
- Consumes: `nc_core::tls::ensure_crypto_provider`, `ConnectParams`, Task 1 `Paradigm::Document` and codes (`config.mongo_*`, `mongo.srv_lookup_failed`), Task 5 fixtures (`mongo`, `MongoOpts`, `TlsFixture`, `sshd`), `nc_tunnel::Tunnel` (tests).
- Produces:
  - `pub fn driver() -> Arc<dyn Driver>`: `kind: Mongo`, `display_name: "MongoDB"`, `default_port: 27017`, `paradigm: Document`, `capabilities: QUERY | BROWSE | EDIT_DATA | CANCEL_QUERY`.
  - Options: `authSource`, `replicaSet`, `directConnection` (`true`/`false`) only; anything else → `config.invalid_option`.
  - `validate`: `Tcp` or `Uri` with scheme `mongodb`/`mongodb+srv`; `UnixSocket` → `config.unix_socket_unsupported`; `tls.client_cert_path` set → `config.mongo_client_cert_unsupported` **(plan decision: the driver reads the client key only from a file, which would put it on disk in plaintext, forbidden by spec §2)**; `VerifyCa` → `config.tls_mode_unsupported` (`reason = driver`; the rustls build cannot skip only the host-name check); `ssh` + `VerifyFull` → `config.tls_mode_unsupported` (`reason = via_ssh`; the certificate cannot match `127.0.0.1`) **(plan decision: refuse rather than silently weaken TLS; `Require` still encrypts through the tunnel)**; `ssh` + `mongodb+srv` or multi-host URI → `config.ssh_needs_tcp`; `ssh` without `directConnection=true` → `config.mongo_ssh_needs_direct_connection`.
  - `MongoConnection::connect(params)`:
    - First calls `nc_core::tls::ensure_crypto_provider()` (the mongodb driver builds its own rustls config; a second provider would panic).
    - Read-only flag captured from `params.config.read_only` (used by Tasks 14 and 15).
    - `Uri` → `ClientOptions::parse(uri)` (SRV/TXT lookup happens here; resolver errors → `mongo.srv_lookup_failed`, `detail` = resolver message); `Tcp` → `ClientOptions::builder()` with one `ServerAddress::Tcp` (OS resolver).
    - With `tcp_override`: hosts = `[127.0.0.1:<port>]`, `direct_connection = Some(true)`, `repl_set_name = None`.
    - Credential: `auth.username` + `db_password`, `source = options.authSource` (driver default otherwise); form fields win over URI parameters.
    - TLS from `TlsConfig`: `Disable` → off; `Require` → `allow_invalid_certificates = true`; `VerifyFull` → full check; CA roots from `TlsMaterial.roots_pem` written to a `tempfile::NamedTempFile` (public certificates only) kept alive with the connection; `Prefer` → TLS with `server_selection_timeout = min(connect, 5 s)`, on a TLS/selection failure retry plaintext and warn `tls.prefer_plaintext_fallback` **(plan decision: Mongo has no opportunistic TLS; the shortened first attempt keeps a plaintext server from costing two full timeouts)**.
    - `connect_timeout` and `server_selection_timeout` = connect timeout; `app_name = "Navichicken"`; then `ping` on `admin` (forces auth), `buildInfo` for the version, `hello` for `setName`.
    - `server_info`: `product: "MongoDB"`, `version` from `buildInfo` (`+ " (rs: <setName>)"` when in a replica set).
  - `errors.rs`: auth failure (code 18) → `db.auth_failed`; server selection timeout → `db.connect_failed` (`detail` = topology description); I/O timeout → `db.timeout`; TLS → `tls.handshake_failed`; SRV/DNS resolver error → `mongo.srv_lookup_failed`; `Interrupted` (code 11601) → `db.query_canceled`; other command errors → `db.server_error` (`params.code`, `params.code_name`).

- [ ] **Step 1: Write failing tests.** Unit: `validate_rejects_client_cert`, `validate_rejects_verify_ca`, `validate_rejects_ssh_verify_full`, `validate_rejects_ssh_srv_and_multi_host`, `validate_requires_direct_connection_with_ssh`, `validate_rejects_unknown_option`. Integration (`--features integration`, all inside `mod connect {}` in `tests/mongo.rs`; the SRV test needs the network's DNS resolver, so it lives here and not in unit tests):
  ```rust
  #[tokio::test] async fn mongo_srv_lookup_failure_maps_code() {
      let params = ConnectParams { /* Endpoint::Uri("mongodb+srv://u@nc-test.invalid/"), auth.username "u" */
                                   db_password: Some(SecretString::from("secretpw")), ..test_params() };
      let e = MongoConnection::connect(params).await.unwrap_err();
      assert_eq!(e.code, "mongo.srv_lookup_failed");
      assert!(!format!("{e:?}").contains("secretpw"));   // the supplied password is never echoed
  }
  ```
  plus `mongo_connect_ping_server_info` (version starts `7.`), `mongo_auth_source_and_wrong_password` (root user in `admin`: `authSource=admin` OK; wrong pw → `db.auth_failed`), `mongo_tls_verify_full_and_require` (rcgen cert), `mongo_prefer_falls_back_to_plaintext_with_warning`, `mongo_replica_set_direct_connection_reports_set_name`, `mongo_tunnel_via_sshd_single_node` (repl set container through `Tunnel`, `directConnection=true`), `mongo_smoke_on_5_0`.
- [ ] **Step 2:** Run `cargo test -p nc-driver-mongo && cargo test -p nc-driver-mongo --features integration --test mongo -- connect::`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p nc-driver-mongo && cargo test -p nc-driver-mongo --features integration --test mongo -- connect::`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-mongo Cargo.lock && git commit -m "feat(mongo): uri, srv, tls, auth source, replica set and ssh connections"`

### Task 14: `nc-driver-mongo`: explorer, find, aggregate, explain, count, `killOp` cancel

**Files:**
- Create: `crates/nc-driver-mongo/src/read.rs`
- Modify: `crates/nc-driver-mongo/src/lib.rs` (`mod read`), `crates/nc-driver-mongo/src/connect.rs`, `crates/nc-driver-mongo/tests/mongo.rs`

**Interfaces:**
- Produces `DocumentConnection` reads for `MongoConnection`:
  - `list_databases` (`list_database_names`, `authorizedDatabases: true`), `list_collections` (type `collection`/`view`/`timeseries`, sorted by name, `system.*` included), `list_indexes` (keys as canonical EJSON, `unique`, `sparse`, `expireAfterSeconds`).
  - `find`: parse filter/projection/sort (Task 11), `find(filter).projection().sort().skip().limit()` with `comment = op_tag` and `batch_size = opts.fetch_batch`; each document → `to_canonical` → `ExecEvent::Rows` of `doc_column()`; sink `Break` drops the cursor (driver sends `killCursors`) and returns `Ok(())`.
  - `aggregate`: parse pipeline; read-only + `pipeline_write_stage` → `safety.read_only_blocked` (`params.stage`) before sending; `comment = op_tag`.
  - `explain`: `runCommand({explain: {find…} | {aggregate…, cursor: {}}, verbosity})`, returned as relaxed EJSON for display; read-only + write stage → blocked as above.
  - `count`: `count_documents(filter)`.
  - `canceller(op_tag)`: `admin.aggregate([{$currentOp: {}}, {$match: {"command.comment": op_tag}}])`, then `killOp` each `opid` (own operations need no extra privilege); nothing running → `Ok(())` **(plan decision: tagging each operation with a `comment` finds its `opid` without a second connection-level lookup)**. The cancelled `find`/`aggregate` returns `db.query_canceled`.
  - `render_document` = `format(from_canonical(v), true)`; `check_json` = `parse(text, what).map(drop)`.

- [ ] **Step 1: Write failing integration tests** (inside `mod read {}` in `tests/mongo.rs`): `mongo_explorer_lists_dbs_collections_views_indexes` (collection + view + time-series + compound/unique/TTL index); `mongo_find_filter_projection_sort_skip_limit`; `mongo_find_respects_sink_break` (10,000 docs, sink breaks at 100 → `Ok`, next `find` works); `mongo_run_aggregate` (spec acceptance: `$group` result as expected); `mongo_explain_find_and_aggregate` (`queryPlanner.winningPlan` present); `mongo_count_with_filter`; `mongo_cancel_long_find` (1,000 docs, filter `{$where: "sleep(100) || true"}`, cancel after 500 ms → `db.query_canceled` in < 3 s); `mongo_read_only_blocks_merge_in_explain`.
- [ ] **Step 2:** Run `cargo test -p nc-driver-mongo --features integration --test mongo -- read::`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-mongo && git commit -m "feat(mongo): explorer, find, aggregate, explain and killOp cancel"`

### Task 15: `nc-driver-mongo`: document writes and index management

**Files:**
- Create: `crates/nc-driver-mongo/src/write.rs`
- Modify: `crates/nc-driver-mongo/src/lib.rs` (`mod write`), `crates/nc-driver-mongo/src/connect.rs`, `crates/nc-driver-mongo/tests/mongo.rs`

**Interfaces:**
- Produces `DocumentConnection::write(target, op)`; read-only → `safety.read_only_blocked` for every `DocWrite` before sending.
  - `Insert` → `insert_many` of one or more documents → `Inserted { count }`.
  - `ReplaceById` → parse `id` (canonical) and `document`; the document's `_id`, when present, must equal `id` (else `mongo.id_changed`); `replace_one({_id: id}, doc)`; `matched != 1` → `edit.affected_rows_mismatch` (`expected = 1`, `actual = matched`).
  - `SetFields` → `update_one({_id}, {$set: {...}, $unset: {...}})` with the same `matched == 1` rule; empty `set` and `unset` → `edit.no_changes`. Paths are dotted (`a.b` addresses a nested field); top-level keys containing `.` or starting with `$` are edited by the UI with `ReplaceById` instead (Task 25).
  - `DeleteByIds` → `delete_many({_id: {$in: ids}})` → `Deleted { count }` (the engine warns `mongo.documents_missing` when `count < ids.len()`; standalone servers have no transaction to roll back) **(plan decision: report, not fail, on already-deleted documents)**.
  - `CreateIndex` → `IndexModel` with `name`, `unique`, `sparse`, `expire_after` → `IndexCreated { name }`; `DropIndex` → `"_id_"` refused with `mongo.cannot_drop_id_index`, else `drop_index`.

- [ ] **Step 1: Write failing integration tests** (inside `mod write {}` in `tests/mongo.rs`)
  ```rust
  #[tokio::test] async fn mongo_edit_document_then_verify_by_query()     // spec acceptance: ReplaceById, then find({_id}) shows new field
  #[tokio::test] async fn mongo_edit_unchanged_document_is_bson_identical() {
      // insert a doc holding every BSON type from Task 11's fixture via raw driver;
      // text = render_document(canonical); ReplaceById(id, text) → Updated{matched:1, modified:0};
      // raw find_one bytes == original bytes
  }
  #[tokio::test] async fn mongo_set_fields_and_unset()
  #[tokio::test] async fn mongo_replace_keeps_dotted_and_dollar_keys()  // doc {"a.b": 1, "$x": 2}: ReplaceById with "a.b": 3 → top-level "a.b" == 3, no nested a.b, "$x" unchanged
  #[tokio::test] async fn mongo_replace_missing_id_reports_mismatch()   // "edit.affected_rows_mismatch"
  #[tokio::test] async fn mongo_replace_changing_id_refused()           // "mongo.id_changed"
  #[tokio::test] async fn mongo_insert_and_delete_by_ids()
  #[tokio::test] async fn mongo_create_and_drop_index()                 // unique + TTL visible in list_indexes; drop "_id_" refused
  #[tokio::test] async fn mongo_read_only_driver_refuses_writes_and_merge() {
      // read_only: every DocWrite → "safety.read_only_blocked"; aggregate [{$merge:{into:"x"}}] → same, collection "x" absent
  }
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-mongo --features integration --test mongo -- write::`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p nc-driver-mongo && cargo test -p nc-driver-mongo --features integration`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-mongo && git commit -m "feat(mongo): document edits and index management"`

---

## Milestone D: App engine and commands

### Task 16: App: driver registration, paradigm, URI parsing, connection checks

**Files:**
- Modify: `src-tauri/Cargo.toml`, `src-tauri/src/state.rs`, `src-tauri/src/ipc/types.rs`, `src-tauri/src/commands/uri.rs`, `src-tauri/src/engine/connect.rs`, `src-tauri/src/engine/sessions.rs`, `src-tauri/src/engine/data.rs`, `src-tauri/src/commands/explorer.rs`, `ui/src/ipc/bindings.ts` (regenerated), `ui/src/app/App.test.tsx` (driver fixtures gain `paradigm`)
- Test: `src-tauri/src/state.rs`, `src-tauri/src/commands/uri.rs`, `src-tauri/src/engine/tests.rs`

**Interfaces:**
- Consumes: `nc_driver_redis::driver()` (Task 7), `nc_driver_mongo::driver()` (Task 13), `nc_core::config::split_mongo_uri` / `MongoUriParts` (Task 3), `FakeKv`, `FakeDocs`, `session.wrong_paradigm` (Task 1).
- Produces:
  - `AppState::new` registers MySQL, Postgres, Redis, Mongo (in that order).
  - `DriverInfoView.paradigm: Paradigm` (`"sql" | "key_value" | "document"`).
  - `uri::parse` for `Redis` (`redis`, `rediss`) and `Mongo` (`mongodb`, `mongodb+srv`):
    - Redis: user info → `auth.username` / password; path `/n` → option `db`; `rediss://` → `TlsMode::VerifyFull`, `rediss://…#insecure` → `Require`, `redis://` → `Disable`; a single host becomes `Tcp`.
    - Mongo: `mongodb` / `mongodb+srv` branch off **before** `Url::parse` (which rejects `h1:27017,h2:27017`): the URI is split with `split_mongo_uri` and its query pairs are edited as strings, then rebuilt with `MongoUriParts::to_uri`. Single host without `+srv` whose query holds only the known parameters below → `Tcp` + options; multi-host, `+srv`, or any other parameter (`retryWrites`, `w`, `appName`, `readPreference`…) → `Endpoint::Uri` with the cleaned URI (the Phase 1 `keep_uri` pattern), so Task 13's option whitelist never sees unknown keys; `authSource`, `replicaSet`, `directConnection` → options (removed from the URI); `tls`/`ssl=true` and every `+srv` URI → `VerifyFull`, `tlsInsecure`/`tlsAllowInvalidCertificates=true` → `Require`, `tlsCAFile` → `ca_cert_path`, all removed from the stored URI; `tlsCertificateKeyFile` → `config.mongo_client_cert_unsupported`. Form fields are the source of truth afterwards.
  - `tunnel_target` recognises `mongodb://` multi-host authorities through `split_mongo_uri`, without the `url` crate (→ `config.ssh_needs_tcp`).
  - `OpenConnection::kv(&self) -> NcResult<&dyn KeyValueConnection>` and `doc(&self) -> NcResult<&dyn DocumentConnection>` (`session.wrong_paradigm`, `params.expected`); SQL-only commands (`open_editor_session`, explorer, table data) return `session.wrong_paradigm` (`expected = sql`) on other paradigms instead of failing obscurely: `EditorSession::sql_connection` (sessions.rs) and `sql_conn` (data.rs) change from `db.not_implemented` to `session.wrong_paradigm`.
  - Test Connection and open work unchanged through `establish` (tunnel → TLS → auth → ping); `tunnel_target` already takes default ports from `DriverInfo.default_port` (no change; a test pins 6379 / 27017).
  - IPC/UI: regenerate `bindings.ts` (`DriverInfoView.paradigm`); UI test fixtures that build `DriverInfoView` add `paradigm: "sql"`.

- [ ] **Step 1: Write failing tests:** `new_state_registers_four_drivers`; `driver_info_view_has_paradigm`; `parse_rediss_uri_fills_tls_db_and_password` (`rediss://alice:p%40ss@cache.example:6380/4` → VerifyFull, port 6380, `db = "4"`, password `p@ss`, stored config has no password); `parse_redis_insecure_fragment_is_require`; `parse_mongo_srv_uri_keeps_uri_endpoint_and_splits_password` (`mongodb+srv://u:p@cluster0.example.net/shop?authSource=admin&retryWrites=true` → `Endpoint::Uri { uri: "mongodb+srv://u@cluster0.example.net/shop?retryWrites=true" }`, option `authSource=admin`, VerifyFull, password `p`); `parse_mongo_multi_host_moves_replica_set_and_tls` (`mongodb://u:p@h1:27017,h2:27017/db?replicaSet=rs0&tls=true` parses without `Url::parse`); `parse_mongo_single_host_with_extra_params_keeps_uri` (`mongodb://h:27017/db?retryWrites=true&w=majority` → `Endpoint::Uri`, no `retryWrites`/`w` options); `parse_mongo_rejects_client_cert_file`; `tunnel_target_multi_host_mongo_needs_tcp`; `tunnel_target_uses_driver_default_ports` (6379 / 27017); `open_and_test_fake_kv_connection_reports_steps`; `sql_commands_on_kv_connection_return_wrong_paradigm` (editor session, explorer and table-data commands).
- [ ] **Step 2:** Run `cargo test -p nc-app`. Expected: FAIL.
- [ ] **Step 3:** Implement; regenerate bindings with `cargo test -p nc-app -- --ignored export_bindings`; fix UI fixtures.
- [ ] **Step 4:** Run `cargo test -p nc-app && pnpm -C ui typecheck && pnpm -C ui exec vitest run src/app`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add src-tauri Cargo.lock ui/src/ipc/bindings.ts ui/src/app && git commit -m "feat(app): register redis and mongo drivers, parse their uris"`

### Task 17: App: safety gate for typed operations, confirmation tokens, result ownership

**Files:**
- Modify: `src-tauri/src/engine/run.rs` (`gate_kinds`, `GatedOutcome`, `gated`, `ResultStore`/`ResultOwner`), `src-tauri/src/engine/sessions.rs` (`OpenConnection.op_confirm`, `Engine::close`/`close_all`)
- Test: `src-tauri/src/engine/run/tests.rs`, `src-tauri/src/engine/tests.rs`

**Interfaces:**
- Consumes: Task 1 `DangerReason::{FlushDb, FlushAll, DeleteKeys, DeleteDocuments}` / `confirm_name()`, `FakeKv`, `FakeDocs`; Task 16 `OpenConnection::kv()/doc()`.
- Produces:
  - `pub(super) fn gate_kinds(items: &[(String /*preview*/, StatementKind)], env: Environment, read_only: bool) -> Gate`; `safety_gate` (SQL) becomes classify + `gate_kinds`. `ConfirmItem.sql_preview` carries the redis-cli/Mongo preview for these paths (field name kept to avoid churn in the bindings).
  - `#[derive(Serialize, Type)] #[serde(tag = "kind", rename_all = "snake_case")] pub enum GatedOutcome<T> { Done { value: T }, NeedsConfirmation { token: String, items: Vec<ConfirmItem> }, Blocked { code: String } }`.
  - `OpenConnection.op_confirm: Mutex<Option<String>>`: one pending token per connection; `pub(super) fn op_token(conn_id: ConnectionId, purpose: &str, payload: &impl Serialize) -> String` (SHA-256 via `TokenHasher` over purpose, id and the JSON payload). The slot is touched only by a call that presents a token (it is taken out, single use, whether it matches or not) or that issues a new one (`NeedsConfirmation` replaces it); a call whose gate result is `Allow` and that presents no token leaves a pending token alone, so a read in another tab or the console does not void a Prod confirmation.
  - `pub(super) async fn gated<T, F>(conn: &OpenConnection, purpose: &str, payload: &impl Serialize, items: Vec<(String, StatementKind)>, confirm_token: Option<String>, run: F) -> NcResult<GatedOutcome<T>>` where `F: Future<Output = NcResult<T>>`.
  - `ResultStore::insert_for_connection(conn_id, result) -> ResultId`; owner becomes `enum ResultOwner { Session(SessionId), Connection(ConnectionId) }`; `Engine::close(conn_id)` releases its connection-owned results; `fetch_page`/`fetch_cell`/`release_result` accept both.

- [ ] **Step 1: Write failing tests** (with `FakeKv`/`FakeDocs`):
  ```rust
  #[tokio::test] async fn gated_prod_write_needs_token_then_runs_once()
  #[tokio::test] async fn flushall_on_prod_requires_type_name_connection_name() // items[0].type_name == Some(conn.name)
  #[tokio::test] async fn flushdb_confirms_in_dev_and_blocks_read_only()
  #[tokio::test] async fn op_token_bound_to_payload_and_single_use()      // other payload → NeedsConfirmation again; reused token → NeedsConfirmation
  #[tokio::test] async fn read_between_confirmation_and_confirm_keeps_token() // Prod write → NeedsConfirmation; a gated read (Allow) runs; confirming with the token → Done
  #[tokio::test] async fn closing_connection_releases_connection_results() // fetch_page → "run.result_not_found"
  ```
  plus the existing `safety_gate` tests stay green.
- [ ] **Step 2:** Run `cargo test -p nc-app engine::`. Expected: FAIL.
- [ ] **Step 3:** Implement. Run `cargo test -p nc-app -- --ignored export_bindings`; no command signature changes here, so `bindings.ts` is expected unchanged (if it does change, commit it with the minimal UI fix).
- [ ] **Step 4:** Run `cargo test -p nc-app && pnpm -C ui typecheck`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add src-tauri/src/engine ui/src/ipc/bindings.ts && git commit -m "feat(app): safety gate and confirmation tokens for typed operations"`

### Task 18: App: Redis commands

**Files:**
- Create: `src-tauri/src/engine/redis.rs`, `src-tauri/src/engine/redis/tests.rs`, `src-tauri/src/commands/redis.rs`
- Modify: `src-tauri/src/engine/{mod,sessions}.rs`, `src-tauri/src/commands/mod.rs`, `src-tauri/src/bindings.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `ui/src/ipc/bindings.ts` (regenerated)

**Interfaces:**
- Consumes: `KeyValueConnection` (incl. `classify(db, argv)`), `KvConsole` (incl. `stopper()`), `KvOp::{kind, preview}`, `DangerReason::FlushAll` (Task 1); `nc_core::kv::parse_command_line` (Task 6); `OpenConnection::kv()` (Task 16); `gated`, `GatedOutcome`, `ConfirmItem` (Task 17); `HistoryRepo`, `HistoryLanguage::Redis` (Task 4); `FakeKv` (`ops`, `console_lines`, `drop_console_after`, `slow_console`).
- Produces commands (each registered in the three places):
  - `redis_overview(conn_id) -> KvOverview`
  - `redis_scan(conn_id, req: ScanRequest) -> ScanPage`
  - `redis_key_info(conn_id, db: u32, key: KvBytes) -> Option<KeyInfo>`
  - `redis_read_value(conn_id, db: u32, key: KvBytes, req: ValueRequest) -> ValuePage`
  - `redis_apply(conn_id, db: u32, op: KvOp, confirm_token: Option<String>) -> GatedOutcome<KvReply>` (items: `[(op.preview(), op.kind())]`)
  - `redis_open_console(conn_id, db: u32) -> SessionId`; `redis_close_console(session_id)`
  - `redis_console_run(session_id, line: String, confirm_token: Option<String>) -> GatedOutcome<ConsoleReply>` with `ConsoleReply { reply: KvReply, db: u32, in_multi: bool, elapsed_ms: u64, warnings: Vec<IpcError> }`: `parse_command_line` → `kv().classify(console.db(), argv)` → a `FlushAll { name }` kind gets `name` replaced by `OpenConnection.config.name` before gating (the type-back name is the connection's current name, not the one the driver saw at connect) → gate (`Refused` → `Err(redis.command_refused)`) → run with the connection's `query_secs` timeout (on timeout the console's `stopper()` is cancelled and the console marked dead: `run.timeout` with `outcome_unknown = "true"`); a dead console is reopened on the next run (same db, `session.reopened_transaction_lost` warning only when it was inside `MULTI`); every executed line is recorded with `language: Redis`, `database: Some(db.to_string())`.
  - `redis_console_stop(session_id)`: cancels the console's `stopper()`, kept in a separate map (not behind the console mutex), and marks the console dead, so a blocking `BLPOP k 0` ends at once and the next run reopens it **(plan decision: "Redis không hỗ trợ" cancel; abandoning the connection is the only stop)**.
  - `redis_server_info(conn_id, node: Option<String>) -> Vec<InfoSection>`, `redis_client_list(conn_id, node: Option<String>) -> Vec<ClientEntry>`, `redis_slowlog(conn_id, node: Option<String>, count: u32) -> Vec<SlowlogEntry>`.
  - Engine state: `Engine.consoles: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<ConsoleSession>>>>` and `Engine.console_stoppers: Mutex<HashMap<SessionId, Arc<dyn QueryCanceller>>>`, closed with their connection and on profile switch.

- [ ] **Step 1: Write failing tests** (`FakeKv`): `redis_apply_prod_needs_confirmation_then_applies`; `redis_apply_read_only_blocked_nothing_sent` (`FakeKv::ops()` empty); `redis_delete_confirms_in_dev`; `console_records_redacted_history_with_language` (the line `CONFIG SET requirepass s3cr3t` is stored without `s3cr3t`, with `language == Redis`); `console_flushall_prod_type_name` (`items[0].type_name == Some(OpenConnection.config.name)`); `console_flushdb_uses_console_db` (after `SELECT 3`, item reason `FlushDb { db: 3 }`); `console_del_is_plain_write` (Dev: `DEL k` runs without confirmation); `console_refused_command_errors` (`MONITOR`, `KEYS *`); `console_reopens_after_loss_with_multi_warning` (warning only when the lost console was inside `MULTI`); `console_stop_does_not_wait_for_running_command` (`slow_console`; stop returns at once, the pending run ends with `session.connection_lost`, the next run reopens); `redis_scan_passes_through_cursor`. The existing `capability_grants_only_core_dialog_and_app_commands` and `build_rs_lists_every_registered_command` tests in `bindings.rs` must pass with the new commands (three-place rule).
- [ ] **Step 2:** Run `cargo test -p nc-app redis`. Expected: FAIL.
- [ ] **Step 3:** Implement; regenerate bindings with `cargo test -p nc-app -- --ignored export_bindings`.
- [ ] **Step 4:** Run `cargo test -p nc-app && git diff --stat ui/src/ipc/bindings.ts && pnpm -C ui typecheck`. Expected: PASS; bindings changed only by the new types/commands.
- [ ] **Step 5:** Commit: `git add src-tauri ui/src/ipc/bindings.ts && git commit -m "feat(app): redis browser, edit and console commands"`

### Task 19: App: Mongo commands and export

**Files:**
- Create: `src-tauri/src/engine/mongo.rs`, `src-tauri/src/engine/mongo/tests.rs`, `src-tauri/src/commands/mongo.rs`
- Modify: `src-tauri/src/engine/{mod,sessions}.rs` (`Engine` canceller map by `op_id`), `src-tauri/src/commands/mod.rs`, `src-tauri/src/bindings.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `ui/src/ipc/bindings.ts` (regenerated)

**Interfaces:**
- Consumes: `DocumentConnection`, `DocWrite::{kind, preview}`, `flatten_page`, `ejson_cell`, `doc_column`, `FakeDocs` (Task 1); `OpenConnection::doc()` (Task 16); `ResultBuffer`, `ResultStore::insert_for_connection`, `gated`, `GatedOutcome` (Task 17); `HistoryRepo`, `HistoryLanguage::Mongo` (Task 4); Phase 1 `ExportFormat`/`ExportSummary`.
- Produces:
  - Types: `DocRow { id: Option<String> /*canonical EJSON of _id*/, cells: Vec<IpcValue>, ejson: Option<String>, len: usize }` (`ejson` = the whole document only when its text is ≤ 64 KB **and** it holds no `$binary` payload over 1 KB, spec §7.1; otherwise `None` and the UI loads it with `mongo_document_text`); `#[serde(rename_all = "snake_case")] enum FindOrigin { Collection, Editor }`; `DocPage { columns: Vec<String>, rows: Vec<DocRow>, has_more: bool }`; `DocResultView { result_id: ResultId, page: DocPage, total_buffered: u64, truncated: bool, elapsed_ms: u64, read_only_reason: Option<String> }` (`safety.read_only_blocked` on read-only connections, `mongo.view_read_only` for views, `edit.missing_key` when rows lack `_id`).
  - Commands:
    - `mongo_list_databases(conn_id) -> Vec<String>`, `mongo_list_collections(conn_id, db) -> Vec<CollectionInfo>`, `mongo_list_indexes(conn_id, target: DocTarget) -> Vec<IndexInfo>`
    - `mongo_find(conn_id, req: FindRequest, op_id: String, origin: FindOrigin) -> DocResultView`: `origin = Collection` (collection tab paging) passes `limit = Some(501)`, gets `has_more` from the 501st document (page size 500) and is never recorded in history; `origin = Editor` (query tab) streams into the buffer up to the 100,000-row cap and is recorded **(plan decision: server-side `skip`/`limit` pages for collections, buffered streaming only for editor queries)**.
    - `mongo_aggregate(conn_id, req: AggregateRequest, op_id: String, confirm_token: Option<String>) -> GatedOutcome<DocResultView>` (item kind from `classify_aggregate`; a `$out`/`$merge` pipeline is a confirmed write on Prod and blocked when read-only).
    - `mongo_explain(conn_id, target: ExplainTarget, verbosity: ExplainVerbosity) -> String` (pretty relaxed EJSON).
    - `mongo_count(conn_id, target: DocTarget, filter: String) -> u64`
    - `mongo_fetch_docs(result_id, offset: u64, limit: u32) -> DocPage`; `mongo_document_text(result_id, index: u64) -> String` (`render_document`, any size up to the 64 MB `run.cell_too_large` cap).
    - `mongo_check_json(conn_id, text: String, what: JsonInput) -> ()` (editor validation without running).
    - `mongo_cancel(op_id)` (canceller kept in an engine map keyed by `op_id`, never behind a connection lock). The UI generates `op_id` (UUID) before the call; the driver's `op_tag` is `"nc:" + op_id`.
    - `mongo_write(conn_id, target: DocTarget, op: DocWrite, confirm_token: Option<String>) -> GatedOutcome<DocWriteSummary>` (items: `[(op.preview(&target), op.kind(&target))]`, so the confirm dialog shows the mongosh-like preview) with `DocWriteSummary { result: DocWriteResult, warnings: Vec<IpcError> }` (`mongo.documents_missing` when fewer documents were deleted than asked).
    - `mongo_export(result_id, format: ExportFormat, path: String) -> ExportSummary`: JSON = array of canonical EJSON v2 documents (lossless, readable by `mongoimport --jsonArray`); CSV = RFC 4180 with UTF-8 BOM, columns = union of top-level keys over all buffered documents (`_id` first), nested values as relaxed JSON text **(plan decision: canonical keeps Int64/Decimal128 exact; CSV is for spreadsheets)**; same temp-file-then-rename as Phase 1; `export.result_truncated` warning at the cap.
  - History: `mongo_find` with `origin = Editor` and every `mongo_aggregate` recorded with `language: Mongo`, text `db.<coll>.find(<filter>, <projection>).sort(<sort>).skip(n).limit(n)` or `db.<coll>.aggregate(<pipeline>)`; `origin = Collection` is not recorded.

- [ ] **Step 1: Write failing tests** (`FakeDocs`): `mongo_find_first_page_and_has_more`; `mongo_find_flattens_id_first`; `mongo_large_document_row_has_no_inline_ejson` (70 KB doc → `ejson: None`; a small doc with a 2 KB `$binary` → `ejson: None`; `mongo_document_text` returns both whole); `mongo_aggregate_merge_on_prod_needs_confirmation`; `mongo_aggregate_merge_read_only_blocked`; `mongo_delete_always_confirms_and_warns_missing` (item `sql_preview` == `DocWrite::preview`); `mongo_write_read_only_blocked_nothing_sent`; `mongo_cancel_by_op_id_stops_slow_find`; `mongo_export_json_is_canonical_and_csv_union_columns`; `mongo_history_recorded_for_editor_queries_only` (`origin = Editor` recorded, `origin = Collection` not); `view_result_is_read_only`.
- [ ] **Step 2:** Run `cargo test -p nc-app mongo`. Expected: FAIL.
- [ ] **Step 3:** Implement; regenerate bindings with `cargo test -p nc-app -- --ignored export_bindings`.
- [ ] **Step 4:** Run `cargo test -p nc-app && pnpm -C ui typecheck`. Expected: PASS (the existing `capability_grants_only_core_dialog_and_app_commands` and `build_rs_lists_every_registered_command` included).
- [ ] **Step 5:** Commit: `git add src-tauri ui/src/ipc/bindings.ts && git commit -m "feat(app): mongo explorer, query, edit, index and export commands"`

---

## Milestone E: User interface

UI tests run with `pnpm -C ui exec vitest run <path>`; every task also runs `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint` before committing.

### Task 20: UI: connection form for Redis and Mongo

**Files:**
- Create: `ui/src/features/connections/{RedisOptions,MongoOptions}.tsx`
- Modify: `ui/src/features/connections/{ConnectionForm.tsx,formModel.ts,ConnectionForm.test.tsx}`, `ui/src/i18n/{en,vi}.json`

**Interfaces:**
- Consumes: `commands.parseConnectionUri`, `AppInfo.drivers` (`paradigm`, `default_port`).
- Produces:
  - `KINDS` lists Redis (6379) and MongoDB (27017) from `AppInfo.drivers`; new connections start with `TlsMode` `Prefer` (spec §8.2).
  - `RedisOptions`: database index (number), mode (standalone/cluster), key separator (default `:`); with SSH on and mode cluster → red inline error + the §8.3 warning text; cluster disables the db field and disables `VerifyCa` in the TLS select (reason text; Task 7 refuses cluster + `VerifyCa` with `config.tls_mode_unsupported`).
  - `MongoOptions`: endpoint switch "Host" (host/port) or "URI" (any `mongodb://` / `mongodb+srv://`, including a host list `h1:27017,h2:27017` used when SRV fails, spec §8.2); `authSource`, `replicaSet`, `directConnection`; enabling SSH sets `directConnection=true` and shows the §8.3 warning; TLS select hides `VerifyCa` for Mongo and disables `VerifyFull` with SSH (reason text); client certificate fields hidden for Mongo.
  - Pasting a `redis://`, `rediss://`, `mongodb://`, `mongodb+srv://` URI fills the form via `parseConnectionUri`; the password goes into the password field only (never into the stored URI).

- [ ] **Step 1: Write failing tests:** `formModel_defaults_per_kind` (ports 6379/27017, TLS Prefer); `ConnectionForm_redis_shows_db_mode_separator_and_cluster_ssh_warning`; `ConnectionForm_redis_cluster_disables_verify_ca`; `ConnectionForm_mongo_ssh_sets_direct_connection_and_warns`; `ConnectionForm_mongo_hides_verify_ca_and_client_cert`; `ConnectionForm_paste_rediss_uri_fills_tls_db_and_password`; `ConnectionForm_paste_srv_uri_switches_to_uri_mode`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/connections`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src/features/connections ui/src/i18n && git commit -m "feat(ui): redis and mongo connection settings"`

### Task 21: UI: explorer trees, tab kinds, autosave, gated confirmations

**Files:**
- Create: `ui/src/features/explorer/{RedisTree,MongoTree}.tsx`, `ui/src/features/safety/useGatedCall.ts`, `ui/src/features/redis/queries.ts`, `ui/src/features/mongo/{queries,mongoTabState}.ts`, `ui/src/features/redis/RedisTab.tsx` (shell with sub-tabs Keys / Console / Server), `ui/src/features/mongo/{MongoCollectionTab,MongoQueryTab}.tsx` (shells)
- Modify: `ui/src/features/connections/ConnectionTree.tsx`, `ui/src/app/{tabsStore.ts,TabsHost.tsx,tabActions.ts}`, `ui/src/features/sql-editor/{autosave.ts,useAutosaveTabs.ts}`, `ui/src/features/safety/ConfirmDialog.tsx`, `ui/src/i18n/{en,vi}.json`
- Test: matching `*.test.ts(x)` files

**Interfaces:**
- Consumes: `DriverInfoView.paradigm` (Task 16); `EditorTabKind` `"mongo_query"` / `"mongo_collection"` (Task 4); `GatedOutcome`, `ConfirmItem` (Task 17); `redis_overview` (Task 18); `mongo_list_databases`/`mongo_list_collections`/`mongo_list_indexes` (Task 19); `confirmReasonText` with the flush/delete reasons (Task 1); `DocTarget` binding.
- Produces:
  - `mongoTabState.ts`: `MongoTabState { mode: "find" | "aggregate", target: DocTarget, filter: string, projection: string, sort: string, skip: number, limit: number | null, pipeline: string }`; `serializeTabState(s): string` / `parseTabState(text: string, fallback: DocTarget): MongoTabState` (unknown or broken JSON → defaults, never throws).
  - `TabKind = "sql" | "table" | "ddl" | "redis" | "mongo_collection" | "mongo_query"`; `Tab` gains `redisDb?: number`, `target?: DocTarget`, `mongoState?: MongoTabState`; `existing()` reuses an open `redis` tab per (connection, db) and `mongo_collection` per (connection, target).
  - `ConnectionTree` renders `ObjectTree` / `RedisTree` / `MongoTree` by the driver's `paradigm`.
  - `RedisTree`: databases `db<n> (<keys>)` from `redis_overview` (cluster: one node "db0 (cluster)"); activating opens the `redis` tab.
  - `MongoTree`: databases → collections/views/time-series (icon per `CollectionKind`) → "Indexes (n)" → index names; activating a collection opens `mongo_collection`; context menu "New query" opens `mongo_query` (find mode) on that collection.
  - `autosave.ts` (`toEditorTabs` / `fromEditorTab`, used by `useAutosaveTabs`) saves and restores `sql`, `mongo_query` and `mongo_collection` tabs: Mongo tabs as `EditorTab.kind = "mongo_query" | "mongo_collection"`, `content = serializeTabState(tab.mongoState)`, `database = target.database`, restored with `parseTabState` **(ruling: spec §2 forbids losing a query being written, so the collection tab's QueryBar state (filter/projection/sort/skip/limit) is persisted with the tab too; the Redis console's unsent line is not autosaved, sent lines are kept by history)**. `redis` tabs are not persisted.
  - `useGatedCall<T>(run: (token: string | null) => Promise<GatedOutcome<T>>, connection: ConnectionView) => (opts?) => Promise<T | null>`: `NeedsConfirmation` opens `ConfirmDialog` (items show `sql_preview` and `type_name`) and re-runs with the token; `Blocked` shows `errors.<code>`.

- [ ] **Step 1: Write failing tests:** `ConnectionTree_picks_tree_by_paradigm`; `RedisTree_lists_databases_with_key_counts_and_opens_tab`; `MongoTree_lists_collections_views_indexes`; `tabsStore_reuses_redis_and_collection_tabs`; `mongoTabState_serializes_for_autosave_and_tolerates_garbage`; `autosave_persists_and_restores_mongo_query_and_collection_tabs`; `useGatedCall_confirms_then_reruns_with_token`; `useGatedCall_blocked_shows_error`; `useGatedCall_flushall_prod_asks_to_type_connection_name`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/explorer src/features/connections src/features/mongo src/app src/features/safety src/features/sql-editor`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): redis and mongo explorer, tab kinds and confirmations"`

### Task 22: UI: Redis key browser

**Files:**
- Create: `ui/src/features/redis/{KeyBrowser,KeyHeader,NewKeyDialog}.tsx`, `ui/src/features/redis/{keyTree,bytes}.ts`
- Modify: `ui/src/features/redis/RedisTab.tsx`, `ui/package.json` (`@tanstack/react-virtual`), `ui/src/i18n/{en,vi}.json`
- Test: `keyTree.test.ts`, `bytes.test.ts`, `KeyBrowser.test.tsx`, `KeyHeader.test.tsx`, `NewKeyDialog.test.tsx`

**Interfaces:**
- Consumes: `redis_scan`, `redis_key_info`, `redis_apply` (through `useGatedCall`).
- Produces:
  - `bytes.ts`: `bytesToDisplay(b: IpcBytes): string` (UTF-8 as is; base64 shown as redis-cli escapes `"\xff\x00k"`), `displayToBytes(text: string, mode: "text" | "escaped"): IpcBytes`, `sameBytes(a, b): boolean`.
  - `keyTree.ts`: `buildKeyTree(keys: KeyEntry[], sep: string): KeyNode` (folders by separator with key counts; non-UTF-8 keys stay unsplit leaves at the root level); `visibleRows(root: KeyNode, expanded: Set<string>): TreeRow[]` for the virtual list.
  - `KeyBrowser`: pattern input (glob, default `*`), type filter, "Load more" continuing the scan cursor (dedupes by key bytes), total from `KvOverview`, loaded count, windowed list via `@tanstack/react-virtual` **(plan decision: one small dependency for long lists, same family as TanStack Query, instead of a hand-written windowing component)**; never loads more than one scan page per click.
  - `KeyHeader` (selected key): type, length, encoding, memory, TTL with "Set TTL" (seconds) / "Remove TTL", Rename (→ `Rename`, shows `redis.key_exists`), Delete (→ `Delete`, gated confirmation), Refresh.
  - `NewKeyDialog`: key name (text or escaped bytes), type, initial value(s) per type, optional TTL → `KvOp::Create`.

- [ ] **Step 1: Write failing tests:** `keyTree_groups_by_separator_with_counts`; `keyTree_custom_separator`; `keyTree_keeps_non_utf8_keys_as_leaves`; `bytes_roundtrip_escaped_and_text`; `KeyBrowser_load_more_continues_cursor_and_dedupes`; `KeyBrowser_never_requests_without_user_action` (one `redis_scan` per click); `KeyHeader_ttl_rename_delete_call_apply`; `NewKeyDialog_builds_create_op_per_type`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/redis`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/package.json ui/pnpm-lock.yaml ui/src && git commit -m "feat(ui): redis key browser with scan tree and key actions"`

### Task 23: UI: Redis value viewers and editors

**Files:**
- Create: `ui/src/features/redis/ValueEditor.tsx`, `ui/src/features/redis/viewers/{StringViewer,HashViewer,ListViewer,SetViewer,ZSetViewer,StreamViewer,HexView}.tsx`
- Modify: `ui/src/features/redis/RedisTab.tsx` (Keys sub-tab mounts `ValueEditor` beside `KeyBrowser`/`KeyHeader` for the selected key), `ui/package.json` (`@codemirror/lang-json`), `ui/src/i18n/{en,vi}.json`
- Test: `viewers/*.test.tsx`, `RedisTab.test.tsx`

**Interfaces:**
- Consumes: `redis_read_value`, `redis_apply`, `KeyInfo`, `ValuePage`, `KvItem` (Task 18 bindings), `useGatedCall` (Task 21), `bytes.ts`, `KeyBrowser` selection, `KeyHeader`, `@tanstack/react-virtual` (Task 22).
- Produces: `ValueEditor` picks the viewer from `KeyInfo.key_type` (`Other` types → read-only notice); `RedisTab` shows it for the key selected in `KeyBrowser`.
  - `StringViewer`: modes Text / JSON (CodeMirror JSON, pretty-print, invalid JSON shown but savable as text) / Hex (`HexView`: offset, 16 bytes per row, ASCII column, virtualized); a preview (`bytes.len < len`: text values over 64 KiB, binary values over 1 KiB, spec §7.1) disables editing until "Load full value" (`String { full: true }`, `run.cell_too_large` over 64 MiB); Save → `SetString { keep_ttl: true }`.
  - `HashViewer`, `SetViewer`: `HSCAN`/`SSCAN` pages of 100 with a field/member filter, "Load more"; add, edit (hash value; set member via `SetReplace`), delete; truncated items read-only with "Load full" (`HashField`).
  - `ListViewer`: index window of 100, jump to index; edit (`ListSet` with the shown value as `expected`), push head/tail, remove (`ListRemoveAt`); `redis.list_changed` → reload prompt.
  - `ZSetViewer`: rank window of 100, ascending/descending; score as string input (accepts `inf`, `-inf`); add, edit score (`ZAdd`), rename member (`ZReplace`), remove.
  - `StreamViewer`: newest-first pages of 50, entry fields table, add entry (`*` or explicit id), delete entries; consumer groups read-only.

- [ ] **Step 1: Write failing tests:** `StringViewer_switches_text_json_hex_and_disables_edit_when_truncated`; `HexView_renders_offsets_and_ascii`; `HashViewer_pages_and_edits_field`; `SetViewer_replaces_member`; `ListViewer_sends_expected_value_with_index`; `ZSetViewer_edits_score_as_string`; `StreamViewer_adds_and_deletes_entries`; `StringViewer_binary_preview_over_1k_needs_load_full`; `RedisTab_selecting_key_shows_its_viewer`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/redis`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/package.json ui/pnpm-lock.yaml ui/src && git commit -m "feat(ui): redis value viewers and editors per type"`

### Task 24: UI: Redis console and server panel

**Files:**
- Create: `ui/src/features/redis/{Console,ServerPanel}.tsx`, `ui/src/features/redis/consoleModel.ts`
- Modify: `ui/src/features/redis/RedisTab.tsx`, `ui/src/i18n/{en,vi}.json`
- Test: `consoleModel.test.ts`, `Console.test.tsx`, `ServerPanel.test.tsx`

**Interfaces:**
- Consumes: `redis_open_console`, `redis_console_run` (`ConsoleReply`), `redis_console_stop`, `redis_close_console`, `redis_server_info`, `redis_client_list`, `redis_slowlog`, `redis_overview` (Task 18); `search_history` (`language: "redis"`, Task 4); `useGatedCall` (Task 21); `RedisTab` shell (Task 21).
- Produces:
  - `consoleModel.ts`: `ConsoleModel` (entries of `{ line, reply | error, db, elapsedMs }`, at most 1,000 kept), `recall(direction: "up" | "down")` over this session's lines then profile history (200 newest).
  - `Console`: prompt `db<n>>` (`MULTI` shown as `db<n>(TX)>`), Enter runs, ⇧Enter new line is not supported (one command per run), ↑/↓ recall, Stop button while running, Clear; replies rendered as a tree (`KvReply`; `Omitted` as "… N more"); `redis.parse_error` underlines the column; Prod border/env colour from `envStyles`; every line goes through `useGatedCall`: FLUSHDB/FLUSHALL always confirm (Prod FLUSHALL asks to type the connection name), `DEL`/`UNLINK` are ordinary writes (confirmed only on Prod, unlike the key browser's Delete); after Stop, the next run's `session.reopened_transaction_lost` warning (only when the console was in `MULTI`) is shown above the reply.
  - `ServerPanel`: INFO sections (collapsible, filter), client list table, slowlog table (count 128) with refresh; cluster → node picker from `KvOverview.nodes`.

- [ ] **Step 1: Write failing tests:** `consoleModel_history_recall_up_down`; `Console_runs_line_and_renders_reply_tree`; `Console_flushall_on_prod_requires_typing_connection_name`; `Console_blocked_shows_read_only_message`; `Console_stop_in_multi_then_next_run_shows_reopen_warning` (stop while the prompt is `db0(TX)>` → warning shown; stop outside `MULTI` → no warning); `ServerPanel_renders_info_sections_clients_slowlog`; `ServerPanel_cluster_node_picker`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/redis`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): redis console with history and server panel"`

### Task 25: UI: Mongo collection tab (grid, JSON tree, query bar, document edits, export)

**Files:**
- Create: `ui/src/features/mongo/{QueryBar,DocResultView,DocGrid,JsonTree,DocumentDialog}.tsx`, `ui/src/features/mongo/ejsonDisplay.ts`
- Modify: `ui/src/features/mongo/MongoCollectionTab.tsx`, `ui/src/app/tabsStore.ts` (update `mongoState` of a tab), `ui/src/i18n/{en,vi}.json`
- Test: `ejsonDisplay.test.ts` (reads `../../../../crates/nc-driver-mongo/tests/fixtures/shell_syntax.json`), `DocGrid.test.tsx`, `JsonTree.test.tsx`, `QueryBar.test.tsx`, `DocumentDialog.test.tsx`, `MongoCollectionTab.test.tsx`

**Interfaces:**
- Consumes: `mongo_find` (with `origin: "collection"`), `mongo_count`, `mongo_fetch_docs`, `mongo_document_text`, `mongo_check_json`, `mongo_write`, `mongo_export`, `mongo_cancel`, `DocRow`/`DocPage`/`DocResultView` (Task 19); `release_result` (Phase 1, accepts connection-owned results since Task 17); `useGatedCall`, `MongoTabState`, `Tab.mongoState`, `mongo_collection` autosave (Task 21); `@codemirror/lang-json` (Task 23); Glide grid from Phase 1.
- Produces:
  - `ejsonDisplay.ts`: `ejsonToShell(v: unknown, pretty: boolean): string` producing exactly the Rust `format` text for every fixture pair (fixtures use `pretty = false`; values without a constructor form, e.g. NaN/±Infinity, Symbol, Code, Undefined, DBPointer, print as canonical EJSON objects such as `{$numberDouble: "NaN"}`; `-0.0` prints as `-0.0`); `ejsonTypeLabel(v): string` (`ObjectId`, `Int64`, `Decimal128`, `Date`, `Binary`, …).
  - `QueryBar`: filter, projection, sort (single-line CodeMirror JSON with shell constructors), skip, limit (default page 500), Run (⌘↵), Cancel (`mongo_cancel` with the request's `op_id`), "Count" button (`mongo_count`); invalid JSON → `mongo.json_invalid` at line/column via `mongo_check_json`. Its state (filter/projection/sort/skip/limit) is written to the tab's `mongoState` on change, so Task 21's autosave persists it and a restored collection tab shows the same query.
  - `DocResultView` (shared with Task 26): view switch Table / JSON; pager (prev/next pages via skip, or `mongo_fetch_docs` for editor results); `read_only_reason` banner; export menu (JSON/CSV → save dialog → `mongo_export`).
  - `MongoCollectionTab`: each page is `mongo_find(…, origin: "collection")`; before showing a new page (paging, re-run) and on tab close it calls `release_result` for the previous page's `result_id`, so connection-owned results do not pile up.
  - `DocGrid`: Glide grid of `DocPage` (`_id` first, missing cells blank-italic, nested as `{…}`/`[n]`), scalar cell edit → `SetFields` with `ejsonToShell` of the new value; when the column key contains `.` or starts with `$`, the edit is a `ReplaceById` of the whole document (from `ejson`, or `mongo_document_text` when `ejson` is null) with that top-level key replaced, never a dotted `SetFields` path.
  - `JsonTree`: one node per document, lazy expansion, type labels; a row with `ejson: null` loads `mongo_document_text` on expand.
  - `DocumentDialog`: Edit (text from `mongo_document_text`, CodeMirror JSON), Insert (one document or an array), Delete (selected rows → `DeleteByIds`). Non-dangerous writes (`ReplaceById`, `SetFields`, `Insert`) show the operation preview (`db.<coll>.replaceOne(…)` / `updateOne(…)` / `insertMany(…)` built with `ejsonToShell`), then `useGatedCall` (Prod confirms). Dangerous writes (`DeleteByIds`) skip the UI preview and show only the safety gate's `ConfirmDialog`, whose item text is `DocWrite::preview` (always confirms) **(ruling: one confirmation dialog per dangerous op)**; `edit.affected_rows_mismatch` / `mongo.id_changed` shown with reload.

- [ ] **Step 1: Write failing tests:** `ejsonDisplay_matches_rust_fixture`; `DocGrid_flattens_columns_id_first_missing_vs_null`; `DocGrid_edit_dotted_or_dollar_key_uses_replace_by_id`; `JsonTree_expands_lazily_and_shows_types`; `QueryBar_runs_with_filter_projection_sort_skip_limit`; `QueryBar_shows_json_error_position`; `QueryBar_state_saved_in_tab_state`; `DocumentDialog_edit_previews_and_confirms`; `delete_documents_shows_only_gate_dialog` (one dialog, text == the gate item's `sql_preview`); `MongoCollectionTab_releases_previous_page_result`; `MongoCollectionTab_read_only_view_disables_edit`; `export_menu_calls_mongo_export`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/mongo`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): mongo collection tab with grid, json tree, edits and export"`

### Task 26: UI: Mongo find/aggregate editor, explain, index manager

**Files:**
- Create: `ui/src/features/mongo/{ExplainView,IndexManager}.tsx`
- Modify: `ui/src/features/mongo/{MongoQueryTab,MongoCollectionTab}.tsx`, `ui/src/features/explorer/MongoTree.tsx`, `ui/src/i18n/{en,vi}.json`
- Test: `MongoQueryTab.test.tsx`, `ExplainView.test.tsx`, `IndexManager.test.tsx`

**Interfaces:**
- Consumes: `mongo_find` (with `origin: "editor"`), `mongo_aggregate`, `mongo_explain`, `mongo_cancel`, `mongo_list_indexes`, `mongo_write` (`CreateIndex`/`DropIndex`) (Task 19), `DocResultView`, `QueryBar` fields (Task 25), `MongoTabState`, `useGatedCall` (Task 21).
- Produces:
  - `MongoQueryTab`: database/collection pickers, mode switch; find = the Task 25 fields, run as `mongo_find(…, origin: "editor")` (recorded in history); aggregate = multi-line CodeMirror JSON pipeline (snippets for common stages, `$out`/`$merge` run through `useGatedCall`); Run (⌘↵) streams into `DocResultView` (buffer cap → truncated banner); Cancel; Explain button (verbosity select) opens `ExplainView`; autosaved every 3 s by Task 21's hook.
  - `ExplainView`: winning plan stage tree (stage, index name, `nReturned`, `executionTimeMillis` when `executionStats`), raw JSON toggle.
  - `IndexManager` (collection tab sub-view and index node action): index list; create (keys JSON, name, unique, sparse, TTL seconds) → `CreateIndex` (gated: `Ddl` confirms on Prod); drop → `DropIndex` (Dangerous: no extra UI preview, only the safety gate's `ConfirmDialog` with the `DocWrite::preview` text, always confirms; `_id_` drop button absent).

- [ ] **Step 1: Write failing tests:** `MongoQueryTab_find_and_aggregate_modes_run` (find sends `origin: "editor"`); `MongoQueryTab_cancel_calls_mongo_cancel_with_op_id`; `MongoQueryTab_merge_pipeline_goes_through_confirmation`; `ExplainView_shows_winning_plan`; `IndexManager_create_and_drop_with_confirm` (drop shows exactly one dialog, the gate's).
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/mongo`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): mongo find and aggregate editor, explain and index manager"`

---

## Milestone F: Release

### Task 27: E2E, CI, documentation and Phase 2 acceptance checklist

**Files:**
- Create: `ui/e2e/{redis.e2e.ts,mongo.e2e.ts}`, `docs/acceptance/phase-2.md`
- Modify: `.github/workflows/ci.yml`, `ui/e2e/env.ts`, `README.md`, `README.vi.md`, `docs/INSTALL.md`

**Interfaces:**
- Consumes: the whole app.
- Produces:
  - CI: the `integration` job builds `nc-test-redis-cluster` and runs `cargo test --workspace --features integration` (both new crates forward the feature); the `e2e` job installs Redis 7 (`shogo82148/actions-setup-redis@v1`) and MongoDB 7.0 (`ankane/setup-mongodb@v1`) on ubuntu and windows **(plan decision: same per-OS service actions as Phase 1's MySQL/Postgres; if one action has no Windows build, that spec runs on ubuntu only and Windows is covered by the checklist)**.
  - `redis.e2e.ts`: create a Redis connection → open db0 → create a hash key → edit a field → verify with console `HGET`; a Prod read-only Redis connection → console `SET k v` shows the read-only block.
  - `mongo.e2e.ts`: create a Mongo connection → insert a document in a collection tab → run an aggregate in a query tab → edit the document → re-run find shows the change.
  - `ui/e2e/env.ts`: `export const REDIS = db("Redis", "NC_E2E_REDIS_URI", "redis://127.0.0.1:6379/0")` and `export const MONGO = db("MongoDB", "NC_E2E_MONGO_URI", "mongodb://127.0.0.1:27017/nc_e2e")`, through the existing `db()` helper (same `NC_E2E_*_URI` convention as MySQL/Postgres); the header comment lists both.
  - `README.md` / `README.vi.md`: "Features (Phase 2)" section, usage guides "Redis" (browser, viewers, console, safety; states that deleting a key in the browser always asks for confirmation while console `DEL`/`UNLINK` are ordinary writes confirmed only on Prod) and "MongoDB" (connections incl. SRV fallback, collection tab, editors, indexes, export), roadmap updated.
  - `docs/INSTALL.md`: a "MongoDB `mongodb+srv://` qua mạng zero trust" troubleshooting section (symptom `mongo.srv_lookup_failed`, fix: URI mode with the host list and `tls=true`, `replicaSet`).
  - `docs/acceptance/phase-2.md` (macOS/Windows/Linux columns, ✓/✗ per cell), following spec §15 Phase 2 "Nghiệm thu": browse a Redis with 1 million keys without blocking the server (`redis-cli --latency` stays flat while browsing; `SLOWLOG GET` has no SCAN entry); edit a hash and a zset; run an aggregate on Mongo, edit a document and verify it by query; plus: Redis TLS + ACL user, Redis through SSH, Redis Cluster direct, Mongo `mongodb+srv://` through the team's zero-trust network (or the host-list fallback), Mongo replica set through SSH with `directConnection`, read-only Prod blocks a Redis `SET` and a Mongo `$merge`, FLUSHALL on Prod asks for the connection name, grep of app data dir and logs finds no Redis/Mongo test password.

- [ ] **Step 1:** Write both E2E specs importing `REDIS` / `MONGO` from `env.ts`; run `pnpm -C ui e2e` on Linux with local Redis/Mongo. Expected: FAIL (`REDIS`/`MONGO` are not exported yet; `NC_E2E_REDIS_URI` / `NC_E2E_MONGO_URI` not read).
- [ ] **Step 2:** Wire `env.ts` and the CI services.
- [ ] **Step 3:** Run `pnpm -C ui e2e`. Expected: PASS. Push the branch and check the `integration` and `e2e` jobs are green on ubuntu and windows.
- [ ] **Step 4:** Write the docs and the checklist; run the checklist on one machine per OS before tagging `v0.2.0`.
- [ ] **Step 5:** Commit: `git add ui/e2e .github/workflows/ci.yml README.md README.vi.md docs && git commit -m "chore: phase 2 e2e, ci services, docs and acceptance checklist"`

---

## Spec → task map

| Spec | Task |
|---|---|
| §2 goals/anti-goals (no plaintext secrets, no unconfirmed prod writes, no lost queries incl. collection-tab query state) | 3, 4, 16, 17, 21, 25 |
| §5 architecture: driver crates, core traits (incl. Redis classifier in `nc-core::kv`), nc-app adapter only | 1, 6–15, 16 |
| §6.1 `KeyValueConnection` / `DocumentConnection`; §6.3 redis-rs, mongodb, versions (Redis 6.0 command set) | 1, 7, 8, 13 |
| §7.1 values over IPC (Bytes > 1 KB / Text > 64 KB previews, big integers, binary) | 1, 8, 10, 19, 23 |
| §8.1–8.2 options (db index, authSource, replicaSet, directConnection), URIs incl. `rediss://`, `mongodb+srv://`, TLS, OS resolver, SRV caveat | 3, 7, 13, 16, 20 |
| §8.3 SSH: Mongo single node `directConnection`, Redis Cluster not via SSH, UI warnings | 7, 13, 16, 20 |
| §8.4 test connection, cancel (Mongo `killOp`, Redis none / bounded SCAN), lost console | 8, 10, 14, 16, 18, 19 |
| §10 read-only (Redis write table, Mongo writes + `$out`/`$merge` at driver), FLUSHDB/FLUSHALL confirm, Prod confirm/type name, console `DEL`/`UNLINK` vs browser Delete | 1, 6, 9, 10, 12, 15, 17, 18, 19, 21, 24, 25, 26, 27 |
| §11 URI passwords to SecretStore, history redaction (AUTH, CONFIG SET requirepass…), export bundle | 3, 4, 16, 18 |
| §13 i18n | 1 (error codes), 20–26 |
| §14 frontend: Redis browser tab, Mongo collection tab | 21–26 |
| §15 Phase 2 Redis bullets | 6–10, 18, 20–24 |
| §15 Phase 2 MongoDB bullets (incl. no mongosh shell) | 11–15, 19, 20, 21, 25, 26 |
| §15 Phase 2 acceptance | 8, 9, 14, 15 (tests), 27 (checklist) |
| §16 tests: testcontainers Redis 7 / Mongo 7, fakes, Vitest, E2E | 1, 5, every task, 27 |
| §17 three-platform builds | Global Constraints, 27 |
| §19 no mongosh | 11 (structured JSON only) |
