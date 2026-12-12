# Navichicken Phase 1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ra bản Navichicken đầu tiên dùng được hằng ngày cho MySQL và PostgreSQL (kể cả RDS): profile mã hoá, quản lý kết nối (TCP, socket, URI, TLS, SSH tunnel), explorer, SQL editor, grid kết quả có sửa dữ liệu, cơ chế an toàn cho production, lịch sử/query đã lưu, export/import profile. Chạy trên macOS, Windows và Linux.

**Architecture:** Cargo workspace gồm các crate lõi không phụ thuộc UI (`nc-core`, `nc-secrets`, `nc-profile`, `nc-tunnel`), mỗi datasource là một driver crate cắm vào qua trait, và `src-tauri` (crate `nc-app`) là adapter duy nhất chạm vào Tauri. Frontend React gọi xuống Rust qua binding có kiểu do `tauri-specta` sinh ra. Logic thuần (tách câu lệnh, phân loại, quyết định an toàn, sinh câu sửa dữ liệu, bộ đệm kết quả) nằm trong `nc-core` và được unit test không cần DB.

**Tech Stack:** Rust (edition 2024, stable mới nhất), tokio, Tauri 2, `tauri-specta` 2 + `specta-typescript`, `mysql_async` (rustls), `tokio-postgres` + `tokio-postgres-rustls`, `rustls`, `russh` + `russh-keys`, `rusqlite` (feature `bundled-sqlcipher-vendored-openssl`) + `rusqlite_migration`, `keyring` 3, `age`, `secrecy`, `zeroize`, `tracing`, `testcontainers` + `testcontainers-modules`, `insta`, `proptest`. Frontend: React 18 + TypeScript strict + Vite, pnpm, Tailwind + shadcn/ui, CodeMirror 6 (`@codemirror/lang-sql`), `@glideapps/glide-data-grid`, `sql-formatter`, Zustand, TanStack Query, i18next + react-i18next, `react-resizable-panels`, Vitest + Testing Library, WebdriverIO + `tauri-driver`.

**Spec:** `docs/superpowers/specs/2026-12-12-navichicken-design.md`. Người thực hiện phải đọc spec trước; plan này dẫn chiếu số mục của spec bằng dạng "spec §N".

## Global Constraints

- Nền tảng: macOS (arm64 + x64, `.dmg` universal), Windows (`.msi`), Linux (`.AppImage` + `.deb`). CI chạy build + unit test + lint trên cả ba.
- Phiên bản server phải chạy được: MySQL 5.7 / 8.0 / 8.4; PostgreSQL 12–17. MariaDB 10.6+ ở mức best-effort.
- Mật khẩu, private key và passphrase không bao giờ xuất hiện dạng plaintext trong file cấu hình, log, file export, bộ nhớ frontend hay thông báo lỗi. Frontend chỉ nhận `has_secret: bool`.
- Không có cách export profile nào mà không mã hoá. Passphrase export tối thiểu **12 ký tự** (đếm theo ký tự, không theo byte).
- Lỗi đi qua IPC luôn có dạng `{ code, params, detail }`. Backend không trả câu chữ hiển thị; `code` dạng `nhom.ten_loi` (ví dụ `ssh.host_key_mismatch`).
- Giá trị mặc định: connect timeout **10 s**; SSH keepalive **30 s**; bộ đệm kết quả tối đa **100.000 dòng hoặc 256 MB**; trang đầu **500 dòng**; tự lưu tab editor mỗi **3 s**; pool metadata tối đa **2** kết nối cho mỗi kết nối SQL.
- Qua IPC: `Bytes` > **1 KB** chỉ gửi preview kèm độ dài; số nguyên vượt **±(2^53 − 1)** và mọi `Decimal` gửi dạng string. `Text` > **64 KB** cũng chỉ gửi preview (xem Review Focus).
- Câu lệnh không phân loại được thì coi là **ghi**.
- SSH tunnel chỉ listen ở `127.0.0.1`, cổng ngẫu nhiên.
- Phân giải tên miền dùng resolver của hệ điều hành (driver mặc định đã làm vậy); không thêm DNS resolver riêng.
- i18n gồm `vi` và `en`. JSX không chứa chuỗi hiển thị viết cứng; hai file key phải có cùng tập key.
- Không telemetry. Release tắt devtools; CSP không cho remote script và không cho `eval`.
- Coverage của `nc-core`, `nc-secrets`, `nc-profile` ≥ **80%** line (`cargo llvm-cov`). `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`, `tsc --noEmit`, ESLint phải sạch.
- Offset con trỏ/vùng chọn đi qua IPC tính bằng **UTF-16 code unit** (đơn vị của JavaScript); Rust tự chuyển sang byte offset.

## Review Focus

1. **Ký tự Unicode trước con trỏ** (ví dụ comment tiếng Việt, emoji): "chạy câu tại con trỏ" phải chọn đúng câu. Offset từ CodeMirror là UTF-16, còn Rust dùng byte. Test được đặt ở Task 5 (`statement_at_utf16_with_vietnamese_and_emoji`).
2. **Kiểu dữ liệu lạ** (MySQL `BIT`, `GEOMETRY`, `SET`, `YEAR`; PG `interval`, `money`, `inet`, array, enum, `tsvector`): không được crash hay mất dữ liệu; kiểu chưa hỗ trợ thì hiển thị dạng text qua `Value::Other`. Test ở Task 14 (`mysql_exotic_types_roundtrip`) và Task 16 (`pg_exotic_types_roundtrip`).
3. **Ô dữ liệu rất lớn** (TEXT/JSON 10 MB, BLOB 50 MB): grid không được treo. Chỉ gửi preview, xem đầy đủ qua `fetch_cell`. Test ở Task 3 (`ipc_text_over_64k_is_preview`) và Task 23 (`fetch_cell_returns_full_value`).
4. **Tên bảng/cột đặc biệt** (từ khoá như `order`, có dấu gạch ngang, chữ có dấu, chứa dấu nháy): `quote_ident`, câu SELECT phân trang và câu sửa dữ liệu phải đúng. Test ở Task 7 (`plan_edits_quotes_weird_identifiers`) và Task 15/17 (`quote_ident_*`).
5. **Mất kết nối giữa chừng** (mạng zero trust chập chờn, laptop ngủ): session của tab báo `session.connection_lost`, không tự chạy lại câu lệnh, còn pool metadata tự kết nối lại. Test ở Task 20 (`lost_session_reports_and_does_not_rerun`).

---

## Cấu trúc file

```
navichicken/
├── Cargo.toml                         # [workspace], lints chung, profile release
├── rust-toolchain.toml                # channel = "stable"
├── deny.toml                          # cargo-deny: license + advisories
├── .github/workflows/ci.yml           # ma trận 3 OS
├── .github/workflows/release.yml      # đóng gói + ký macOS bằng chứng chỉ tự tạo
├── scripts/
│   ├── build-test-images.sh           # build image sshd cho integration test
│   └── update-rds-ca.sh               # tải lại CA bundle của RDS
├── crates/
│   ├── nc-core/src/
│   │   ├── lib.rs
│   │   ├── error.rs                   # NcError, NcResult, codes
│   │   ├── ids.rs                     # ProfileId, ConnectionId, GroupId, SessionId, ResultId
│   │   ├── config.rs                  # ConnectionConfig + các kiểu con, parse URI
│   │   ├── secret.rs                  # SecretKind, SecretKey, ResolvedSecrets
│   │   ├── value.rs                   # Value, IpcValue
│   │   ├── driver.rs                  # Driver, Connection, SqlConnection, SqlSession, SqlDialect, SchemaIntrospector
│   │   ├── schema.rs                  # ObjectRef, ObjectKind, ObjectScope, ColumnInfo, TableKeys, CompletionTable
│   │   ├── exec.rs                    # ExecEvent, ExecSink, ExecOptions, ExecSummary, QueryCanceller
│   │   ├── registry.rs                # DriverRegistry
│   │   ├── result_buffer.rs           # ResultBuffer (giới hạn dòng/byte, phân trang)
│   │   ├── sql/{mod,lexer,split,classify,offset}.rs
│   │   ├── safety.rs                  # evaluate() -> SafetyDecision
│   │   ├── data_edit.rs               # RowEdit, plan_edits
│   │   ├── paging.rs                  # PageRequest, ColumnFilter, build_paged_select
│   │   ├── redact.rs                  # redact_sql, redact_uri, RedactingWriter
│   │   └── tls.rs                     # TlsMaterial::load
│   ├── nc-secrets/src/{lib,vault,os_vault,passphrase_vault,memory}.rs
│   ├── nc-profile/src/
│   │   ├── lib.rs, paths.rs, settings.rs, manager.rs, db.rs, migrations.rs
│   │   ├── repo/{connections,groups,secrets,known_hosts,saved_queries,history,tabs,settings}.rs
│   │   └── transfer/{mod,bundle,export,import}.rs
│   ├── nc-tunnel/src/{lib,known_hosts,auth,tunnel}.rs
│   ├── nc-driver-mysql/src/{lib,connect,session,values,introspect,dialect}.rs
│   ├── nc-driver-postgres/src/{lib,connect,tls,session,values,introspect,dialect}.rs
│   └── nc-testkit/
│       ├── src/{lib,fake_driver,containers}.rs
│       └── docker/sshd/{Dockerfile,sshd_config,host_key_a,host_key_a.pub,host_key_b,host_key_b.pub,client_key,client_key.pub}
├── src-tauri/
│   ├── Cargo.toml, tauri.conf.json, capabilities/default.json, build.rs
│   ├── resources/rds-ca-bundle.pem
│   └── src/
│       ├── main.rs, lib.rs, state.rs, logging.rs, bindings.rs
│       ├── ipc/{mod,error,types}.rs
│       ├── engine/{mod,sessions,host_keys,run,data}.rs   # không phụ thuộc kiểu Tauri → test bằng FakeDriver
│       └── commands/{mod,profile,connections,session,explorer,query,data,export,saved,history,tabs,transfer}.rs
├── ui/
│   ├── package.json, vite.config.ts, tsconfig.json, eslint.config.js, wdio.conf.ts
│   ├── scripts/check-i18n.ts
│   ├── e2e/{profile.e2e.ts,query.e2e.ts}
│   └── src/
│       ├── main.tsx
│       ├── app/{AppShell,TabsHost,StatusBar,tabsStore}.tsx|ts
│       ├── ipc/{bindings.ts (sinh tự động),client.ts}
│       ├── i18n/{index.ts,vi.json,en.json}
│       ├── components/ui/*            # shadcn
│       └── features/
│           ├── profile/{ProfileSwitcher,ProfileDialogs,UnlockDialog}.tsx
│           ├── connections/{ConnectionTree,ConnectionForm,TestConnectionPanel,HostKeyDialog,connectionsStore}.tsx|ts
│           ├── explorer/{ObjectTree,DdlViewer}.tsx
│           ├── sql-editor/{SqlEditorTab,completion,useAutosaveTabs}.tsx|ts
│           ├── grid/{ResultGrid,cellContent,exportMenu}.tsx|ts
│           ├── table-data/{TableDataTab,editState,FilterBar}.tsx|ts
│           ├── safety/{ConfirmDialog,envStyles}.tsx|ts
│           ├── saved-queries/SavedQueriesPanel.tsx
│           ├── history/HistoryPanel.tsx
│           └── profile-transfer/{ExportDialog,ImportDialog}.tsx
└── docs/
    ├── INSTALL.md                     # cài đặt app chưa ký trên macOS/Windows/Linux
    └── acceptance/phase-1.md          # checklist nghiệm thu thủ công
```

---

## Milestone A: Lõi Rust (không cần DB thật, không cần UI)

### Task 1: Khởi tạo workspace, CI và quy ước lint

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `deny.toml`, `.gitignore`, `.github/workflows/ci.yml`, `crates/*/Cargo.toml`, `crates/*/src/lib.rs` (cho `nc-core`, `nc-secrets`, `nc-profile`, `nc-tunnel`, `nc-driver-mysql`, `nc-driver-postgres`, `nc-testkit`)

**Interfaces:**
- Produces: workspace có 7 crate rỗng; `[workspace.dependencies]` khai báo mọi crate dùng chung (để các crate con dùng `x.workspace = true`); `[workspace.lints]` với `rust.unsafe_code = "forbid"`, `clippy.all = "warn"` (CI dùng `-D warnings`).

- [ ] **Step 1:** `git init`, tạo `.gitignore` (target/, node_modules/, ui/dist/, *.ncprofile, .env*).
- [ ] **Step 2:** Tạo workspace và các crate rỗng; mỗi `lib.rs` có một test `crate_compiles() { }`.
- [ ] **Step 3:** Chạy `cargo test --workspace`. Kết quả mong đợi: 7 test PASS.
- [ ] **Step 4:** Viết `ci.yml`: job `rust` chạy trên ma trận `[macos-latest, windows-latest, ubuntu-latest]` gồm `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. Job `deny` chạy `cargo deny check` trên ubuntu. Windows cần Perl cho OpenSSL vendored (runner đã có Strawberry Perl, không cần cài thêm).
- [ ] **Step 5:** Commit `chore: bootstrap cargo workspace and CI`.

### Task 2: `nc-core`: lỗi, ID, cấu hình kết nối, bí mật

**Files:**
- Create: `crates/nc-core/src/{error,ids,config,secret}.rs`
- Test: các module `#[cfg(test)]` trong cùng file

**Interfaces:**
- Produces:
  - `pub struct NcError { pub code: String, pub params: BTreeMap<String, String>, pub detail: Option<String> }`; `NcError::new(code: &str) -> Self`, `.with_param(k: &str, v: impl ToString) -> Self`, `.with_detail(d: impl Into<String>) -> Self`; implement `std::error::Error`, `Display` (in ra `code`). `pub type NcResult<T> = Result<T, NcError>;` Module `pub mod codes` chứa hằng số `&str` cho mọi mã lỗi dùng trong Phase 1 (thêm dần theo từng task).
  - ID dạng newtype `#[serde(transparent)]` bọc `Uuid`: `ProfileId`, `ConnectionId`, `GroupId`, `SessionId`, `ResultId`, có `::new()` (v4).
  - `ConnectionConfig` đúng như spec §8.1, với: `Endpoint::{Tcp { host: String, port: u16 }, UnixSocket { path: PathBuf }, Uri { uri: String }}`; `AuthConfig { username: Option<String>, method: AuthMethod }`, `AuthMethod::{Password, None}`; `TlsConfig { mode: TlsMode, ca_cert_path: Option<PathBuf>, use_rds_bundle: bool, client_cert_path: Option<PathBuf> }`, `TlsMode::{Disable, Prefer, Require, VerifyCa, VerifyFull}` (mặc định `Prefer`); `SshConfig { host: String, port: u16, username: String, auth: SshAuth, keepalive_secs: u32 }`, `SshAuth::{Password, PrivateKeyFile { path: PathBuf }, PrivateKeyStored, Agent}`; `Timeouts { connect_secs: u32 /*10*/, query_secs: Option<u32>, keepalive_secs: u32 /*30*/ }`; `Environment::{Dev, Staging, Prod, Other}`; `DataSourceKind::{MySql, Postgres}` (Phase 2 mới thêm biến thể khác).
  - `pub fn split_uri_password(uri: &str) -> NcResult<(String, Option<SecretString>)>`: trả về URI đã bỏ mật khẩu và mật khẩu (đã percent-decode).
  - `SecretKind::{DbPassword, SshPassword, SshKeyPassphrase, SshPrivateKey, TlsClientKey}`; `SecretKey { connection_id: ConnectionId, kind: SecretKind }`. Spec ghi `profile_id` trong khoá, nhưng store đã thuộc về một profile nên không cần. `ResolvedSecrets { db_password, ssh_password, ssh_key_passphrase, ssh_private_key, tls_client_key }`: mọi trường là `Option<SecretString>`.

- [ ] **Step 1: Viết test lỗi trước**
  - `config_serde_roundtrip`: một `ConnectionConfig` đủ trường (có SSH, TLS VerifyFull) serialize JSON rồi deserialize phải bằng nhau.
  - `timeouts_default_values`: `Timeouts::default()` == `{ connect_secs: 10, query_secs: None, keepalive_secs: 30 }`.
  - `split_uri_password_mysql`: `"mysql://app:p%40ss@db.example:3306/shop"` → `("mysql://app@db.example:3306/shop", Some("p@ss"))`.
  - `split_uri_password_mongo_srv_no_password`: `"mongodb+srv://u@cluster0.x.net/db"` → mật khẩu `None`, URI giữ nguyên.
  - `split_uri_password_invalid`: `"not a uri"` → `Err` có `code == codes::CONFIG_INVALID_URI` (`"config.invalid_uri"`).
  - `resolved_secrets_debug_hides_values`: `format!("{:?}", secrets)` không chứa chuỗi mật khẩu.
  - `nc_error_builder`: `NcError::new("ssh.auth_failed").with_param("user","bob")` có `params["user"] == "bob"`.
- [ ] **Step 2:** Chạy `cargo test -p nc-core`. Kết quả mong đợi: FAIL (thiếu kiểu).
- [ ] **Step 3:** Implement các kiểu trên. Parse URI bằng crate `url`.
- [ ] **Step 4:** Chạy `cargo test -p nc-core`. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(core): error model, ids, connection config`.

### Task 3: `nc-core`: `Value` và cách mã hoá qua IPC

**Files:** Create `crates/nc-core/src/value.rs`

**Interfaces:**
- Produces:
  - `Value` đúng như spec §7.1, cộng thêm `pub fn approx_size(&self) -> usize` (ước lượng số byte, dùng để giới hạn bộ đệm).
  - `#[derive(Serialize, specta::Type)] #[serde(tag = "t", content = "v", rename_all = "snake_case")] pub enum IpcValue { Null, Bool(bool), Int(i64), BigInt(String), Float(f64), Decimal(String), Text(String), TextPreview { preview: String, len: usize }, Bytes { hex: String }, BytesPreview { hex: String, len: usize }, Date(String), Time(String), DateTime(String), Timestamp(String), Json(String), Uuid(String), Array(Vec<IpcValue>), Other { type_name: String, text: String } }`
  - `pub fn to_ipc(&self) -> IpcValue`. Hằng số: `MAX_SAFE_INT: i64 = 9_007_199_254_740_991`, `BYTES_PREVIEW_LIMIT: usize = 1024`, `TEXT_PREVIEW_LIMIT: usize = 65_536`. Ngày giờ dùng ISO-8601.
  - `pub fn to_display_string(&self) -> String` (dùng cho copy và export CSV).

- [ ] **Step 1: Viết test**
  - `ipc_int_within_safe_range_is_number`: `Int(9_007_199_254_740_991)` → `IpcValue::Int`.
  - `ipc_int_beyond_safe_range_is_string`: `Int(9_007_199_254_740_992)` → `BigInt("9007199254740992")`; `UInt(u64::MAX)` → `BigInt`.
  - `ipc_decimal_always_string`: `Decimal("12.3400")` → `Decimal("12.3400")`.
  - `ipc_bytes_over_1k_is_preview`: 2000 byte → `BytesPreview { hex.len() == 2048, len: 2000 }`.
  - `ipc_text_over_64k_is_preview`: chuỗi 70.000 ký tự → `TextPreview { len: 70000 }`, preview cắt đúng ranh giới ký tự (không làm vỡ ký tự UTF-8 nhiều byte).
  - `ipc_json_serialization_shape`: `serde_json::to_string(&IpcValue::Int(5))` == `{"t":"int","v":5}`.
  - `approx_size_counts_text_bytes`: `Text("abc").approx_size() >= 3`.
- [ ] **Step 2:** Chạy `cargo test -p nc-core value`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(core): value model and IPC encoding`.

### Task 4: `nc-core`: trait driver, registry, bộ đệm kết quả và `FakeDriver`

**Files:**
- Create: `crates/nc-core/src/{driver,schema,exec,registry,result_buffer}.rs`, `crates/nc-testkit/src/{lib,fake_driver}.rs`

**Interfaces:**
- Produces (dùng `#[async_trait]` cho mọi trait async):
  - `exec.rs`: `pub enum ExecEvent { ResultStart { columns: Vec<ColumnMeta> }, Rows(Vec<Vec<Value>>), ResultEnd { affected: Option<u64>, last_insert_id: Option<u64> } }`; `pub trait ExecSink: Send { fn on_event(&mut self, ev: ExecEvent) -> std::ops::ControlFlow<()>; }` (`Break` nghĩa là dừng đọc tiếp, dùng khi đầy bộ đệm); `pub struct ExecOptions { pub fetch_batch: usize /*500*/ }`; `#[async_trait] pub trait QueryCanceller: Send + Sync { async fn cancel(&self) -> NcResult<()>; }`; `ColumnMeta { name: String, db_type: String, nullable: Option<bool>, is_primary_key: bool, source_table: Option<TableRef> }`.
  - `schema.rs`: `TableRef { database: String, schema: Option<String>, name: String }`; `ObjectKind::{Database, Schema, Table, View, Procedure, Function, Trigger, Sequence, Index}`; `ObjectRef { kind: ObjectKind, database: String, schema: Option<String>, name: String, parent: Option<String> }`; `ObjectScope { database: String, schema: Option<String>, kind: ObjectKind }`; `ColumnInfo { name, db_type, nullable: bool, default: Option<String>, is_primary_key: bool, ordinal: u32 }`; `TableKeys { primary: Vec<String>, unique_not_null: Vec<Vec<String>> }`; `CompletionTable { schema: Option<String>, name: String, columns: Vec<String> }`.
  - `driver.rs`:
    - `ConnectParams { config: ConnectionConfig, tcp_override: Option<SocketAddr>, secrets: ResolvedSecrets, tls: Option<TlsMaterial> }`. `tcp_override` là địa chỉ của tunnel; driver vẫn kiểm tra chứng chỉ TLS theo host gốc nếu làm được (xem Task 14 và 16).
    - `Driver` (`info`, `validate`, `connect`) và `Connection` (`ping`, `server_info -> ServerInfo { product: String, version: String }`, `close`, `as_sql`) đúng như spec §6.1.
    - `SqlConnection { fn dialect(&self) -> Arc<dyn SqlDialect>; fn introspector(&self) -> Arc<dyn SchemaIntrospector>; async fn open_session(&self, opts: SessionOptions) -> NcResult<Box<dyn SqlSession>>; }`, với `SessionOptions { database: Option<String>, read_only: bool }`.
    - `SqlSession { async fn execute(&mut self, sql: &str, opts: &ExecOptions, sink: &mut dyn ExecSink) -> NcResult<()>; fn canceller(&self) -> Arc<dyn QueryCanceller>; async fn begin(&mut self); async fn commit(&mut self); async fn rollback(&mut self); fn in_transaction(&self) -> bool; async fn use_database(&mut self, db: &str) -> NcResult<()>; async fn is_alive(&mut self) -> bool; }`.
    - `SqlDialect { fn flavor(&self) -> SqlFlavor; fn quote_ident(&self, s: &str) -> String; fn render_literal(&self, v: &Value) -> String; fn qualified(&self, t: &TableRef) -> String; }`. Phân tách câu lệnh và phân loại gọi hàm chung của `nc-core::sql` với `flavor()`. `render_changes` để Phase 4 mới làm.
    - `SchemaIntrospector { list_databases, list_schemas(db), list_objects(&ObjectScope), list_columns(&TableRef), table_keys(&TableRef) -> TableKeys, object_ddl(&ObjectRef) -> String, completion_schema(db, schema: Option<&str>) -> Vec<CompletionTable> }`. `load_model` để Phase 4.
    - `DriverInfo` và `Capabilities` (bitflags) đúng như spec §6.1.
  - `registry.rs`: `DriverRegistry::new()`, `.register(Arc<dyn Driver>)`, `.get(DataSourceKind) -> NcResult<Arc<dyn Driver>>` (lỗi `driver.not_registered`), `.infos() -> Vec<DriverInfo>`.
  - `result_buffer.rs`: `ResultBuffer::new(max_rows: usize, max_bytes: usize)`; implement `ExecSink`; `.results(&self) -> &[BufferedResult]`; `BufferedResult { columns, rows: Vec<Vec<Value>>, affected, last_insert_id, truncated: bool, complete: bool }`; `.page(result_index, offset, limit) -> &[Vec<Value>]`. Hằng số `DEFAULT_MAX_ROWS = 100_000`, `DEFAULT_MAX_BYTES = 256 * 1024 * 1024`.
  - `nc-testkit::FakeDriver`: implement đủ các trait SQL bằng dữ liệu cấu hình sẵn: `FakeDriver::new().with_table(TableRef, columns, rows)`, `.fail_next_execute(NcError)`, `.slow_execute(Duration)`, `.drop_connection_after(n_executes)`; ghi lại mọi SQL đã chạy (`executed() -> Vec<String>`) và trạng thái transaction.

- [ ] **Step 1: Viết test**
  - `registry_returns_registered_driver` / `registry_missing_kind_errors` (code `driver.not_registered`).
  - `result_buffer_truncates_at_row_cap`: cap 10 dòng, đẩy vào 25 → giữ 10, `truncated == true`, `on_event` trả `Break`.
  - `result_buffer_truncates_at_byte_cap`.
  - `result_buffer_multiple_results`: `ResultStart`, `Rows`, `ResultEnd`, rồi `ResultStart` lần nữa → `results().len() == 2`.
  - `result_buffer_page_bounds`: offset vượt cuối → slice rỗng, không panic.
  - (testkit) `fake_driver_executes_and_records`, `fake_driver_cancel_stops_slow_execute`.
- [ ] **Step 2:** Chạy `cargo test -p nc-core -p nc-testkit`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(core): driver traits, registry, result buffer, fake driver`.

### Task 5: `nc-core::sql`: lexer, tách câu lệnh, offset UTF-16

**Files:** Create `crates/nc-core/src/sql/{mod,lexer,split,offset}.rs`

**Interfaces:**
- Produces:
  - `pub enum SqlFlavor { MySql, Postgres }`.
  - `pub struct StatementSpan { pub start: usize, pub end: usize, pub text: String }`. Offset tính bằng byte trên script gốc; `text` đã trim và không còn dấu kết thúc câu.
  - `pub fn split(script: &str, flavor: SqlFlavor) -> Vec<StatementSpan>`. Bỏ qua câu rỗng. Phải xử lý:
    - MySQL: `'..'`, `".."`, `` `..` `` (escape bằng cách lặp ký tự hoặc `\`), comment `-- `, `#`, `/* */`, và lệnh `DELIMITER xx`. Dòng `DELIMITER` không tạo câu lệnh.
    - Postgres: `'..'`, `E'..'`, `".."`, dollar-quote `$$..$$` / `$tag$..$tag$`, comment `--`, block comment `/* */` lồng nhau.
  - `pub fn statement_at(spans: &[StatementSpan], byte_offset: usize) -> Option<&StatementSpan>`: con trỏ nằm ở khoảng trắng giữa hai câu thì chọn câu đứng trước.
  - `pub fn utf16_to_byte(s: &str, utf16: u32) -> usize` và `pub fn byte_to_utf16(s: &str, byte: usize) -> u32`.

- [ ] **Step 1: Viết test** (dùng `insta` snapshot cho danh sách span ở các case lớn)
  - `split_semicolon_inside_string_and_comment` (cả hai flavor).
  - `split_mysql_delimiter_procedure`: script có `DELIMITER $$`, `CREATE PROCEDURE ... BEGIN ...; ...; END$$`, `DELIMITER ;` rồi `SELECT 1;` → 2 câu.
  - `split_pg_dollar_quoted_function`: thân hàm `$fn$ ... ; ... $fn$` → 1 câu.
  - `split_pg_nested_block_comment`.
  - `split_trailing_statement_without_semicolon`, `split_crlf_line_endings`, `split_empty_and_whitespace_only` (→ rỗng).
  - `statement_at_cursor_between_statements_picks_previous`.
  - `statement_at_utf16_with_vietnamese_and_emoji`: script `"-- Truy vấn đơn hàng 🐔\nSELECT 1;\nSELECT 2;"`. Lấy offset UTF-16 của ký tự `2`, chuyển sang byte rồi gọi `statement_at` → phải ra `"SELECT 2"`.
  - `proptest_split_never_panics_and_spans_in_bounds`: với chuỗi bất kỳ, `split` không panic và mọi span đều nằm trong `0..=len`, nằm đúng ranh giới ký tự.
- [ ] **Step 2:** Chạy `cargo test -p nc-core sql::`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement lexer theo kiểu máy trạng thái chạy một lượt; `split` dùng token từ lexer.
- [ ] **Step 4:** Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(core): sql lexer and statement splitter`.

### Task 6: `nc-core`: phân loại câu lệnh và quyết định an toàn

**Files:** Create `crates/nc-core/src/sql/classify.rs`, `crates/nc-core/src/safety.rs`

**Interfaces:**
- Consumes: lexer ở Task 5 (bỏ qua comment và string khi đọc từ khoá).
- Produces:
  - `pub enum StatementKind { Read, Write, Ddl, Dangerous(DangerReason), Unknown }`; `impl StatementKind { pub fn is_write(&self) -> bool }`: `Unknown` trả `true`.
  - `pub enum DangerReason { DropDatabase { name: String }, DropTable { name: String }, DropOther { kind: String, name: String }, Truncate { name: String }, DeleteWithoutWhere { table: String }, UpdateWithoutWhere { table: String } }`.
  - `pub fn classify(stmt: &str, flavor: SqlFlavor) -> StatementKind`.
  - `safety.rs`: `pub enum SafetyDecision { Allow, Confirm { reason: ConfirmReason }, ConfirmTypeName { reason: ConfirmReason, name: String }, Block { code: &'static str } }`; `pub enum ConfirmReason { Dangerous(DangerReason), ProdWrite }`; `pub fn evaluate(kind: &StatementKind, env: Environment, read_only: bool) -> SafetyDecision`. Quy tắc lấy từ spec §10:
    - `read_only` và `is_write()` → `Block { code: "safety.read_only_blocked" }`.
    - `Dangerous` thuộc loại `DropDatabase` hoặc `DropTable` trên Prod → `ConfirmTypeName` (tên cần gõ lại là tên đối tượng).
    - Mọi `Dangerous` khác (ở bất kỳ môi trường nào) → `Confirm`.
    - `Write` hoặc `Ddl` hoặc `Unknown` trên Prod → `Confirm { ProdWrite }`.
    - Còn lại → `Allow`.

- [ ] **Step 1: Viết test** dạng bảng `(sql, flavor, expected)`, tối thiểu gồm:
  - Read: `SELECT 1`, `WITH x AS (SELECT 1) SELECT * FROM x`, `SHOW TABLES`, `EXPLAIN SELECT 1`, `DESCRIBE t`.
  - Write: `INSERT ...`, `UPDATE t SET a=1 WHERE id=1`, `DELETE FROM t WHERE id=1`, `SELECT ... FOR UPDATE`, `SELECT a INTO @x FROM t` (MySQL), `SELECT * INTO newtab FROM t` (PG), `WITH d AS (DELETE FROM t WHERE x RETURNING *) SELECT * FROM d` (PG), `CALL p()`, `SET SESSION TRANSACTION READ WRITE`, `SET default_transaction_read_only = off`, `COPY t FROM STDIN`.
  - Ddl: `CREATE TABLE`, `ALTER TABLE`, `CREATE INDEX`.
  - Dangerous: `DROP DATABASE shop` → `DropDatabase{name:"shop"}`; `drop table if exists \`order\`` → `DropTable{name:"order"}`; `TRUNCATE t`; `DELETE FROM t`; `UPDATE t SET a=1`; `/* x */ DELETE FROM t -- where id=1` → `DeleteWithoutWhere` (comment không được tính là WHERE).
  - Unknown: `FOO BAR`, `VACUUM` → `Unknown`, và `is_write() == true`.
  - Safety: `evaluate(Read, Prod, true) == Allow`; `evaluate(Write, Dev, true) == Block`; `evaluate(Write, Prod, false) == Confirm{ProdWrite}`; `evaluate(Dangerous(DropTable), Prod, false) == ConfirmTypeName{name:"order"}`; `evaluate(Dangerous(DeleteWithoutWhere), Dev, false) == Confirm`; `evaluate(Write, Dev, false) == Allow`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(core): statement classifier and safety rules`.

### Task 7: `nc-core`: SELECT phân trang, sinh câu sửa dữ liệu, che mật khẩu

**Files:** Create `crates/nc-core/src/{paging,data_edit,redact}.rs`

**Interfaces:**
- Consumes: `SqlDialect` (`quote_ident`, `render_literal`, `qualified`, `flavor`).
- Produces:
  - `PageRequest { offset: u64, limit: u32, sort: Vec<SortSpec { column: String, desc: bool }>, filters: Vec<ColumnFilter>, raw_where: Option<String> }`; `ColumnFilter { column: String, op: FilterOp, value: Option<Value> }`; `FilterOp::{Eq, Ne, Lt, Le, Gt, Ge, Like, IsNull, IsNotNull}`.
  - `pub fn build_paged_select(d: &dyn SqlDialect, t: &TableRef, req: &PageRequest) -> String`: các filter nối bằng `AND`; `raw_where` được bọc trong ngoặc; dùng `LIMIT n OFFSET m` (cả MySQL và PG đều hỗ trợ).
  - `pub enum RowEdit { Update { key: Vec<(String, Value)>, changes: Vec<(String, Value)> }, Insert { values: Vec<(String, Value)> }, Delete { key: Vec<(String, Value)> } }`.
  - `pub struct PlannedStatement { pub sql: String, pub expect_affected: Option<u64> }`.
  - `pub fn plan_edits(d: &dyn SqlDialect, t: &TableRef, edits: &[RowEdit]) -> NcResult<Vec<PlannedStatement>>`: `Update` và `Delete` có `expect_affected = Some(1)`; `key` rỗng → lỗi `edit.missing_key`; điều kiện khoá có giá trị `Null` dùng `IS NULL`.
  - `pub fn redact_sql(sql: &str) -> Cow<'_, str>`: thay phần giá trị bằng `'***'` cho các mẫu `IDENTIFIED BY '…'`, `PASSWORD '…'`, `PASSWORD = '…'`, `AUTH <x>`, `CONFIG SET requirepass <x>`, và URI `scheme://user:pass@`.
  - `pub fn redact_uri(uri: &str) -> String`.
  - `pub struct RedactingWriter<W>`: bọc writer của tracing, chạy `redact_sql` trên từng dòng trước khi ghi.

- [ ] **Step 1: Viết test.** Dùng một `TestDialect` tối giản trong test, quote kiểu MySQL (`` ` ``) và PG (`"`).
  - `paged_select_with_sort_filters_and_raw_where`.
  - `plan_edits_update_uses_key_where_and_expects_one`.
  - `plan_edits_null_key_uses_is_null`.
  - `plan_edits_missing_key_errors`.
  - `plan_edits_quotes_weird_identifiers`: bảng `order`, cột `my-col`, `tên khách`, ``a`b`` / `a"b` → quote đúng cho từng flavor (escape bằng cách nhân đôi ký tự quote).
  - `plan_edits_literal_escaping`: giá trị `O'Reilly\` → literal escape đúng (MySQL escape cả `\`; PG thì không, vì `standard_conforming_strings` = on).
  - `redact_create_user`: `CREATE USER 'a'@'%' IDENTIFIED BY 's3cr3t'` → không còn `s3cr3t`.
  - `redact_pg_password`, `redact_redis_auth`, `redact_uri_userinfo`.
  - `redact_leaves_normal_sql_untouched` (trả về `Cow::Borrowed`).
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement. `redact_sql` dùng `regex` (build một lần bằng `LazyLock`, không phân biệt hoa thường).
- [ ] **Step 4:** Chạy test. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(core): paged select, data edit planner, redaction`.

### Task 8: `nc-core::tls` và `nc-secrets`

**Files:**
- Create: `crates/nc-core/src/tls.rs`; `crates/nc-secrets/src/{lib,vault,os_vault,passphrase_vault,memory}.rs`

**Interfaces:**
- Produces:
  - `TlsMaterial { mode: TlsMode, roots_pem: Vec<Vec<u8>>, client_cert_pem: Option<Vec<u8>>, client_key_pem: Option<SecretString> }`; `TlsMaterial::load(cfg: &TlsConfig, rds_bundle: Option<&[u8]>, client_key: Option<SecretString>) -> NcResult<Option<TlsMaterial>>`: `Disable` → `None`; đọc file CA (lỗi `tls.ca_unreadable`); `use_rds_bundle` → thêm bundle vào roots.
  - `nc-secrets`:
    - `ProfileKey(Zeroizing<[u8; 32]>)` với `generate()`, `sqlcipher_pragma(&self) -> Zeroizing<String>` (dạng `x'<hex>'`). `Debug` in ra `ProfileKey(***)`.
    - `pub trait KeyVault: Send + Sync { fn load(&self, p: ProfileId) -> Result<Option<ProfileKey>, SecretError>; fn store(&self, p: ProfileId, k: &ProfileKey) -> Result<(), SecretError>; fn delete(&self, p: ProfileId) -> Result<(), SecretError>; }`.
    - `OsKeyVault` (crate `keyring`, service `"navichicken"`, account `"profile/<uuid>"`, lưu khoá dạng hex). Feature cần bật: `apple-native`, `windows-native`, `sync-secret-service`, `crypto-rust`.
    - `pub fn probe_os_vault() -> bool`: ghi, đọc rồi xoá account `"probe/<uuid>"`.
    - `InMemoryKeyVault`.
    - `PassphraseKeyVault { dir: PathBuf }`: `create(&self, p, key, pass: &SecretString) -> Result<()>` ghi `profile.key` (mã hoá age passphrase); `unlock(&self, p, pass) -> Result<ProfileKey, SecretError>`; sai mật khẩu → `SecretError::BadPassphrase`.
    - `pub trait SecretStore: Send + Sync { fn get(&self, k: &SecretKey) -> NcResult<Option<SecretString>>; fn set(&self, k: &SecretKey, v: SecretString) -> NcResult<()>; fn delete(&self, k: &SecretKey) -> NcResult<()>; fn delete_all_for(&self, c: ConnectionId) -> NcResult<()>; fn has(&self, k: &SecretKey) -> NcResult<bool>; }`.
    - `InMemoryStore`.

- [ ] **Step 1: Viết test**
  - `tls_disable_returns_none`, `tls_rds_bundle_added_to_roots`, `tls_missing_ca_file_errors`.
  - `profile_key_debug_redacted`, `profile_key_pragma_format` (bắt đầu bằng `x'`, dài 64 ký tự hex).
  - `passphrase_vault_roundtrip`, `passphrase_vault_wrong_passphrase`, `passphrase_vault_file_has_no_key_hex` (đọc file `profile.key` → không chứa chuỗi hex của khoá).
  - `in_memory_store_crud`, `delete_all_for_removes_every_kind`.
  - `os_vault_roundtrip`: đánh dấu `#[ignore]`, chỉ chạy khi có env `NC_TEST_OS_KEYCHAIN=1`. CI bật env này trên macOS và Windows.
- [ ] **Step 2:** Chạy `cargo test -p nc-core tls -p nc-secrets`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại; chạy thêm `NC_TEST_OS_KEYCHAIN=1 cargo test -p nc-secrets -- --ignored` trên máy macOS. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Thêm `NC_TEST_OS_KEYCHAIN=1` và `-- --include-ignored` cho job macOS và Windows trong `ci.yml`. Commit `feat(secrets): key vaults and secret store`.

### Task 9: `nc-profile`: đường dẫn, settings, `ProfileManager`, DB SQLCipher và migration

**Files:** Create `crates/nc-profile/src/{lib,paths,settings,manager,db,migrations}.rs`

**Interfaces:**
- Consumes: `KeyVault`, `PassphraseKeyVault`, `ProfileKey` (Task 8).
- Produces:
  - `AppPaths { root: PathBuf }`: `app_json()`, `profiles_dir()`, `profile_dir(id)`, `profile_db(id)`, `profile_key_file(id)`, `logs_dir()`.
  - `AppSettings { language: Option<String>, theme: Theme /*System|Light|Dark*/, last_profile: Option<ProfileId>, profiles: Vec<ProfileMeta> }`; `ProfileMeta { id, name, protection: ProtectionKind /*OsKeychain|Passphrase*/, created_at: DateTime<Utc> }`. `AppSettings::load(&AppPaths)` (file chưa có → giá trị mặc định); `save` ghi file tạm rồi rename, để không bao giờ để lại file hỏng.
  - `ProfileDb`: bọc `Arc<Mutex<rusqlite::Connection>>`; `ProfileDb::open(path, key: &ProfileKey) -> NcResult<Self>` chạy `PRAGMA key` → kiểm tra bằng `SELECT count(*) FROM sqlite_master` (sai khoá → `profile.bad_key`) → chạy migration.
  - Migration v1 tạo các bảng:
    - `connections(id TEXT PK, data TEXT NOT NULL, updated_at)`
    - `groups(id TEXT PK, name, parent_id, sort INT)`
    - `secrets(connection_id TEXT, kind TEXT, value BLOB, PK(connection_id, kind))`
    - `known_hosts(host TEXT, port INT, key_type TEXT, fingerprint TEXT, public_key TEXT, PK(host, port, key_type))`
    - `saved_queries(id TEXT PK, name, connection_id, database, sql, updated_at)`
    - `query_history(id INTEGER PK, connection_id, database, sql, executed_at, duration_ms, ok INT, rows INT)`
    - `editor_tabs(id TEXT PK, position INT, title, connection_id, database, content, cursor INT)`
    - `settings(key TEXT PK, value TEXT)`
  - `ProfileManager::new(paths: AppPaths, os_vault: Option<Arc<dyn KeyVault>>)`, với các hàm:
    - `list() -> Vec<ProfileMeta>`
    - `create(name: &str, protection: NewProtection /*OsKeychain | Passphrase(SecretString)*/) -> NcResult<ProfileMeta>`: chọn `OsKeychain` khi `os_vault` là `None` → lỗi `profile.os_keychain_unavailable`.
    - `rename(id, name)`
    - `delete(id)`: xoá thư mục profile và khoá trong vault.
    - `open(id, passphrase: Option<SecretString>) -> NcResult<OpenProfile>`: profile dạng passphrase mà không truyền mật khẩu → `profile.passphrase_required`.
  - `OpenProfile { meta: ProfileMeta, db: ProfileDb }`.

- [ ] **Step 1: Viết test** (dùng `tempfile`, `InMemoryKeyVault`)
  - `create_and_open_os_profile`.
  - `create_and_open_passphrase_profile`; `open_passphrase_profile_without_passphrase_errors`.
  - `wrong_key_fails_with_bad_key`.
  - `db_file_is_not_plaintext`: ghi `settings('probe','HELLO_PLAINTEXT_123')` → đọc byte thô của file → không chứa chuỗi đó, và header không phải `SQLite format 3`.
  - `delete_profile_removes_dir_and_key`.
  - `settings_save_is_atomic_and_roundtrips`.
  - `migrations_are_idempotent` (mở profile hai lần).
- [ ] **Step 2:** Chạy `cargo test -p nc-profile`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(profile): encrypted profile storage and manager`.

### Task 10: `nc-profile`: các repository và `ProfileDbSecretStore`

**Files:** Create `crates/nc-profile/src/repo/{connections,groups,secrets,known_hosts,saved_queries,history,tabs,settings}.rs`

**Interfaces:**
- Consumes: `ProfileDb`, `SecretStore`, `redact_sql`.
- Produces (tất cả là hàm đồng bộ, nhận `&ProfileDb`; `nc-app` sẽ gọi qua `spawn_blocking`):
  - `ConnectionRepo`: `list`, `get(id)`, `upsert(&ConnectionConfig)`, `delete(id)` (đồng thời xoá secrets), `duplicate(id) -> ConnectionConfig` (id mới, tên thêm hậu tố ` (2)`, ` (3)`… cho tới khi không trùng; copy luôn secrets).
  - `GroupRepo`: `list`, `upsert(Group { id, name, parent_id: Option<GroupId>, sort: i32 })`, `delete(id)`: kết nối và nhóm con bên trong chuyển lên nhóm cha.
  - `ProfileDbSecretStore::new(db)`: implement `SecretStore`.
  - `KnownHostRepo`: `get(host, port) -> Vec<KnownHost>`, `upsert(KnownHost { host, port, key_type, fingerprint_sha256, public_key_b64 })`, `import_openssh(content: &str) -> usize` (bỏ qua dòng hashed `|1|` và dòng `@marker`).
  - `SavedQueryRepo`: `list(connection_id: Option<ConnectionId>)`, `upsert(SavedQuery)`, `delete(id)`.
  - `HistoryRepo`: `record(HistoryEntry)`: không làm gì khi `history_enabled` = false; luôn lưu `redact_sql(sql)`. `search(text: &str, limit: u32) -> Vec<HistoryEntry>` (mới nhất trước), `clear()`.
  - `TabRepo`: `save_all(&[EditorTab])` (thay toàn bộ trong một transaction), `load_all()`.
  - `ProfileSettingsRepo`: `history_enabled() -> bool` (mặc định true), `set_history_enabled(bool)`.

- [ ] **Step 1: Viết test**
  - `connection_upsert_list_get_delete`; `delete_connection_removes_secrets`.
  - `duplicate_connection_copies_secrets_and_renames`.
  - `delete_group_reparents_children`.
  - `secret_store_set_get_has_delete`.
  - `known_hosts_import_openssh_skips_hashed_and_markers`.
  - `history_redacts_passwords`: ghi `CREATE USER x IDENTIFIED BY 'pw123'` → `search` không trả về chuỗi `pw123`.
  - `history_disabled_records_nothing`.
  - `tabs_save_all_replaces_previous`.
- [ ] **Step 2:** Chạy `cargo test -p nc-profile repo`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(profile): repositories and db-backed secret store`.

### Task 11: `nc-profile::transfer`: export và import `.ncprofile`

**Files:** Create `crates/nc-profile/src/transfer/{mod,bundle,export,import}.rs`

**Interfaces:**
- Consumes: các repo ở Task 10, `ProfileManager::create` (Task 9).
- Produces:
  - `ProfileBundle` (serde): các trường đúng như spec §11.4. `connections: Vec<BundledConnection { config: ConnectionConfig, secrets: BTreeMap<SecretKind, String> }>`. Hằng số `FORMAT_VERSION: u32 = 1`.
  - `ExportOptions { connection_ids: Option<Vec<ConnectionId>>, include_secrets: bool /*true*/, include_saved_queries: bool /*true*/, include_history: bool /*false*/, embed_ssh_keys: bool /*false*/ }`.
  - `pub fn validate_export_passphrase(p: &SecretString) -> NcResult<()>`: dưới 12 ký tự → `profile.export.weak_passphrase` kèm param `min=12`.
  - `pub fn export_profile(p: &OpenProfile, opts: &ExportOptions, pass: &SecretString) -> NcResult<Vec<u8>>`:
    - Mã hoá bằng age passphrase.
    - Khi `embed_ssh_keys` bật: với kết nối dùng `SshAuth::PrivateKeyFile { path }`, đọc file key, đưa nội dung vào `secrets[SshPrivateKey]` và đổi `auth` thành `PrivateKeyStored`. File key không đọc được → lỗi `profile.export.ssh_key_unreadable` kèm param `path`.
    - JSON được giữ trong `Zeroizing<Vec<u8>>` trước khi mã hoá.
  - `pub fn read_bundle(bytes: &[u8], pass: &SecretString) -> NcResult<ProfileBundle>`: giải mã thất bại → `profile.import.bad_passphrase_or_corrupt`; `format_version` lớn hơn `FORMAT_VERSION` → `profile.import.unsupported_version` kèm param `found`.
  - `pub fn preview_import(b: &ProfileBundle, target: Option<&OpenProfile>) -> ImportPreview { items: Vec<ImportItem { connection_id, name, conflict: bool, missing_ssh_key_path: Option<PathBuf> }> }`.
  - `pub enum ConflictResolution { Skip, Overwrite, Copy }`; `pub fn apply_import(b: ProfileBundle, target: &OpenProfile, resolutions: &HashMap<ConnectionId, ConflictResolution>) -> NcResult<ImportReport { imported: u32, skipped: u32, overwritten: u32, copied: u32 }>`:
    - Chạy trong một transaction SQLite, có lỗi thì rollback toàn bộ.
    - Kết nối không trùng thì luôn import.
    - Trùng mà không có resolution thì mặc định `Skip`.
    - `Copy` đặt id mới, tên theo quy tắc ` (2)` ở Task 10.
    - Groups, known_hosts, saved_queries được gộp theo id; trùng thì giữ bản trong profile đích.
  - Import thành profile mới: `nc-app` gọi `ProfileManager::create` rồi `apply_import` vào profile vừa tạo.

- [ ] **Step 1: Viết test**
  - `export_rejects_short_passphrase` (11 ký tự → lỗi; 12 ký tự có dấu như `"mậtkhẩu12345"` → OK).
  - `export_import_roundtrip_with_secrets`: profile A có 2 kết nối kèm mật khẩu → export → import vào profile B → `ProfileDbSecretStore` của B trả về đúng mật khẩu.
  - `export_bytes_contain_no_plaintext_secret`: chuỗi mật khẩu không xuất hiện trong output.
  - `export_without_secrets_has_empty_secret_maps`.
  - `export_history_excluded_by_default`.
  - `export_embed_ssh_key_switches_auth_to_stored`.
  - `import_wrong_passphrase_errors`; `import_tampered_file_errors` (lật một byte ở giữa file).
  - `import_newer_version_rejected` (tạo bundle có `format_version: 2`).
  - `preview_flags_conflicts_and_missing_key_paths`.
  - `apply_import_conflict_policies` (gồm đủ Skip/Overwrite/Copy, kiểm tra từng số đếm trong report).
- [ ] **Step 2:** Chạy `cargo test -p nc-profile transfer`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại; chạy thêm `cargo llvm-cov -p nc-core -p nc-secrets -p nc-profile --fail-under-lines 80`. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Thêm bước coverage vào job ubuntu trong CI. Commit `feat(profile): encrypted export/import`.

---

## Milestone B: Kết nối thật (SSH, MySQL, PostgreSQL)

### Task 12: `nc-testkit`: container cho integration test

**Files:** Create `crates/nc-testkit/src/containers.rs`, `crates/nc-testkit/docker/sshd/*`, `scripts/build-test-images.sh`

**Interfaces:**
- Produces (chỉ biên dịch khi bật feature `integration` của `nc-testkit`):
  - `pub async fn mysql(version: &str) -> TestDb`, `pub async fn postgres(version: &str) -> TestDb`; `TestDb { host: String, port: u16, user: String, password: String, database: String, network_alias: String, _container: ContainerAsync<…> }`. Dùng `testcontainers-modules` (`mysql`, `postgres`), đặt chung một network Docker tên `nc-test-net`.
  - `pub async fn sshd() -> TestSshd { host, port, user: "tester", password: "tester-pass", client_key_path: PathBuf, client_key_passphrase: "key-pass", host_key_fingerprint_a: String, _container }`. Image `nc-test-sshd:latest` (alpine + openssh-server, `AllowTcpForwarding yes`, host key cố định `host_key_a`). Thêm `pub async fn sshd_with_host_key_b()`: cùng image nhưng mount `host_key_b`, dùng để test trường hợp host key bị đổi.
  - `scripts/build-test-images.sh`: `docker build -t nc-test-sshd:latest crates/nc-testkit/docker/sshd`.
  - Các key test được commit vào repo. Đây là khoá chỉ dùng cho test, ghi rõ trong comment của Dockerfile.

- [ ] **Step 1:** Viết test `containers_start_and_accept_tcp` (feature `integration`): khởi động mysql 8.0 và sshd, kết nối TCP thành công tới cả hai.
- [ ] **Step 2:** Chạy `scripts/build-test-images.sh && cargo test -p nc-testkit --features integration`. Kết quả mong đợi: FAIL trước khi implement, PASS sau khi implement.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Thêm job `integration` vào CI, chạy trên ubuntu: build image, rồi `cargo test --workspace --features integration`.
- [ ] **Step 5:** Commit `test: integration containers (mysql, postgres, sshd)`.

### Task 13: `nc-tunnel`: SSH tunnel

**Files:** Create `crates/nc-tunnel/src/{lib,known_hosts,auth,tunnel}.rs`

**Interfaces:**
- Consumes: `SshConfig`, `ResolvedSecrets`, `NcError`.
- Produces:
  - `HostKeyInfo { key_type: String, fingerprint_sha256: String /*dạng "SHA256:…" như OpenSSH*/, public_key_b64: String }`.
  - `pub enum KnownHostStatus { Match, Unknown, Mismatch { stored_fingerprint: String } }`; `pub fn check_known(stored: &[KnownHostEntry], presented: &HostKeyInfo) -> KnownHostStatus`, với `KnownHostEntry { key_type: String, public_key_b64: String, fingerprint_sha256: String }` (tầng app chuyển từ `KnownHost` của profile sang). Chỉ so sánh với entry có cùng `key_type`; nếu không có entry cùng loại thì là `Unknown`.
  - `#[async_trait] pub trait HostKeyVerifier: Send + Sync { async fn verify(&self, host: &str, port: u16, key: &HostKeyInfo) -> Result<(), NcError>; }`: trả `Err` để từ chối kết nối. Hai mã lỗi: `ssh.host_key_mismatch` khi key khác key đã lưu, `ssh.host_key_rejected` khi người dùng từ chối.
  - `pub struct TunnelSpec { pub ssh: SshConfig, pub target_host: String, pub target_port: u16, pub password: Option<SecretString>, pub key_passphrase: Option<SecretString>, pub private_key_pem: Option<SecretString> }`.
  - `pub struct Tunnel`: `Tunnel::start(spec: TunnelSpec, verifier: Arc<dyn HostKeyVerifier>, connect_timeout: Duration) -> NcResult<Tunnel>`; `fn local_addr(&self) -> SocketAddr` (luôn là `127.0.0.1`); `fn status(&self) -> watch::Receiver<TunnelStatus>`, `TunnelStatus::{Up, Reconnecting, Down(NcError)}`; `async fn close(self)`.
  - Hành vi:
    - Mỗi TCP accept trên listener mở một kênh `direct-tcpip` tới `target_host:target_port`.
    - Gửi keepalive theo `keepalive_secs`.
    - Khi session rớt: chuyển `Reconnecting`, thử lại 3 lần với backoff 1 s, 2 s, 4 s; vẫn hỏng thì chuyển `Down`.
    - Xác thực:
      - `Password`: dùng `password`.
      - `PrivateKeyFile`: đọc file rồi giải mã bằng `key_passphrase` nếu có.
      - `PrivateKeyStored`: dùng `private_key_pem`.
      - `Agent`: dùng `SSH_AUTH_SOCK` trên Unix, named pipe `\\.\pipe\openssh-ssh-agent` trên Windows.
    - Mã lỗi: `ssh.connect_failed`, `ssh.auth_failed`, `ssh.key_parse_failed`, `ssh.key_passphrase_required`, `ssh.agent_unavailable`, `ssh.timeout`.

- [ ] **Step 1: Viết unit test**
  - `check_known_match_unknown_mismatch`; `check_known_other_key_type_is_unknown`.
  - `fingerprint_format_matches_openssh`: so với fingerprint của `host_key_a.pub` tính sẵn bằng `ssh-keygen -lf`, ghi cứng giá trị đó vào test.
- [ ] **Step 2: Viết integration test** (feature `integration`, tunnel tới MySQL container qua sshd container)
  - `tunnel_password_auth_reaches_mysql`.
  - `tunnel_encrypted_key_auth`; `tunnel_encrypted_key_without_passphrase_errors` (`ssh.key_passphrase_required`).
  - `tunnel_wrong_password_auth_failed`.
  - `tunnel_unknown_host_key_calls_verifier_and_respects_reject`.
  - `tunnel_changed_host_key_mismatch_blocks`: lần đầu kết nối với host key A, sau đó đổi sang container dùng host key B → `ssh.host_key_mismatch`.
  - `tunnel_listener_binds_loopback_only`.
- [ ] **Step 3:** Chạy `cargo test -p nc-tunnel` và `--features integration`. Kết quả mong đợi: FAIL.
- [ ] **Step 4:** Implement bằng `russh` (client) và `russh-keys` (load key, agent client). Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(tunnel): ssh tunnel with known-hosts verification`.

### Task 14: `nc-driver-mysql`: kết nối, session, giá trị

**Files:** Create `crates/nc-driver-mysql/src/{lib,connect,session,values}.rs`

**Interfaces:**
- Consumes: các trait ở Task 4, `TlsMaterial`.
- Produces:
  - `pub fn driver() -> Arc<dyn Driver>`. `DriverInfo`: `kind: MySql`, `display_name: "MySQL"`, `default_port: 3306`, `paradigm: Sql`, `capabilities: QUERY | BROWSE | EDIT_DATA | TRANSACTIONS | CANCEL_QUERY | READ_ONLY_GUARD`.
  - `validate()`:
    - `Tcp` thiếu host hoặc port = 0 → `config.missing_host`.
    - `UnixSocket` trên Windows → `config.unix_socket_unsupported`.
    - `Uri` phải có scheme `mysql`.
  - Kết nối (`mysql_async`, `default-features = false`, feature `default-rustls`):
    - Luôn bật `client_found_rows(true)`, để `UPDATE` trả về số dòng khớp chứ không phải số dòng bị đổi; Task 23 cần điều này khi kiểm tra "đúng 1 dòng".
    - `prefer_socket(false)`, `tcp_keepalive`, connect timeout lấy từ config, charset `utf8mb4`.
    - Khi có `tcp_override`: dùng địa chỉ đó. `mysql_async` không cho đặt riêng tên host để kiểm tra chứng chỉ, nên với `VerifyFull` qua tunnel sẽ hạ xuống kiểm tra chuỗi CA (`skip_domain_validation`) và ghi một warning có mã `tls.hostname_check_unavailable_via_tunnel`. Warning này phải hiện ra ở UI qua `TestReport` (xem Task 19).
    - Các mức TLS: `Disable` không dùng TLS; `Prefer` thử TLS trước, nếu server báo không hỗ trợ SSL thì kết nối lại không TLS; `Require` dùng `accept_invalid_certs`; `VerifyCa` dùng `skip_domain_validation`; `VerifyFull` kiểm tra đầy đủ.
  - `MySqlConnection`: một `mysql_async::Pool` với tối đa 2 kết nối cho metadata. `open_session` tạo một `Conn` riêng; khi `read_only` thì chạy `SET SESSION TRANSACTION READ ONLY`; khi có `database` thì chạy `USE`.
  - `MySqlSession::execute`:
    - Chạy bằng text protocol (`query_iter`), hỗ trợ nhiều result set.
    - Đẩy rows vào sink theo batch `fetch_batch`.
    - Khi sink trả `Break`: dừng đọc và drain phần còn lại của result mà không lưu.
  - `canceller()`: lấy `connection_id` của session, chạy `KILL QUERY <id>` qua pool metadata.
  - `values.rs`: `pub fn to_value(v: mysql_async::Value, col: &Column) -> Value`, ánh xạ theo kiểu cột:
    - `DECIMAL` → `Decimal`
    - `BIT(1)` → `Bool`; `BIT(n>1)` → `Bytes`
    - `JSON` → `Json`
    - `DATE` / `TIME` / `DATETIME` / `TIMESTAMP` → kiểu ngày giờ tương ứng
    - `BLOB` → `Bytes`, trừ khi charset khác binary thì là `Text`
    - `GEOMETRY` → `Other { type_name: "geometry", text: hex }`
    - Không xác định → `Other`.
  - Mã lỗi khi kết nối: `db.auth_failed` (1045), `db.unknown_database` (1049), `db.connect_failed`, `db.timeout`, `tls.handshake_failed`; `detail` luôn chứa thông báo gốc của server.

- [ ] **Step 1: Viết integration test** (feature `integration`, chạy với MySQL 8.0 và 5.7)
  - `mysql_connect_ping_server_info`.
  - `mysql_wrong_password_maps_to_auth_failed`.
  - `mysql_multi_result_sets_from_procedure`: `CALL` một procedure trả về 2 SELECT → sink nhận 2 lần `ResultStart`.
  - `mysql_large_result_respects_sink_break`: bảng 10.000 dòng, sink dừng ở 100 → hàm trả về OK, và session vẫn chạy được `SELECT 1` ngay sau đó.
  - `mysql_cancel_long_query`: `SELECT SLEEP(30)` → gọi `cancel` sau 500 ms → `execute` kết thúc trong dưới 3 s.
  - `mysql_read_only_session_rejects_dml`: `INSERT` bị server từ chối với lỗi 1792.
  - `mysql_update_same_value_reports_found_rows`: `UPDATE` gán giá trị y hệt giá trị cũ → `affected == 1`.
  - `mysql_exotic_types_roundtrip`: bảng có các cột `BIT(1)`, `BIT(8)`, `SET`, `ENUM`, `YEAR`, `GEOMETRY`, `JSON`, `DECIMAL(30,10)`, `BIGINT UNSIGNED` max, `BLOB` → mọi giá trị ánh xạ đúng biến thể, không panic.
  - `mysql_tunnel_via_sshd`: kết nối qua `Tunnel` của Task 13.
  - `mysql_tls_verify_ca_with_container_ca`: lấy CA tự sinh của MySQL container (`/var/lib/mysql/ca.pem`) để kiểm tra.
- [ ] **Step 2:** Chạy `cargo test -p nc-driver-mysql --features integration`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(mysql): connection, sessions, value mapping`.

### Task 15: `nc-driver-mysql`: dialect và introspector

**Files:** Create `crates/nc-driver-mysql/src/{dialect,introspect}.rs`

**Interfaces:**
- Produces:
  - `MySqlDialect`: `flavor() = MySql`; `quote_ident` dùng backtick và nhân đôi backtick bên trong; `render_literal` escape `\`, `'` và byte NUL, `Bytes` → `X'..'`, `Bool` → `1`/`0`, `Null` → `NULL`; `qualified` → `` `db`.`table` ``.
  - `MySqlIntrospector` (truy vấn `information_schema` qua pool metadata):
    - `list_databases`: bỏ các schema hệ thống chỉ khi người dùng bật tuỳ chọn ẩn chúng; mặc định vẫn hiện.
    - `list_schemas` trả rỗng, vì MySQL không có tầng schema.
    - `list_objects` cho `Table`, `View`, `Procedure`, `Function`, `Trigger`, `Index`.
    - `list_columns`, `table_keys`.
    - `object_ddl` dùng `SHOW CREATE TABLE`, `SHOW CREATE VIEW`, `SHOW CREATE PROCEDURE`, `SHOW CREATE FUNCTION`, `SHOW CREATE TRIGGER`.
    - `completion_schema`: một truy vấn `information_schema.columns`, tối đa 5.000 bảng.

- [ ] **Step 1: Viết test**
  - Unit test: `quote_ident_backtick_escaping`, `render_literal_escapes_backslash_and_quote`, `render_literal_bytes_hex`.
  - Integration test: `mysql_list_objects_all_kinds` (fixture tạo đủ mỗi loại đối tượng một cái); `mysql_table_keys_pk_and_unique_not_null`; `mysql_object_ddl_table_and_view`; `mysql_completion_schema_lists_columns`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(mysql): dialect and introspection`.

### Task 16: `nc-driver-postgres`: kết nối, TLS, session, giá trị

**Files:** Create `crates/nc-driver-postgres/src/{lib,connect,tls,session,values}.rs`

**Interfaces:**
- Produces:
  - `pub fn driver() -> Arc<dyn Driver>`. `DriverInfo`: `kind: Postgres`, `display_name: "PostgreSQL"`, `default_port: 5432`, capabilities giống MySQL.
  - `validate()`: tương tự MySQL; `Uri` phải có scheme `postgres` hoặc `postgresql`.
  - `tls.rs`: `pub fn rustls_connector(m: &TlsMaterial) -> NcResult<MakeRustlsConnect>` cho các mức:
    - `Require`: verifier chấp nhận mọi chứng chỉ.
    - `VerifyCa`: bọc `WebPkiServerVerifier`, coi `CertificateError::NotValidForName` là hợp lệ.
    - `VerifyFull`: verifier đầy đủ.
    - `Prefer`: dùng `SslMode::Prefer` sẵn có của `tokio-postgres`.
  - Kết nối (`tokio-postgres` + `deadpool-postgres` cho pool metadata tối đa 2):
    - `application_name = "navichicken"`.
    - Khi có `tcp_override`: đặt `host` = host gốc (để kiểm tra chứng chỉ theo tên thật) và `hostaddr` = `127.0.0.1`, `port` = cổng của tunnel. Nhờ vậy `VerifyFull` vẫn chạy đúng qua tunnel.
    - `UnixSocket` → `host` là đường dẫn thư mục chứa socket.
  - `PgSession`:
    - Khi `read_only` thì chạy `SET default_transaction_read_only = on`.
    - `database` được chọn lúc kết nối, vì Postgres không có `USE`. Gọi `use_database` sẽ mở lại session tới database mới; nếu đang trong transaction thì báo lỗi `session.in_transaction`.
    - `execute` (mỗi lần gọi chỉ nhận một câu, vì app đã tách câu trước khi gửi):
      1. Gọi `client.prepare(sql)` để lấy kiểu cột (`Statement::columns()[i].type_().oid()`). Bước này không chạy câu lệnh.
      2. Chạy câu bằng `client.simple_query_raw(sql)` (stream, kết quả dạng text) rồi parse từng giá trị theo OID đã lấy ở bước 1, bằng `values.rs`.
      3. Nếu `prepare` thất bại (lệnh tiện ích như `VACUUM` hoặc `COPY`, hay câu có `$1`), vẫn chạy `simple_query_raw` nhưng mọi cột trả về `Value::Text`.
      `SimpleColumn` không mang OID kiểu, nên cần bước 1.
    - `canceller()` dùng `client.cancel_token()` (cùng TLS connector với kết nối chính).
  - `values.rs`: `pub fn parse_text(oid: Oid, text: Option<&str>) -> Value`:
    - `int2/4/8` → `Int`; `numeric` → `Decimal`; `float4/8` → `Float`; `bool` → `Bool`.
    - `json/jsonb` → `Json`; `uuid` → `Uuid`; `bytea` (dạng hex `\x…`) → `Bytes`.
    - `date`, `time`, `timestamp`, `timestamptz` → kiểu ngày giờ tương ứng.
    - Array → `Array` (parse cú pháp `{…}` của Postgres, có dấu nháy và escape).
    - Kiểu khác (`interval`, `money`, `inet`, enum, `tsvector`) → `Other { type_name, text }`.
  - Mã lỗi theo SQLSTATE: `28P01` → `db.auth_failed`, `3D000` → `db.unknown_database`, `25006` → `db.read_only_transaction`, `57014` → `db.query_canceled`.

- [ ] **Step 1: Viết test**
  - Unit test: `parse_text_array_with_quotes_and_nulls`, `parse_text_bytea_hex`, `parse_text_numeric_keeps_precision`, `verify_ca_accepts_name_mismatch_rejects_unknown_ca` (dùng chứng chỉ tự ký tạo trong test bằng `rcgen`).
  - Integration test (PG 16 và PG 12): `pg_connect_ping`, `pg_wrong_password_auth_failed`, `pg_multi_statement_results`, `pg_cancel_long_query` (`SELECT pg_sleep(30)`), `pg_read_only_rejects_ddl_and_dml`, `pg_exotic_types_roundtrip` (`interval`, `money`, `inet`, `int[]`, `text[]`, enum, `tsvector`, `jsonb`, `numeric(40,20)`), `pg_tunnel_via_sshd_with_hostaddr`, `pg_use_database_reopens_session`.
- [ ] **Step 2:** Chạy `cargo test -p nc-driver-postgres` (thêm `--features integration` cho integration test). Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy lại. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(postgres): connection, tls, sessions, value mapping`.

### Task 17: `nc-driver-postgres`: dialect và introspector

**Files:** Create `crates/nc-driver-postgres/src/{dialect,introspect}.rs`

**Interfaces:**
- Produces:
  - `PgDialect`: `quote_ident` dùng `"` và nhân đôi `"` bên trong; `render_literal` dùng `'..'` và nhân đôi `'`; `Bytes` → `'\x..'::bytea`; `Bool` → `true`/`false`; `Json` → `'..'::jsonb`.
  - `PgIntrospector`:
    - `list_databases`: lấy từ `pg_database`, bỏ database template.
    - `list_schemas`: bỏ `pg_toast` và `pg_temp_*`.
    - `list_objects` cho `Table`, `View` (gồm cả materialized view), `Function`, `Procedure`, `Trigger`, `Sequence`, `Index`.
    - `list_columns`, `table_keys`.
    - `object_ddl`:
      - View → `pg_get_viewdef`; function/procedure → `pg_get_functiondef`; trigger → `pg_get_triggerdef`; index → `pg_get_indexdef`.
      - Table: Postgres không có hàm sinh DDL bảng sẵn, nên tự ghép `CREATE TABLE` từ `pg_attribute` (cột, kiểu, `NOT NULL`, default) và các constraint (`pg_get_constraintdef`), cộng thêm các index lấy từ `pg_get_indexdef`.
    - `completion_schema`: chỉ một truy vấn.
  - Các introspector nhận `database` trong scope phải dùng kết nối metadata tới đúng database đó. Pool metadata được tạo cho từng database và giữ tối đa 2 database cùng lúc theo kiểu LRU. Giới hạn "2 kết nối" ở Global Constraints vì vậy áp dụng cho mỗi database.

- [ ] **Step 1: Viết test**
  - Unit test: `quote_ident_double_quote_escaping`, `render_literal_bytea_and_json`.
  - Integration test: `pg_list_objects_all_kinds`, `pg_table_ddl_reconstruction_recreates_table` (lấy DDL của bảng mẫu, chạy DDL đó trong schema mới, so sánh `list_columns` và `table_keys` của hai bảng → phải bằng nhau), `pg_completion_schema`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(postgres): dialect and introspection`.

---

## Milestone C: Ứng dụng Tauri và giao diện

### Task 18: Khung `src-tauri`, binding, logging, khung UI, i18n

**Files:**
- Create: `src-tauri/{Cargo.toml,tauri.conf.json,build.rs,capabilities/default.json}`, `src-tauri/src/{main,lib,state,logging,bindings}.rs`, `src-tauri/src/ipc/{mod,error,types}.rs`, `src-tauri/resources/rds-ca-bundle.pem`, `scripts/update-rds-ca.sh`
- Create: `ui/*` (Vite React TS, Tailwind, shadcn init), `ui/src/{main.tsx,app/AppShell.tsx,app/StatusBar.tsx,ipc/client.ts,i18n/*}`, `ui/scripts/check-i18n.ts`

**Interfaces:**
- Produces:
  - `IpcError { code: String, params: BTreeMap<String, String>, detail: Option<String> }` (specta `Type`), `impl From<NcError>`. Mọi command trả `Result<T, IpcError>`.
  - `AppState { paths: AppPaths, settings: RwLock<AppSettings>, registry: DriverRegistry, profiles: ProfileManager, open_profile: RwLock<Option<Arc<OpenProfile>>>, engine: Engine /*Task 20*/, rds_ca: Arc<Vec<u8>> }`. Khi khởi tạo: đăng ký driver MySQL và Postgres; `os_vault = probe_os_vault().then(OsKeyVault)`.
  - `logging::init(logs_dir)`: `tracing-subscriber` + `tracing-appender` xoay vòng theo ngày, giữ 7 file, ghi qua `RedactingWriter`. Mức log mặc định `info`.
  - `bindings.rs`:
    - Hàm `builder() -> tauri_specta::Builder` gom toàn bộ command (các task sau thêm command vào đây).
    - Test `export_bindings` ghi file `ui/src/ipc/bindings.ts`.
    - CI chạy test này rồi `git diff --exit-code ui/src/ipc/bindings.ts`, để binding luôn khớp với Rust.
  - Command khởi đầu: `get_app_info() -> AppInfo { version, os: String, drivers: Vec<DriverInfoView> }`, `get_app_settings()`, `set_app_settings(language: Option<String>, theme: Theme)`. `DriverInfoView { kind, display_name, default_port, capabilities: Vec<String> }`.
  - `AppState.engine` tạm thời là struct rỗng; Task 20 mới điền nội dung.
  - UI: `ui/src/i18n/format.ts` có `formatNumber` và `formatDuration` (dùng `Intl` theo ngôn ngữ đang chọn), dùng cho số dòng và thời gian chạy. Giá trị trong ô dữ liệu luôn hiển thị nguyên văn, không định dạng theo locale.
  - `tauri.conf.json`:
    - CSP `default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src ipc: http://ipc.localhost`.
    - `devtools` chỉ bật ở bản debug.
    - Khai báo bundle resource `resources/rds-ca-bundle.pem`.
  - `capabilities/default.json`: chỉ `core:default`, các command của app, `dialog:allow-open` và `dialog:allow-save` (`tauri-plugin-dialog`). Không có quyền `fs` tổng quát: mọi thao tác đọc/ghi file đều do command Rust làm, với đường dẫn lấy từ hộp thoại.
  - UI:
    - `ipc/client.ts`: hàm `call<T>(p: Promise<Result<T, IpcError>>): Promise<T>` ném ra `IpcErrorException`; hook `useErrorText()` dịch `code` theo khoá i18n `errors.<code>`, kèm `detail` nếu có.
    - `i18n/index.ts`: ngôn ngữ mặc định lấy từ `navigator.language` (`vi` thì dùng tiếng Việt, còn lại dùng tiếng Anh), sau đó ưu tiên `AppSettings.language` nếu người dùng đã chọn.
    - Theme theo `prefers-color-scheme`, có thể ghi đè bằng `AppSettings.theme`.
    - Layout của `AppShell` theo đúng sketch ở spec §14.2 (react-resizable-panels: cây bên trái, vùng tab bên phải, thanh trạng thái ở dưới).
  - `ui/scripts/check-i18n.ts`: so tập key (dạng phẳng) của `vi.json` và `en.json`, lệch thì exit 1. Chạy trong `pnpm test`.
  - ESLint rule `i18next/no-literal-string` (plugin `eslint-plugin-i18next`), chế độ `jsx-text-only`.

- [ ] **Step 1: Viết test**
  - Rust: `ipc_error_from_nc_error_keeps_code_params_detail`, `export_bindings` (đánh dấu `#[ignore]`, CI chạy riêng).
  - Vitest: `i18n_key_parity` (gọi logic của `check-i18n`), `error_text_uses_code_translation_and_appends_detail`.
- [ ] **Step 2:** Chạy `cargo test -p nc-app` và `pnpm -C ui test`. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement. Tải CA bundle bằng `scripts/update-rds-ca.sh` (`curl -fsSL https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem -o src-tauri/resources/rds-ca-bundle.pem`).
- [ ] **Step 4:** Chạy lại test → PASS. Chạy `pnpm -C ui tauri dev` → cửa sổ app hiện layout, đổi ngôn ngữ vi/en trong cài đặt thì giao diện đổi ngay.
- [ ] **Step 5:** Thêm job `frontend` vào CI (ubuntu: `pnpm install`, `tsc --noEmit`, `eslint`, `vitest`, kiểm tra binding). Thêm bước `cargo build -p nc-app` vào ma trận 3 OS. Commit `feat(app): tauri shell, typed ipc, logging, i18n`.

### Task 19: Profile và kết nối: command và UI

**Files:**
- Create: `src-tauri/src/commands/{profile,connections}.rs`
- Create: `ui/src/features/profile/*`, `ui/src/features/connections/{ConnectionTree,ConnectionForm,connectionsStore}.tsx|ts`

**Interfaces:**
- Consumes: `ProfileManager`, các repo, `ProfileDbSecretStore`, `split_uri_password`, `DriverRegistry::get().validate()`.
- Produces (command):
  - Profile:
    - `list_profiles() -> ProfilesView { profiles: Vec<ProfileMeta>, active: Option<ProfileId>, os_keychain_available: bool }`
    - `create_profile(name, protection: NewProtectionInput /*{ kind: "os" } | { kind: "passphrase", passphrase: String }*/)`
    - `rename_profile(id, name)`
    - `delete_profile(id)`
    - `open_profile(id, passphrase: Option<String>)`: đóng mọi session của profile cũ, mở profile mới, ghi `last_profile`.
  - Kết nối:
    - `list_connections() -> Vec<ConnectionView>`, với `ConnectionView { config: ConnectionConfig, secrets: SecretFlags { db_password: bool, ssh_password: bool, ssh_key_passphrase: bool, ssh_private_key: bool, tls_client_key: bool } }`.
    - `save_connection(input: ConnectionInput { config: ConnectionConfig, secrets: SecretsUpdate }) -> ConnectionView`, với `SecretsUpdate` có mỗi trường kiểu `SecretUpdate::{Keep, Set(String), Clear}`. Gọi `validate` trước khi lưu.
    - `duplicate_connection(id)`, `delete_connection(id)`.
    - `list_groups()`, `save_group(Group)`, `delete_group(id)`.
    - `parse_connection_uri(kind, uri) -> ParsedUri { config: ConnectionConfig, password: Option<String> }`: mật khẩu chỉ trả về để điền vào form ngay lúc người dùng vừa dán URI; nó không được lưu ở đâu cho đến khi `save_connection`.
  - UI:
    - `ProfileSwitcher` (dropdown ở thanh trên cùng).
    - Hộp thoại tạo profile; lựa chọn "khoá bằng mật khẩu" bị bắt buộc khi `os_keychain_available == false`, kèm dòng giải thích.
    - `UnlockDialog` (nhập master password).
    - `ConnectionTree`: nhóm lồng nhau, lọc nhanh, kéo thả kết nối giữa các nhóm, menu chuột phải (Mở, Sửa, Nhân bản, Xoá, Tạo nhóm), nhãn môi trường có màu lấy từ `envStyles` (Task 24).
    - `ConnectionForm`, chia tab Chung / SSH / TLS / Nâng cao:
      - Trường mật khẩu luôn để trống; nếu đã có mật khẩu lưu thì placeholder là "Đã lưu — để trống để giữ nguyên", kèm nút "Xoá mật khẩu đã lưu".
      - Dán URI vào thì tự điền form.
      - Host có đuôi `.rds.amazonaws.com` → hiện gợi ý bật `VerifyFull` và dùng CA bundle của RDS.
      - Prod mà TLS đang `Disable` hoặc `Prefer` → hiện cảnh báo.

- [ ] **Step 1: Viết test**
  - Rust (dùng `AppState` với `InMemoryKeyVault` và thư mục tạm): `save_connection_never_returns_secret_values` (serialize `ConnectionView` thành JSON → không chứa chuỗi mật khẩu); `secrets_update_keep_set_clear`; `open_profile_closes_previous_sessions`.
  - Vitest: `ConnectionForm_password_field_empty_and_shows_saved_hint`; `ConnectionForm_paste_uri_fills_fields`; `ConnectionForm_rds_host_suggests_verify_full`; `create_profile_forces_passphrase_when_keychain_unavailable`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test → PASS. Kiểm tra tay bằng `tauri dev`: tạo profile, tạo nhóm, tạo kết nối, khởi động lại app thì dữ liệu vẫn còn.
- [ ] **Step 5:** Commit `feat(app): profiles and connection management`.

### Task 20: Engine: mở kết nối, tunnel, host key, test connection, mất kết nối

**Files:**
- Create: `src-tauri/src/engine/{mod,sessions,host_keys}.rs`, `src-tauri/src/commands/session.rs`
- Create: `ui/src/features/connections/{TestConnectionPanel,HostKeyDialog}.tsx`

**Interfaces:**
- Consumes: `Tunnel` (Task 13), `DriverRegistry`, `SecretStore`, `KnownHostRepo`, `check_known`, `TlsMaterial::load`.
- Produces:
  - `engine/host_keys.rs`:
    - `AppHostKeyVerifier`, implement `HostKeyVerifier`:
      - Gọi `check_known` với dữ liệu trong `KnownHostRepo`.
      - `Match` → cho qua.
      - `Mismatch` → trả `Err(ssh.host_key_mismatch)` kèm param `expected` và `presented`.
      - `Unknown` → phát sự kiện `HostKeyPrompt { prompt_id, host, port, key_type, fingerprint }` qua trait `PromptSink` (tầng Tauri implement bằng `app.emit("host-key-prompt", …)`), rồi chờ câu trả lời qua `oneshot`, tối đa 120 s. Hết giờ được coi là từ chối.
      - Người dùng đồng ý → `KnownHostRepo::upsert`.
    - Command `answer_host_key(prompt_id, trust: bool)`.
  - `engine/sessions.rs`:
    - `Engine { connections: Mutex<HashMap<ConnectionId, Arc<OpenConnection>>>, editor_sessions: Mutex<HashMap<SessionId, Arc<Mutex<EditorSession>>>>, results: ResultStore /*Task 21*/ }`.
    - `OpenConnection { config, conn: Box<dyn Connection>, tunnel: Option<Tunnel> }`.
    - `ConnectionStatusView { conn_id: ConnectionId, server: ServerInfo, via_tunnel: bool, warnings: Vec<IpcError> }`. Thanh trạng thái hiển thị `server.product` + `server.version`.
    - `Engine::open(state_ctx, conn_id) -> NcResult<ConnectionStatusView>`:
      - Đọc bí mật từ store, nạp TLS.
      - Có SSH thì khởi động `Tunnel` (dùng `AppHostKeyVerifier`), rồi `driver.connect` với `tcp_override = tunnel.local_addr()`.
      - Bọc toàn bộ bằng `timeout(connect_secs)`.
    - `Engine::close(conn_id)`: đóng mọi editor session của kết nối, rồi đóng kết nối và tunnel.
    - `Engine::test(config, secrets_input) -> TestReport { steps: Vec<TestStep { step: TestStepKind /*SshConnect|SshHostKey|SshAuth|Tls|DbAuth|Ping*/, ok: bool, elapsed_ms: u64, error: Option<IpcError>, warnings: Vec<IpcError> }> }`:
      - Chạy lần lượt từng bước, dừng ở bước đầu tiên bị lỗi.
      - Bí mật lấy từ input, chỗ nào để `Keep` thì lấy bản đã lưu.
      - Không ghi gì vào profile, trừ việc thêm host key mà người dùng đã chọn tin cậy.
    - `EditorSession { id, conn_id, session: Box<dyn SqlSession>, canceller: Arc<dyn QueryCanceller>, manual_tx: bool }`. Hàm `open_editor_session(conn_id, database: Option<String>) -> SessionId` truyền `read_only` lấy từ config.
    - Mất kết nối:
      - Lỗi driver được nhận diện là mất kết nối (MySQL: lỗi IO hoặc `CR_SERVER_GONE`; Postgres: `Error::is_closed()`) → `execute` trả về `session.connection_lost`.
      - Engine đánh dấu session là `dead` và **không** tự chạy lại câu lệnh. Lần chạy sau sẽ mở session mới; nếu lúc trước đang có transaction thì trả về `session.reopened_transaction_lost` (hiện dưới dạng warning).
      - Pool metadata tự kết nối lại, vì pool của driver vốn đã làm việc này.
    - Theo dõi trạng thái tunnel: khi tunnel chuyển trạng thái thì phát sự kiện `connection-status { conn_id, status }`.
  - Command: `open_connection(id)`, `close_connection(id)`, `test_connection(input: ConnectionInput) -> TestReport`, `open_editor_session`, `close_editor_session`.
  - UI:
    - `TestConnectionPanel`: danh sách các bước, mỗi bước có ✓/✗, thời gian chạy và lỗi đã dịch; warning hiện màu vàng.
    - `HostKeyDialog`: hiện fingerprint SHA256, nút "Tin cậy" và "Huỷ".
    - Khi mismatch: hiện hộp thoại lỗi đỏ, không có nút tin cậy. Muốn thay host key, người dùng phải xoá bản cũ trong phần Cài đặt → Known hosts. Màn hình này nằm trong task này: liệt kê host key, có nút xoá, có nút import `~/.ssh/known_hosts`.

- [ ] **Step 1: Viết test** (Rust, dùng `FakeDriver` cho driver và một `FakeVerifierSink`)
  - `open_and_close_connection_with_fake_driver`.
  - `connect_timeout_maps_to_db_timeout`.
  - `test_connection_stops_at_first_failed_step`.
  - `unknown_host_key_prompt_trust_persists_known_host`, `prompt_timeout_counts_as_reject`, `mismatch_never_prompts`.
  - `lost_session_reports_and_does_not_rerun`: `FakeDriver.drop_connection_after(1)`. Lần chạy thứ hai → lỗi `session.connection_lost`, và `executed()` chỉ có đúng một câu. Lần chạy thứ ba → mở session mới và chạy được.
  - `read_only_flag_passed_to_session`.
  - Vitest: `HostKeyDialog_shows_fingerprint_and_answers`, `TestConnectionPanel_renders_failed_step_error`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test → PASS. Kiểm tra tay: kết nối tới MySQL container qua sshd container, thấy hộp thoại host key hiện ra.
- [ ] **Step 5:** Commit `feat(app): connection engine, tunnel wiring, host key prompts`.

### Task 21: Chạy query: tách câu lệnh, kiểm tra an toàn, bộ đệm, huỷ, transaction, lịch sử

**Files:** Create `src-tauri/src/engine/run.rs`, `src-tauri/src/commands/query.rs`

**Interfaces:**
- Consumes: `split`, `statement_at`, `utf16_to_byte`, `classify`, `evaluate`, `ResultBuffer`, `HistoryRepo`.
- Produces:
  - `RunMode::{All, Selection { start_utf16: u32, end_utf16: u32 }, AtCursor { offset_utf16: u32 }}`.
  - `run_script(session_id, script: String, mode: RunMode, confirm_token: Option<String>, on_event: Channel<RunEvent>) -> Result<RunOutcome, IpcError>`:
    1. Chọn câu lệnh cần chạy:
       - `All`: mọi span.
       - `Selection`: chỉ tách phần văn bản đã chọn.
       - `AtCursor`: một span duy nhất. Con trỏ không nằm trong câu nào → lỗi `run.no_statement`.
    2. Gọi `classify` rồi `evaluate` cho từng câu, với `env` và `read_only` của kết nối:
       - Có câu bị `Block` → trả `RunOutcome::Blocked { statement_index, code }` và không chạy câu nào.
       - Có câu cần xác nhận mà `confirm_token` không khớp → trả `RunOutcome::NeedsConfirmation { token, items: Vec<ConfirmItem { statement_index, sql_preview /*tối đa 500 ký tự*/, reason: ConfirmReasonView, type_name: Option<String> }> }`. Token là SHA-256 của `session_id`, script, mode và danh sách câu, dạng hex; token chỉ dùng được một lần.
    3. Chạy lần lượt từng câu:
       - Mỗi câu dùng một `ResultBuffer` mới, giới hạn theo hằng số mặc định.
       - Có `query_secs` thì bọc bằng `tokio::time::timeout`; hết giờ thì gọi `canceller.cancel()` và trả lỗi `run.timeout` cho câu đó.
       - Phát sự kiện `RunEvent::{StatementStarted { index }, StatementFinished { index, result: StatementResultView }}`.
       - Gặp lỗi thì dừng, trừ khi `continue_on_error` bật (lưu trong cài đặt profile, key `run.continue_on_error`, mặc định false).
    4. Ghi lịch sử cho từng câu: `HistoryEntry` gồm thời gian chạy, ok/lỗi, số dòng.
    5. Trả `RunOutcome::Completed { results: Vec<StatementResultView>, in_transaction: bool }`.
  - `StatementResultView::{Rows { result_id: ResultId, columns: Vec<ColumnMeta>, first_page: Vec<Vec<IpcValue>>, total_buffered: u64, has_more: bool, truncated: bool, elapsed_ms: u64, editable_table: Option<TableRef> }, Affected { rows: u64, last_insert_id: Option<u64>, elapsed_ms: u64 }, Error { error: IpcError, elapsed_ms: u64 }}`.
    - `editable_table` được đặt khi mọi cột cùng `source_table` và `table_keys` của bảng đó có PK hoặc unique key not-null nằm đủ trong tập cột của kết quả. Grid dựa vào trường này để bật chế độ sửa.
    - `first_page` có 500 dòng.
  - `ResultStore`: map `ResultId → (SessionId, BufferedResult)`; bị dọn khi đóng session hoặc gọi `release_result`.
  - `ConfirmReasonView` là bản IPC của `ConfirmReason` (Task 6): `{ kind: "prod_write" } | { kind: "dangerous", reason: DangerReason }`.
  - Command khác:
    - `fetch_page(result_id, offset: u64, limit: u32) -> Vec<Vec<IpcValue>>`.
    - `fetch_cell(result_id, row: u64, col: u32) -> IpcFullValue`, với `IpcFullValue::{Text(String), Bytes { base64: String, len: usize }, Value(IpcValue)}`: trả đầy đủ giá trị, tối đa 64 MB; vượt quá thì lỗi `run.cell_too_large`.
    - `release_result(result_id)`.
    - `cancel_query(session_id)`: dùng bản sao `Arc<dyn QueryCanceller>` đã cất riêng trong map của engine, **không** khoá `EditorSession`, vì `run_script` đang giữ khoá đó trong lúc query chạy.
    - `set_manual_transaction(session_id, on: bool)`: tắt chế độ này khi đang trong transaction → lỗi `session.in_transaction`.
    - `commit(session_id)`, `rollback(session_id)`.
    - `session_state(session_id) -> SessionStateView { in_transaction, manual_tx, database }`.
  - Chế độ transaction thủ công: trước câu đầu tiên của một lần chạy, nếu `manual_tx` bật và chưa trong transaction thì gọi `begin()`.

- [ ] **Step 1: Viết test** (với `FakeDriver`)
  - `run_all_executes_every_statement_in_order`.
  - `run_at_cursor_uses_utf16_offset`: script có tiếng Việt và emoji.
  - `run_selection_only_runs_selected_text`.
  - `run_blocked_when_read_only_and_nothing_executed`.
  - `run_needs_confirmation_on_prod_write_then_runs_with_token`.
  - `confirmation_token_single_use_and_bound_to_script`: sửa script thì token cũ không còn dùng được.
  - `run_stops_on_error_unless_continue_on_error`.
  - `run_timeout_cancels_and_reports`.
  - `run_truncates_result_and_flags_truncated`.
  - `editable_table_set_only_with_full_key`.
  - `history_recorded_per_statement_redacted`.
  - `manual_tx_begins_and_commit_rollback`.
  - `fetch_cell_returns_full_text_beyond_preview`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat(app): query execution pipeline with safety gate`.

### Task 22: Explorer và SQL editor

**Files:**
- Create: `src-tauri/src/commands/{explorer,tabs}.rs`
- Create: `ui/src/features/explorer/{ObjectTree,DdlViewer}.tsx`, `ui/src/features/sql-editor/{SqlEditorTab,completion,useAutosaveTabs}.tsx|ts`, `ui/src/app/{TabsHost,tabsStore}.tsx|ts`

**Interfaces:**
- Consumes: `SchemaIntrospector` (qua `Engine`), `run_script` và các command khác của Task 21, `TabRepo`.
- Produces:
  - Command:
    - `list_databases(conn_id)`, `list_schemas(conn_id, db)`, `list_objects(conn_id, scope)`, `list_columns(conn_id, table)`, `object_ddl(conn_id, obj)`, `completion_schema(conn_id, db, schema)`.
    - `save_tabs(tabs: Vec<EditorTab>)`, `load_tabs()`.
  - `tabsStore` (Zustand): `tabs: Tab[]`, với `Tab = { id, kind: "sql" | "table" | "ddl", title, connId, database?, content?, cursor?, table? }`; các action `open`, `close`, `activate`, `update`.
  - `ObjectTree`:
    - Nạp dữ liệu từng cấp khi người dùng mở ra (database → schema (PG) → nhóm loại đối tượng → đối tượng).
    - Bảng: double-click mở tab dữ liệu (Task 23).
    - Menu chuột phải: "Xem DDL", "Query mới tại đây", "Copy tên".
  - `SqlEditorTab`:
    - CodeMirror 6, dùng dialect `MySQL` hoặc `PostgreSQL` của `@codemirror/lang-sql` tuỳ kết nối.
    - Autocomplete lấy schema từ `completion_schema` (cache theo `connId:db` bằng TanStack Query, hết hạn sau 5 phút, có nút làm mới).
    - Format bằng `sql-formatter` (language `mysql` hoặc `postgresql`).
    - Phím tắt trong editor:
      - ⌘/Ctrl+↵: chạy câu tại con trỏ, hoặc chạy vùng chọn nếu đang chọn.
      - ⌘/Ctrl+⇧+↵: chạy toàn bộ.
      - ⌘/Ctrl+⇧+F: format.
      - Esc khi đang chạy: huỷ.
    - Phím tắt toàn app (đặt trong `AppShell`):
      - ⌘/Ctrl+T: tab query mới cho kết nối đang chọn.
      - ⌘/Ctrl+W: đóng tab.
      - ⌘/Ctrl+P: tìm nhanh đối tượng (lọc trên những gì `ObjectTree` đã nạp, cộng tên bảng trong `completion_schema`).
    - Offset gửi xuống là offset của CodeMirror (đơn vị UTF-16), dùng trực tiếp, không quy đổi.
    - Thanh trên cùng: nhãn môi trường, tên kết nối, chọn database, nút Chạy và Dừng, nút bật chế độ transaction thủ công kèm Commit/Rollback.
    - Panel kết quả là các tab "Kết quả N", "Thông báo", "Lịch sử" (Task 25).
  - `useAutosaveTabs`: debounce 3000 ms → `save_tabs`; lắng nghe sự kiện đóng cửa sổ của Tauri để flush ngay. Khi khởi động: `load_tabs` → khôi phục các tab.

- [ ] **Step 1: Viết test**
  - Vitest: `tabsStore_open_close_activate`; `autosave_debounces_3s_and_flushes_on_close` (fake timers); `completion_builds_schema_map`; `run_shortcut_sends_cursor_offset_in_utf16`.
  - Rust: `list_objects_command_maps_errors` (với `FakeDriver`).
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test → PASS. Kiểm tra tay với MySQL và Postgres container: duyệt cây đối tượng, xem DDL, gõ query có autocomplete, chạy câu tại con trỏ, huỷ `SLEEP(30)`, tắt app bằng kill rồi mở lại thì tab vẫn còn.
- [ ] **Step 5:** Commit `feat(ui): explorer and sql editor`.

### Task 23: Grid kết quả, xem dữ liệu bảng, sửa dữ liệu, export

**Files:**
- Create: `src-tauri/src/engine/data.rs`, `src-tauri/src/commands/{data,export}.rs`
- Create: `ui/src/features/grid/{ResultGrid,cellContent,exportMenu}.tsx|ts`, `ui/src/features/table-data/{TableDataTab,editState,FilterBar}.tsx|ts`

**Interfaces:**
- Consumes: `build_paged_select`, `plan_edits`, `evaluate`, `ResultStore`, `fetch_page`, `fetch_cell`.
- Produces:
  - Command:
    - `open_table_page(conn_id, table: TableRef, req: PageRequest) -> TablePage { columns, rows: Vec<Vec<IpcValue>>, keys: TableKeys, has_more: bool }`:
      - Dùng một **data session** riêng cho mỗi kết nối, mở lần đầu khi cần, có áp dụng `read_only` của kết nối, và được giữ trong `OpenConnection`.
      - Lấy `limit + 1` dòng để biết còn trang sau hay không.
    - `count_rows(conn_id, table, filters) -> u64`: chỉ chạy khi người dùng bấm nút đếm.
    - `preview_edits(conn_id, table, edits: Vec<RowEdit>) -> Vec<String>`.
    - `apply_edits(conn_id, table, edits, confirm_token: Option<String>) -> ApplyOutcome::{Applied { statements: u32 }, NeedsConfirmation { token, items }, Blocked { code }}`:
      - Kiểm tra an toàn: `classify` từng câu đã sinh, rồi `evaluate` theo cùng quy tắc như Task 21. Câu `UPDATE` có `WHERE` là `Write`, nên trên Prod sẽ cần xác nhận.
      - Chạy trên một session tạm: `begin`, chạy từng câu, kiểm tra `affected == expect_affected`; có câu sai thì `rollback` và trả lỗi `edit.affected_rows_mismatch` kèm param `statement`, `expected`, `actual`; không có lỗi thì `commit`.
    - `export_result(result_id, format: ExportFormat::{Csv, Json}, path: String) -> u64` (số dòng đã ghi):
      - CSV theo RFC 4180, có header, UTF-8 có BOM để Excel đọc đúng tiếng Việt; giá trị lấy từ `to_display_string`, `NULL` ghi thành ô trống.
      - JSON là mảng các object.
      - Ghi ra file tạm rồi rename.
      - Đường dẫn lấy từ hộp thoại lưu file của `tauri-plugin-dialog`.
  - `cellContent.ts`: `toGridCell(v: IpcValue): GridCell`:
    - `Null` → chữ `NULL` màu xám.
    - `TextPreview` / `BytesPreview` → hiện preview kèm dấu "…" và độ dài; double-click gọi `fetch_cell` rồi mở trình xem.
    - `Json` → text; `Bool` → checkbox chỉ đọc.
  - `ResultGrid` (Glide Data Grid):
    - Khi cuộn tới vùng chưa có dữ liệu thì gọi `fetch_page` theo từng block 500 dòng.
    - Copy được ô, dòng (TSV) hoặc dạng `INSERT` (sinh phía client từ tên cột và `toSqlLiteral`; chỉ dùng cho clipboard, không bao giờ đem đi chạy).
    - Có menu export.
  - `editState.ts` (reducer thuần): `PendingEdits { updates: Map<rowKey, Map<col, IpcValue>>, inserts: Row[], deletes: Set<rowKey> }`; các action `edit`, `insertRow`, `deleteRow`, `revert`, `clear`; `toRowEdits(keys, original): RowEdit[]`.
  - `TableDataTab`:
    - `FilterBar` cho filter từng cột, sort và ô nhập `WHERE` tự do.
    - Các nút Áp dụng (mở hộp thoại xem trước SQL, rồi xác nhận an toàn nếu cần), Huỷ thay đổi và Đếm dòng.
    - Ô đã sửa có nền vàng nhạt; dòng mới có nền xanh; dòng bị xoá có nét gạch ngang.
    - Bảng không có khoá → chế độ chỉ đọc, kèm banner giải thích.
  - Kết quả của editor có `editable_table` cũng dùng cùng cơ chế sửa này.

- [ ] **Step 1: Viết test**
  - Rust (`FakeDriver`): `apply_edits_commits_on_success`; `apply_edits_rolls_back_on_affected_mismatch`; `apply_edits_needs_confirmation_on_prod`; `apply_edits_blocked_when_read_only`; `export_csv_bom_header_nulls_and_quotes`; `export_json_types`; `open_table_page_has_more_uses_limit_plus_one`.
  - Rust (integration, MySQL và PG): `edit_roundtrip_update_insert_delete`.
  - Vitest: `editState_edit_revert_insert_delete`; `toRowEdits_uses_original_key_values` (sửa chính cột khoá → `WHERE` vẫn dùng giá trị khoá cũ); `toGridCell_preview_variants`; `copy_as_insert_quotes_values`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test → PASS. Kiểm tra tay: mở bảng 1 triệu dòng (seed bằng `scripts/seed-1m.sql`, tạo trong task này cho cả MySQL và PG): trang đầu hiện dưới 1 s, cuộn mượt; sửa một ô rồi áp dụng; export CSV rồi mở bằng Excel/LibreOffice thấy tiếng Việt hiển thị đúng.
- [ ] **Step 5:** Commit `feat(ui): result grid, table data editing, export`.

### Task 24: Giao diện an toàn cho production

**Files:** Create `ui/src/features/safety/{ConfirmDialog,envStyles}.tsx|ts`; Modify `SqlEditorTab.tsx`, `TableDataTab.tsx`, `ConnectionTree.tsx`, `TabsHost.tsx`, `StatusBar.tsx`

**Interfaces:**
- Consumes: `RunOutcome::NeedsConfirmation` / `Blocked`, `ApplyOutcome`.
- Produces:
  - `envStyles(env: Environment): { color: string; label: string /*khoá i18n*/; border: string }`: Prod màu đỏ, Staging màu cam, Dev màu xanh lá, Other màu xám.
  - Viền màu theo môi trường ở tab, header của editor, thanh trạng thái và nhãn trong cây kết nối (spec §10).
  - Tiêu đề cửa sổ có thêm `[PROD]` khi tab đang mở thuộc kết nối Prod.
  - `ConfirmDialog({ items, onConfirm, onCancel })`:
    - Hiện tên kết nối, môi trường, và từng câu kèm lý do đã dịch.
    - Item có `type_name` → nút xác nhận chỉ bật khi người dùng gõ đúng tên (phân biệt hoa thường).
    - Focus mặc định nằm ở nút Huỷ.
    - Enter không tự động xác nhận.
  - `Blocked` hiện toast lỗi `safety.read_only_blocked` kèm số thứ tự câu bị chặn.

- [ ] **Step 1: Viết test (Vitest)**
  - `confirm_dialog_requires_exact_type_name`.
  - `confirm_dialog_default_focus_is_cancel_and_enter_does_not_confirm`.
  - `envStyles_prod_is_red`.
  - `editor_shows_prod_badge_and_window_title`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test → PASS. Kiểm tra tay: đánh dấu một kết nối là Prod rồi chạy `UPDATE` → hộp thoại hiện ra; chạy `DROP TABLE x` → bắt buộc gõ `x`; với kết nối chỉ đọc, chạy `DELETE` → bị chặn.
- [ ] **Step 5:** Commit `feat(ui): production safety indicators and confirmations`.

### Task 25: Query đã lưu và lịch sử

**Files:** Create `src-tauri/src/commands/{saved,history}.rs`, `ui/src/features/saved-queries/SavedQueriesPanel.tsx`, `ui/src/features/history/HistoryPanel.tsx`

**Interfaces:**
- Consumes: `SavedQueryRepo`, `HistoryRepo`, `ProfileSettingsRepo`.
- Produces:
  - Command: `list_saved_queries(conn_id: Option<ConnectionId>)`, `save_query(SavedQuery)`, `delete_saved_query(id)`, `search_history(text, limit)`, `clear_history()`, `get_history_enabled()`, `set_history_enabled(bool)`.
  - UI:
    - Lưu query từ editor bằng ⌘/Ctrl+S (hỏi tên ở lần lưu đầu tiên).
    - Panel "Query đã lưu" trong cây bên trái, nằm dưới mỗi kết nối.
    - Tab "Lịch sử" trong panel kết quả: tìm kiếm, click để chèn vào editor, xoá toàn bộ lịch sử.
    - Công tắc bật/tắt lịch sử trong phần cài đặt của profile.

- [ ] **Step 1: Viết test**
  - Rust: `history_toggle_command_roundtrip`.
  - Vitest: `history_panel_search_and_insert`, `save_query_prompts_name_first_time_only`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test. Kết quả mong đợi: PASS.
- [ ] **Step 5:** Commit `feat: saved queries and history`.

### Task 26: Giao diện export và import profile

**Files:** Create `src-tauri/src/commands/transfer.rs`, `ui/src/features/profile-transfer/{ExportDialog,ImportDialog}.tsx`

**Interfaces:**
- Consumes: `export_profile`, `read_bundle`, `preview_import`, `apply_import`, `ProfileManager::create`.
- Produces:
  - Command:
    - `export_profile(opts: ExportOptions, passphrase: String, path: String) -> u32` (số kết nối đã xuất).
    - `read_import(path, passphrase) -> ImportSession { token: String, profile_name: String, preview: ImportPreview }`. Bundle đã giải mã được giữ trong bộ nhớ, đánh dấu bằng `token`, hết hạn sau 10 phút. Bundle bị zeroize khi hết hạn hoặc sau khi `apply` chạy xong.
    - `apply_import(token, target: ImportTargetInput::{NewProfile { name, protection }, Current}, resolutions: HashMap<ConnectionId, ConflictResolution>) -> ImportReport`.
    - Trên UI, phần mở rộng `.ncprofile` là mặc định của hộp thoại lưu và mở file.
  - `ExportDialog`:
    - Chọn kết nối (mặc định chọn tất cả) và các tuỳ chọn, giá trị mặc định đúng như spec §11.4.
    - Nhập passphrase hai lần, có thanh đo độ mạnh (zxcvbn-ts), chặn khi dưới 12 ký tự hoặc hai lần nhập không khớp.
    - Có nhắc người dùng gửi passphrase qua một kênh khác với kênh gửi file.
  - `ImportDialog`:
    - Chọn file, nhập passphrase.
    - Bảng xem trước: kết nối nào trùng thì có dropdown Bỏ qua / Ghi đè / Tạo bản sao, kèm nút "Áp dụng cho tất cả".
    - Chọn import thành profile mới hoặc vào profile hiện tại.
    - Kết nối có `missing_ssh_key_path` mang nhãn ⚠ và có nút mở form để chọn lại file key.
  - Mục "Sao lưu profile" trong phần cài đặt: nhắc người dùng export định kỳ (spec §11.3).

- [ ] **Step 1: Viết test**
  - Rust: `read_import_token_expires`; `apply_import_new_profile_creates_and_imports`; `import_session_zeroized_after_apply` (kiểm tra token không còn dùng lại được).
  - Vitest: `export_dialog_blocks_short_or_mismatched_passphrase`; `import_dialog_apply_all_resolution`.
- [ ] **Step 2:** Chạy test. Kết quả mong đợi: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Chạy test → PASS. Kiểm tra tay: export trên máy macOS, import trên máy Windows hoặc VM Linux, kết nối được ngay mà không phải nhập lại mật khẩu.
- [ ] **Step 5:** Commit `feat(ui): profile export/import`.

### Task 27: E2E, đóng gói, ký số, tài liệu cài đặt và checklist nghiệm thu

**Files:**
- Create: `ui/wdio.conf.ts`, `ui/e2e/{profile.e2e.ts,query.e2e.ts}`, `.github/workflows/release.yml`, `docs/INSTALL.md`, `docs/acceptance/phase-1.md`
- Modify: `.github/workflows/ci.yml`, `src-tauri/tauri.conf.json` (cấu hình bundle)

**Interfaces:**
- Consumes: toàn bộ app.
- Produces:
  - E2E (WebdriverIO + `tauri-driver`, chạy trên ubuntu và windows):
    - Môi trường: DB cài bằng `ankane/setup-mysql@v1` (bản 8.0) và `ankane/setup-postgres@v1` (bản 16).
    - Biến `NC_DATA_DIR` trỏ tới thư mục tạm, để mỗi lần chạy có dữ liệu sạch. `AppPaths` phải ưu tiên biến môi trường này; phần đọc biến được thêm trong task này.
    - `profile.e2e.ts`: tạo profile, tạo kết nối, export rồi xoá profile, import lại, rồi kết nối được.
    - `query.e2e.ts`: chạy `SELECT`, sửa một ô và áp dụng, rồi kiểm tra lại bằng query. Kết nối Prod chỉ đọc thì `DELETE` bị chặn.
    - Trên Linux, kết nối dùng vault passphrase vì runner không có Secret Service. Nhờ vậy E2E kiểm tra luôn đường dự phòng này.
  - `release.yml` (chạy khi push tag `v*`): `tauri-action` build cho macOS universal (`.dmg`), Windows (`.msi`), Linux (`.AppImage` và `.deb`).
    - Ký macOS: import chứng chỉ tự ký từ secret `MACOS_CERT_P12_BASE64` và `MACOS_CERT_PASSWORD` vào một keychain tạm, rồi đặt `APPLE_SIGNING_IDENTITY` bằng tên chứng chỉ đó. Không cấu hình notarize.
    - Windows: không ký.
  - `docs/INSTALL.md`, viết bằng tiếng Việt:
    - Cách tạo chứng chỉ code-signing tự ký bằng Keychain Access (một lần, do người giữ repo làm) và đưa nó vào secret của CI.
    - Mở app trên macOS 15 qua System Settings → Privacy & Security → "Open Anyway", hoặc chạy `xattr -dr com.apple.quarantine /Applications/Navichicken.app`.
    - Trên Windows: SmartScreen → "More info" → "Run anyway".
    - Trên Linux: `chmod +x` file AppImage, hoặc cài file `.deb`. Nếu máy không có Secret Service thì app sẽ hỏi master password.
  - `docs/acceptance/phase-1.md`: checklist thủ công đúng theo phần nghiệm thu Phase 1 trong spec §15 (cột macOS/Windows/Linux, mỗi ô ghi ✓/✗):
    - Kết nối RDS MySQL và Postgres thật qua mạng zero trust, có thêm lần chạy với `VerifyFull`.
    - Mở bảng 1 triệu dòng: trang đầu < 1 s, cuộn mượt.
    - Huỷ query chạy 60 s.
    - Export rồi import profile giữa hai máy.
    - Grep thư mục dữ liệu app và thư mục log để tìm mật khẩu test, kết quả phải là 0.
    - `DELETE` bị chặn trên kết nối Prod chỉ đọc.
    - Linux không có Secret Service vẫn chạy được.
    - Kill app khi đang soạn query, mở lại thì tab vẫn còn.

- [ ] **Step 1:** Viết các E2E spec ở trên, rồi chạy `pnpm -C ui e2e` trên Linux. Kết quả mong đợi: FAIL trước khi wire `NC_DATA_DIR`.
- [ ] **Step 2:** Implement phần đọc `NC_DATA_DIR` trong `AppPaths` (kèm unit test `app_paths_respects_nc_data_dir`) và cấu hình wdio.
- [ ] **Step 3:** Chạy `pnpm -C ui e2e`. Kết quả mong đợi: PASS. Thêm job `e2e` cho ubuntu và windows vào `ci.yml`.
- [ ] **Step 4:** Đẩy một tag thử (`v0.1.0-rc.1`) lên nhánh thử, rồi kiểm tra: `release.yml` sinh đủ 4 loại file; trên macOS, cài bản rc.1 rồi bản rc.2 thì Keychain không hỏi lại quyền.
- [ ] **Step 5:** Commit `chore: e2e, release packaging, install guide, acceptance checklist`.

---

## Ánh xạ spec → task

| Spec | Task |
|---|---|
| §5 Kiến trúc, workspace | 1, 4, 18 |
| §6 Driver, registry, FakeDriver | 4, 14–17 |
| §7 Value, bộ đệm kết quả | 3, 4, 21 |
| §8.1–8.2 Cấu hình kết nối, URI, TLS, RDS, unix socket | 2, 8, 14, 16, 19 |
| §8.3 SSH tunnel, known hosts | 12, 13, 20 |
| §8.4 Phiên, huỷ query, mất kết nối, test connection | 14, 16, 20, 21 |
| §9 Thực thi query, lịch sử, tự lưu tab | 5, 21, 22, 25 |
| §9.1 Sửa dữ liệu trong grid | 7, 23 |
| §10 An toàn production | 6, 21, 23, 24 |
| §11 Profile, SQLCipher, vault, export/import | 8–11, 19, 26 |
| §12 Bảo mật (CSP, capabilities, log, cargo-deny) | 1, 7, 18 |
| §13 Đa ngôn ngữ | 18 (dùng xuyên suốt các task UI) |
| §14 Frontend, bố cục, IPC | 18–26 |
| §15 Nghiệm thu Phase 1 | 27 |
| §16 Chiến lược test | Tất cả; 11 (coverage), 12 (integration), 27 (E2E) |
| §17 Build, phân phối, ký số | 1, 18, 27 |
