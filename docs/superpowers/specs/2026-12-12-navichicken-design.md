# Navichicken — Thiết kế ứng dụng Database Client

- **Ngày:** 2026-12-12
- **Trạng thái:** Đã duyệt (2026-12-12)
- **Tên mã:** `navichicken` (tên hiển thị sẽ chốt sau)

Ghi chú về nguồn gốc quyết định: các mục ghi **[Người dùng]** là do người dùng đã chốt; các mục ghi **[Đề xuất]** là lựa chọn của người viết spec, người dùng có thể sửa khi đọc. Mục không ghi gì là hệ quả trực tiếp của các quyết định trên.

---

## 1. Mục đích

Một ứng dụng desktop quản lý database kiểu Navicat, dùng hằng ngày để làm việc với **nhiều loại datasource cùng lúc**: MySQL, PostgreSQL (kể cả AWS RDS), MongoDB, Redis. Người dùng chính là tác giả; ứng dụng sẽ được chia sẻ cho **vài thành viên trong team** **[Người dùng]**. Đây là công cụ nội bộ, không phải sản phẩm thương mại.

Người dùng cần **đủ bộ tính năng** của một DB client chuyên nghiệp: duyệt/quản lý đối tượng, chạy query, sửa dữ liệu, so sánh cấu trúc (compare schema), clone DB, SSH tunnel và các cách kết nối khác **[Người dùng]**. Làm theo phase, mỗi phase phải ra một bản dùng thật được **[Người dùng]**.

### Thành công trông như thế nào

- Người dùng bỏ được công cụ đang dùng cho MySQL/Postgres ngay sau Phase 1, và cho Redis/Mongo sau Phase 2.
- Gửi một file profile cho đồng nghiệp, đồng nghiệp import và kết nối được ngay mà mật khẩu không bao giờ nằm ở dạng đọc được trên đường đi.
- Không bao giờ có sự cố "lỡ tay chạy lệnh phá hoại trên production" vì công cụ.

## 2. Mục tiêu, ngoài phạm vi, điều cấm

### Mục tiêu
1. Kết nối MySQL, PostgreSQL, Redis, MongoDB; kiến trúc cho phép thêm datasource mới bằng cách viết thêm một driver crate, không sửa lõi.
2. Kết nối trực tiếp, qua SSH tunnel, TLS/SSL; hỗ trợ RDS.
3. Quản lý database: duyệt đối tượng, query, sửa dữ liệu, thiết kế bảng, import/export dữ liệu.
4. So sánh cấu trúc giữa hai database và sinh script đồng bộ.
5. Clone database (cấu trúc + dữ liệu).
6. Dữ liệu tổ chức theo **profile**; export/import profile giữa các máy, có mã hoá.
7. Đa ngôn ngữ (Tiếng Việt, English).
8. Kiến trúc rõ ràng, có unit test.

### Ngoài phạm vi (không làm)
- Giao diện Material Design **[Người dùng: không bắt buộc, chỉ cần rõ ràng, ổn định]**.
- Tài khoản người dùng, server đồng bộ, cloud sync, license.
- Phiên bản web / mobile.
- HTTP tunnel kiểu PHP của Navicat **[Đề xuất: ít dùng, rủi ro bảo mật cao]**.
- Telemetry / gửi dữ liệu sử dụng ra ngoài.

### Điều cấm (dù chạy được vẫn coi là thất bại)
- Mật khẩu, private key, passphrase xuất hiện dạng plaintext ở bất kỳ đâu: file cấu hình, log, file export, bộ nhớ frontend, thông báo lỗi.
- Có đường export profile **không** mã hoá.
- Chạy lệnh ghi/xoá trên kết nối production mà không có bước xác nhận rõ ràng.
- UI bị treo khi query chậm hoặc kết quả lớn.
- Mất nội dung query đang soạn khi app crash hoặc bị tắt.

## 3. Ràng buộc

- Lõi viết bằng **Rust** **[Người dùng]**.
- Giao diện dùng **Tauri 2**, frontend web **[Người dùng chọn phương án A]**.
- Hỗ trợ đầy đủ **macOS** (Apple Silicon + Intel), **Windows** và **Linux**: team có người dùng cả ba **[Người dùng]**. Mỗi phase phải build và test trên cả ba nền tảng.
- **Chưa có Apple Developer ID** **[Người dùng]**: bản macOS không được notarize (xem mục 17).
- Team vào database production qua **mạng zero trust**: client zero trust chạy trên máy, app chỉ kết nối trực tiếp bằng host/user/password **[Người dùng]**.
- Không có backend/server riêng: mọi thứ chạy local trên máy người dùng.

## 4. Các phương án đã cân nhắc

| Phương án | Ưu | Nhược | Kết luận |
|---|---|---|---|
| **A. Tauri 2: lõi Rust + frontend web** | Có sẵn trình soạn SQL (CodeMirror), data grid ảo hoá cho dữ liệu lớn, gõ tiếng Việt ổn định; lõi Rust vẫn chứa toàn bộ logic quan trọng | Hai ngôn ngữ (Rust + TypeScript); webview tốn RAM hơn chút; phải truyền kết quả theo trang qua IPC | **Được chọn** |
| B. Thuần Rust với egui | Một ngôn ngữ, nhẹ, một file binary | Phải tự làm SQL editor có autocomplete và grid sửa được: tốn công tương đương cả Phase 1; khó làm đẹp | Loại: chậm ra tính năng |
| C. Thuần Rust với GPUI + gpui-component | Hiệu năng cao, có sẵn editor/table | API chưa ổn định, tài liệu ít, mạnh nhất trên macOS | Loại: mâu thuẫn tiêu chí "chạy ổn định" |

Lý do chọn A: tiêu chí là "rõ ràng, chạy ổn định" và cần nhiều tính năng. Toàn bộ phần quan trọng (kết nối, bảo mật, compare, clone) là Rust và test bằng Rust; frontend chỉ là lớp hiển thị mỏng gọi xuống lõi qua các command có kiểu rõ ràng. Muốn đổi sang UI thuần Rust sau này chỉ phải viết lại lớp này.

---

## 5. Kiến trúc tổng thể

### 5.1 Sơ đồ container

```mermaid
flowchart LR
  subgraph App["Navichicken (một process Tauri)"]
    UI["Frontend (WebView)<br/>React + TypeScript"]
    CMD["nc-app<br/>Tauri commands, events, jobs"]
    CORE["Lõi Rust<br/>nc-core, nc-profile, nc-secrets,<br/>nc-tunnel, nc-diff, nc-transfer"]
    DRV["Drivers<br/>mysql / postgres / redis / mongo"]
    UI -- "invoke (typed) / events" --> CMD
    CMD --> CORE
    CORE --> DRV
  end
  KC[("OS Keychain<br/>macOS Keychain / Win Credential Manager / Secret Service")]
  FS[("App data dir<br/>profile.db (SQLite), logs")]
  SSH["SSH bastion"]
  DB[("MySQL / Postgres / RDS<br/>Redis / Mongo")]
  CORE --> KC
  CORE --> FS
  DRV -- "TCP/TLS trực tiếp" --> DB
  DRV -- "qua tunnel local 127.0.0.1" --> SSH --> DB
```

### 5.2 Nguyên tắc kiến trúc

1. **Lõi không biết về UI.** Các crate lõi không phụ thuộc Tauri. `nc-app` là lớp adapter duy nhất chạm vào Tauri.
2. **Driver cắm vào qua trait.** Lõi chỉ làm việc với trait (`Driver`, `Connection`, các trait theo khả năng). Mỗi datasource là một crate riêng, đăng ký vào `DriverRegistry`.
3. **Theo khả năng (capability), không theo tên DB.** UI hỏi driver "có hỗ trợ X không" để bật/tắt tính năng, không viết `if kind == MySql` rải rác.
4. **Bí mật không rời khỏi Rust.** Frontend không bao giờ nhận lại mật khẩu đã lưu; chỉ biết "đã có mật khẩu" (`has_secret: true`).
5. **Mọi thao tác DB là async** trên tokio; thao tác dài (compare, clone, export, import) chạy dạng **job** có tiến độ và huỷ được.

### 5.3 Cấu trúc workspace

```
navichicken/
├── Cargo.toml                  # workspace
├── crates/
│   ├── nc-core/                # domain types, traits, lỗi, registry, statement classifier
│   ├── nc-secrets/             # KeyVault (OS keychain / master password / in-memory) + SecretStore trait
│   ├── nc-profile/             # lưu trữ profile (SQLite), export/import mã hoá
│   ├── nc-tunnel/              # SSH tunnel (russh), known_hosts
│   ├── nc-diff/                # mô hình schema chuẩn hoá + engine so sánh
│   ├── nc-transfer/            # clone / chuyển dữ liệu / import-export dữ liệu
│   ├── nc-driver-mysql/
│   ├── nc-driver-postgres/
│   ├── nc-driver-redis/
│   ├── nc-driver-mongo/
│   └── nc-testkit/             # tiện ích test: testcontainers, fixtures, fake driver
├── src-tauri/                  # crate nc-app: Tauri commands, state, jobs, events
├── ui/                         # frontend React + TS + Vite
│   ├── src/
│   │   ├── app/                # shell, layout, routing tab
│   │   ├── features/           # connections, explorer, sql-editor, grid, redis, mongo, diff, transfer, profile
│   │   ├── components/         # UI dùng chung
│   │   ├── ipc/                # binding sinh tự động từ Rust (tauri-specta)
│   │   └── i18n/               # vi.json, en.json
└── docs/
```

Quan hệ phụ thuộc (mũi tên = "phụ thuộc vào"):

```mermaid
flowchart TD
  app[nc-app / src-tauri] --> profile[nc-profile]
  app --> transfer[nc-transfer]
  app --> diff[nc-diff]
  app --> tunnel[nc-tunnel]
  app --> drivers[nc-driver-*]
  drivers --> core[nc-core]
  transfer --> core
  diff --> core
  profile --> secrets[nc-secrets]
  profile --> core
  tunnel --> core
  secrets --> core
```

Driver crate **không** phụ thuộc lẫn nhau, không phụ thuộc `nc-app`. `nc-diff` và `nc-transfer` chỉ dùng trait từ `nc-core`, không import driver cụ thể.

---

## 6. Mô hình driver

### 6.1 Các trait chính (phác thảo, builder được điều chỉnh chi tiết)

```rust
pub enum DataSourceKind { MySql, Postgres, Redis, Mongo /* mở rộng sau */ }

pub enum Paradigm { Sql, KeyValue, Document }

bitflags! {
    pub struct Capabilities: u64 {
        const QUERY           = 1 << 0;  // chạy câu lệnh tuỳ ý
        const BROWSE          = 1 << 1;  // cây đối tượng
        const EDIT_DATA       = 1 << 2;  // sửa dữ liệu trong grid
        const DDL             = 1 << 3;  // thiết kế bảng, sinh DDL
        const SCHEMA_DIFF     = 1 << 4;  // tham gia compare schema
        const CLONE           = 1 << 5;
        const TRANSACTIONS    = 1 << 6;
        const CANCEL_QUERY    = 1 << 7;
        const READ_ONLY_GUARD = 1 << 8;  // cưỡng chế chỉ đọc ở phía server
    }
}

pub struct DriverInfo {
    pub kind: DataSourceKind,
    pub display_name: &'static str,
    pub default_port: u16,
    pub paradigm: Paradigm,
    pub capabilities: Capabilities,
}

#[async_trait]
pub trait Driver: Send + Sync {
    fn info(&self) -> &DriverInfo;
    /// Kiểm tra cấu hình trước khi lưu (thiếu host, port sai, option không hợp lệ...).
    fn validate(&self, cfg: &ConnectionConfig) -> Result<(), ConfigError>;
    /// `endpoint` đã được thay bằng địa chỉ tunnel local nếu dùng SSH.
    async fn connect(&self, params: ConnectParams) -> Result<Box<dyn Connection>, NcError>;
}

#[async_trait]
pub trait Connection: Send + Sync {
    async fn ping(&self) -> Result<Duration, NcError>;
    async fn server_info(&self) -> Result<ServerInfo, NcError>;
    async fn close(&self);
    fn as_sql(&self) -> Option<&dyn SqlConnection> { None }
    fn as_key_value(&self) -> Option<&dyn KeyValueConnection> { None }
    fn as_document(&self) -> Option<&dyn DocumentConnection> { None }
}

#[async_trait]
pub trait SqlConnection: Send + Sync {
    fn dialect(&self) -> &dyn SqlDialect;
    fn introspector(&self) -> &dyn SchemaIntrospector;
    /// Mỗi tab editor có một session riêng (giữ USE db, biến session, transaction).
    async fn open_session(&self) -> Result<Box<dyn SqlSession>, NcError>;
}

#[async_trait]
pub trait SqlSession: Send + Sync {
    async fn execute(&mut self, sql: &str, opts: ExecOptions) -> Result<ExecStream, NcError>;
    fn cancel_handle(&self) -> CancelHandle;
    async fn begin(&mut self) -> Result<(), NcError>;
    async fn commit(&mut self) -> Result<(), NcError>;
    async fn rollback(&mut self) -> Result<(), NcError>;
}

pub trait SqlDialect: Send + Sync {
    fn quote_ident(&self, ident: &str) -> String;
    fn split_statements(&self, script: &str) -> Vec<StatementSpan>; // xử lý DELIMITER, $$, comment, string
    fn classify(&self, stmt: &str) -> StatementKind;                // Read / Write / Ddl / Dangerous{reason}
    fn render_changes(&self, diff: &SchemaDiff, opts: &DdlOptions) -> Vec<String>;
    fn render_create(&self, obj: &SchemaObject) -> String;
}

#[async_trait]
pub trait SchemaIntrospector: Send + Sync {
    async fn list_databases(&self) -> Result<Vec<String>, NcError>;
    async fn list_objects(&self, scope: &ObjectScope) -> Result<Vec<ObjectRef>, NcError>;
    async fn describe(&self, obj: &ObjectRef) -> Result<SchemaObject, NcError>;
    async fn load_model(&self, scope: &ObjectScope) -> Result<SchemaModel, NcError>; // cho compare/clone
}

// KeyValueConnection (Redis) và DocumentConnection (Mongo) được định nghĩa ở Phase 2.
```

### 6.2 Thêm một datasource mới

- **Cùng paradigm SQL** (ví dụ SQLite, SQL Server, ClickHouse): tạo crate `nc-driver-xxx`, implement `Driver` + `Connection` + `SqlConnection` + `SqlDialect` + `SchemaIntrospector`, đăng ký một dòng trong registry. Toàn bộ UI SQL (editor, grid, explorer, compare nếu có `SCHEMA_DIFF`) chạy được ngay.
- **Paradigm mới** (ví dụ Elasticsearch): thêm trait paradigm trong `nc-core` + một feature module trong frontend.

Builder phải viết một `FakeDriver` trong `nc-testkit` implement đầy đủ trait SQL; đây vừa là test double, vừa là bằng chứng rằng lõi không phụ thuộc driver cụ thể.

### 6.3 Thư viện driver **[Đề xuất]**

| Datasource | Crate | Lý do |
|---|---|---|
| MySQL / MariaDB / RDS MySQL / Aurora MySQL | `mysql_async` | Hỗ trợ nhiều result set, lấy `connection_id` để `KILL QUERY`, streaming |
| PostgreSQL / RDS PG / Aurora PG | `tokio-postgres` (+ `deadpool-postgres`) | Có cancel token, `simple_query` cho script nhiều câu, `COPY` cho clone nhanh |
| Redis | `redis` (redis-rs, tokio) | Chuẩn, hỗ trợ TLS, ACL, cluster |
| MongoDB | `mongodb` (driver chính thức) | Chuẩn, hỗ trợ SRV, TLS, aggregation |
| SSH | `russh` + `russh-keys` | Thuần Rust, async, port forwarding `direct-tcpip` |
| TLS | `rustls` (+ `native-tls` nếu driver yêu cầu) | Không phụ thuộc OpenSSL hệ thống |

Không dùng `sqlx`: phù hợp cho app viết query cố định, nhưng DB client cần kiểm soát sâu hơn (huỷ query, nhiều result set, kiểu dữ liệu lạ, streaming).

Phiên bản server hỗ trợ **[Đề xuất]**: MySQL 5.7 / 8.0 / 8.4, MariaDB 10.6+ (best-effort), PostgreSQL 12–17, Redis 6–7, MongoDB 5–8.

---

## 7. Mô hình dữ liệu chung

### 7.1 Giá trị

```rust
pub enum Value {
    Null, Bool(bool), Int(i64), UInt(u64), Float(f64),
    Decimal(String),            // giữ nguyên độ chính xác
    Text(String), Bytes(Vec<u8>),
    Date(NaiveDate), Time(NaiveTime), DateTime(NaiveDateTime), Timestamp(DateTime<FixedOffset>),
    Json(serde_json::Value), Uuid(Uuid),
    Array(Vec<Value>),
    Other { type_name: String, text: String }, // kiểu chưa hỗ trợ: hiển thị dạng text, không mất dữ liệu
}
```

Quy tắc khi gửi qua IPC: `Bytes` lớn hơn 1 KB chỉ gửi preview + độ dài, xem đầy đủ qua command riêng; `Int`/`UInt`/`Decimal` vượt quá 2^53 gửi dạng string để JavaScript không làm tròn sai.

### 7.2 Kết quả query

```rust
pub struct ColumnMeta { name, db_type: String, nullable: Option<bool>, is_primary_key: bool, source_table: Option<TableRef> }
pub enum StatementResult {
    Rows { result_id: ResultId, columns: Vec<ColumnMeta>, first_page: Vec<Vec<Value>>, has_more: bool, elapsed: Duration },
    Affected { rows: u64, last_insert_id: Option<u64>, elapsed: Duration },
    Error { error: NcError, statement_index: usize },
}
```

Kết quả được đệm phía Rust theo từng trang; frontend gọi `fetch_page(result_id, offset, limit)`. Có giới hạn tối đa (mặc định 100.000 dòng hoặc 256 MB, chỉnh trong cài đặt); vượt giới hạn thì dừng đọc và báo "kết quả đã bị cắt".

### 7.3 Mô hình schema chuẩn hoá (dùng cho explorer, designer, compare, clone)

`SchemaModel` gồm: `Table { name, columns, primary_key, indexes, foreign_keys, checks, options (engine, charset, collation, comment...) }`, `View`, `Routine` (procedure/function), `Trigger`, `Sequence`, `CustomType` (enum/domain của PG). Mỗi trường mang giá trị đã **chuẩn hoá** (ví dụ `int(11)` và `int` coi như nhau trên MySQL 8) để compare không báo khác biệt giả. Phần chuẩn hoá do từng driver chịu trách nhiệm.

---

## 8. Kết nối

### 8.1 Cấu hình kết nối

```rust
pub struct ConnectionConfig {
    pub id: Uuid,
    pub name: String,
    pub kind: DataSourceKind,
    pub group_id: Option<Uuid>,           // thư mục trong cây kết nối
    pub environment: Environment,         // Dev | Staging | Prod | Other — quyết định màu và mức cảnh báo
    pub read_only: bool,
    pub endpoint: Endpoint,               // Tcp{host, port} | UnixSocket{path} | Uri{uri_without_password}
    pub auth: AuthConfig,                 // username + phương thức (Password | None; sau này: AwsIam)
    pub default_database: Option<String>,
    pub tls: TlsConfig,                   // mode: Disable | Prefer | Require | VerifyCa | VerifyFull; ca/cert/key
    pub ssh: Option<SshConfig>,
    pub timeouts: Timeouts,               // connect (mặc định 10s), query (mặc định không giới hạn), keepalive
    pub options: BTreeMap<String, String>,// option riêng của driver: charset, timezone, application_name,
                                          // redis db index, mongo authSource/replicaSet/directConnection...
}
```

Phần nhạy cảm (mật khẩu DB, mật khẩu SSH, passphrase private key, nội dung private key nếu được nhúng, client TLS key) **không nằm trong struct này**. Chúng nằm trong `SecretStore`, tham chiếu bằng `(profile_id, connection_id, SecretKind)`.

### 8.2 Các cách kết nối
- **TCP trực tiếp** (host/port). Đây là cách **chính** mà team dùng: client zero trust lo phần mạng, app kết nối thẳng tới host bằng user/password. Hệ quả: phân giải tên miền phải đi qua **resolver của hệ điều hành** (`getaddrinfo`), không dùng DNS resolver riêng, vì client zero trust thường can thiệp DNS ở tầng hệ điều hành. Riêng `mongodb+srv://` cần tra bản ghi SRV; nếu driver Mongo tự gọi DNS thì phải test qua mạng zero trust thật, và nếu lỗi thì cho phép nhập danh sách host thay cho SRV.
- **Unix socket** (MySQL/Postgres local; chỉ macOS/Linux).
- **Connection string/URI** (Postgres, Mongo bao gồm `mongodb+srv://`, Redis `rediss://`). Khi người dùng dán URI có mật khẩu, app tách mật khẩu ra cất vào `SecretStore`, URI lưu lại không còn mật khẩu.
- **TLS/SSL** với các mức verify. Mặc định cho kết nối mới là `Prefer`; khi phát hiện host `*.rds.amazonaws.com` thì gợi ý `VerifyFull` và dùng **CA bundle của AWS RDS đóng gói sẵn trong app**.
- **SSH tunnel** (mục 8.3).
- **Để sau:** đăng nhập RDS bằng IAM token, SSH jump host (ProxyJump), Redis Sentinel.

### 8.3 SSH tunnel

```mermaid
sequenceDiagram
  participant UI
  participant App as nc-app
  participant T as nc-tunnel
  participant S as SecretStore
  participant B as SSH bastion
  participant D as Database
  UI->>App: open_connection(conn_id)
  App->>S: đọc mật khẩu SSH / key passphrase / mật khẩu DB
  App->>T: start(ssh_config, target host:port)
  T->>B: SSH handshake
  B-->>T: host key
  T->>T: so với known_hosts của profile
  alt host key mới
    T-->>UI: yêu cầu xác nhận fingerprint SHA256
    UI-->>T: tin cậy / huỷ
  else host key khác đã lưu
    T-->>UI: chặn, cảnh báo có thể bị tấn công MITM
  end
  T->>B: xác thực (password / key / agent)
  T->>T: listen 127.0.0.1:<port ngẫu nhiên>
  App->>D: driver.connect(127.0.0.1:<port>) qua kênh direct-tcpip
  App-->>UI: đã kết nối
```

- Phương thức xác thực: password, private key (OpenSSH, PEM; RSA, Ed25519, ECDSA; có/không passphrase), ssh-agent (`SSH_AUTH_SOCK` trên macOS/Linux; OpenSSH agent named pipe trên Windows).
- Private key: lưu **đường dẫn file** (mặc định) hoặc **nhúng nội dung vào SecretStore** (tuỳ chọn, dùng khi cần mang sang máy khác).
- Listener chỉ bind `127.0.0.1`, cổng ngẫu nhiên. Một SSH session dùng chung cho mọi session DB của cùng kết nối; keepalive 30 giây; tự kết nối lại khi rớt và báo cho UI.
- Known hosts lưu trong profile; có nút import từ `~/.ssh/known_hosts`.
- Giới hạn đã biết: Mongo replica set qua SSH cần `directConnection=true` tới một node; Redis Cluster qua SSH không dùng được (node trả về IP nội bộ). UI phải hiển thị cảnh báo này khi người dùng cấu hình.

### 8.4 Quản lý phiên

- `SessionManager` (trong `nc-app`) giữ các kết nối đang mở theo `connection_id`.
- Mỗi kết nối SQL có: **một pool nhỏ cho metadata** (explorer, autocomplete; tối đa 2 kết nối) + **một session riêng cho mỗi tab editor** (giữ `USE db`, biến session, transaction).
- Huỷ query: Postgres dùng cancel token; MySQL gửi `KILL QUERY <thread_id>` qua kết nối metadata; Mongo dùng `killOp`; Redis không hỗ trợ (lệnh Redis vốn ngắn; với `KEYS`/`SCAN` lớn thì app tự dừng vòng lặp).
- Khi session của tab bị rớt: báo rõ "kết nối đã mất, transaction đang mở (nếu có) đã bị huỷ", không tự chạy lại câu lệnh.
- Test connection: nút "Test" chạy đủ chuỗi tunnel → TLS → auth → ping, báo lỗi theo **bước nào hỏng** (SSH auth, host key, TLS, DB auth, timeout).

---

## 9. Thực thi query

- **Tách câu lệnh** theo dialect: xử lý string, comment, `DELIMITER` (MySQL), dollar-quote `$$` (Postgres). Có các chế độ: chạy toàn bộ, chạy câu tại con trỏ, chạy phần đang bôi đen.
- Script nhiều câu: mỗi câu cho ra một tab kết quả; mặc định gặp lỗi thì dừng (có tuỳ chọn "tiếp tục khi lỗi").
- **Explorer mở bảng** dùng query có phân trang phía server (`LIMIT/OFFSET`, hoặc keyset khi có PK), sort/filter phía server.
- **Editor tự viết** thì không tự chèn `LIMIT`; kết quả stream vào bộ đệm Rust (mục 7.2).
- Mỗi lần chạy hiển thị thời gian chạy, số dòng, trạng thái transaction (auto-commit / đang trong transaction).
- Auto-commit **bật** mặc định; có nút chuyển sang chế độ transaction thủ công với Commit/Rollback **[Đề xuất]**.
- **Lịch sử query** lưu theo profile (tắt được trong cài đặt); **query đã lưu** (favorites) theo kết nối/database.
- Nội dung các tab editor **tự lưu** mỗi 3 giây vào `profile.db`, mở lại app thì khôi phục.

### 9.1 Sửa dữ liệu trong grid
- Chỉ cho sửa khi kết quả đến từ **một bảng** và có **PK hoặc unique key không null**; nếu không có thì grid ở chế độ chỉ đọc kèm lý do.
- Sửa ô, thêm dòng, xoá dòng → gom thành thay đổi chờ áp dụng → **xem trước SQL** → áp dụng trong một transaction → lỗi thì rollback toàn bộ.
- `UPDATE` / `DELETE` sinh ra luôn có `WHERE` theo khoá và kiểm tra số dòng bị ảnh hưởng đúng bằng 1; sai thì rollback và báo lỗi.

## 10. An toàn khi làm việc với production

| Cơ chế | Hành vi |
|---|---|
| Nhãn môi trường | Mỗi kết nối có `Environment`. **Prod** = viền đỏ ở tab, thanh trạng thái, header editor, tên kết nối trong cây. Staging = cam. Dev = xanh. |
| Chế độ chỉ đọc | Cưỡng chế ở **cả hai tầng**: phía server (MySQL `SET SESSION TRANSACTION READ ONLY`; PG `SET default_transaction_read_only = on`) và phía client (`classify()` chặn câu ghi trước khi gửi). Redis chặn theo bảng lệnh ghi; Mongo chặn các thao tác ghi (insert/update/delete/drop, stage `$out`/`$merge` trong aggregate) ở tầng driver. |
| Xác nhận lệnh nguy hiểm | Mọi môi trường: `DROP`, `TRUNCATE`, `DELETE`/`UPDATE` không có `WHERE`, `FLUSHALL`/`FLUSHDB` → hộp thoại xác nhận hiển thị câu lệnh và tên kết nối. |
| Xác nhận trên Prod | Trên kết nối Prod: **mọi** câu ghi/DDL đều phải xác nhận; `DROP DATABASE`/`DROP TABLE`/`FLUSHALL` yêu cầu **gõ lại tên** đối tượng. |
| Đích của compare/clone | Nếu đích là Prod thì hiển thị cảnh báo đỏ và yêu cầu gõ tên database đích trước khi chạy. |

Statement classifier là một phần của `SqlDialect`, phải có unit test bao quát (comment che giấu lệnh, nhiều câu trong một dòng, CTE có `DELETE`, `SELECT ... INTO`, `SELECT ... FOR UPDATE`...). Nếu không phân loại được thì coi là **ghi**.

---

## 11. Profile và lưu trữ local

### 11.1 Profile là gì **[Đề xuất]**
Profile là **một không gian làm việc tách biệt**: danh sách kết nối, nhóm, known hosts SSH, query đã lưu, lịch sử query, tab đang mở, cài đặt riêng. Ví dụ: profile "Công việc" và "Cá nhân"; hoặc một profile riêng để chia sẻ cho team. Mỗi lúc app mở **một** profile; đổi profile thì đóng toàn bộ kết nối của profile cũ.

### 11.2 Vị trí lưu
```
<app_data_dir>/                       # macOS: ~/Library/Application Support/navichicken
├── app.json                          # cài đặt chung: ngôn ngữ, theme, profile mở gần nhất
├── profiles/<profile_id>/profile.db  # SQLite mã hoá (SQLCipher): connections, groups, known_hosts,
│                                     #   saved_queries, query_history, editor_tabs, settings
├── resources/rds-ca-bundle.pem       # (đóng gói theo app)
└── logs/                             # log xoay vòng, đã lọc bí mật
```
Schema của `profile.db` được quản lý bằng migration có version (`rusqlite` + `rusqlite_migration` hoặc tương đương).

**`profile.db` được mã hoá toàn bộ bằng SQLCipher** (`rusqlite` feature `bundled-sqlcipher-vendored-openssl`), khoá ngẫu nhiên 256-bit (gọi là **profile key**) lưu trong keychain **[Đề xuất]**. Bí mật của các kết nối nằm trong bảng `secrets` bên trong file đã mã hoá này (xem 11.3). Lý do: lịch sử query, tab tự lưu và query đã lưu có thể chứa mật khẩu do người dùng gõ vào SQL (ví dụ `CREATE USER ... IDENTIFIED BY '...'`, `AUTH ...` của Redis). Mã hoá cả file đảm bảo điều cấm "không có plaintext ở bất kỳ đâu" mà không phải đoán hết các mẫu câu lệnh. Ngoài ra, **log** và **lịch sử query** vẫn che các mẫu mật khẩu đã biết (`IDENTIFIED BY`, `PASSWORD '...'`, `AUTH`, `CONFIG SET requirepass`, URI có `user:pass@`) để phòng trường hợp lịch sử được export hay log được gửi cho người khác.

### 11.3 SecretStore

```rust
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &SecretKey) -> Result<Option<SecretString>, SecretError>;
    fn set(&self, key: &SecretKey, value: SecretString) -> Result<(), SecretError>;
    fn delete(&self, key: &SecretKey) -> Result<(), SecretError>;
}
// SecretKey = (profile_id, connection_id, SecretKind)
// SecretKind = DbPassword | SshPassword | SshKeyPassphrase | SshPrivateKey | TlsClientKey
```
**Bố cục hai tầng [Đề xuất]:**

1. **Keychain của hệ điều hành chỉ giữ một thứ cho mỗi profile: profile key 32 byte** (service `navichicken`, account `profile/<profile_id>`). Việc này qua trait `KeyVault` với các implement:
   - `OsKeyVault` (crate `keyring`): macOS Keychain, Windows Credential Manager, Linux Secret Service.
   - `PassphraseKeyVault`: profile key được bọc bằng age + master password, lưu ở `profiles/<profile_id>/profile.key`. Dùng khi máy Linux không có Secret Service (một số distro hoặc máy không có desktop đầy đủ), hoặc khi người dùng chủ động chọn "khoá profile bằng mật khẩu". App hỏi master password khi mở profile.
   - `InMemoryKeyVault`: dùng cho test.
2. **`SecretStore` lưu bí mật trong bảng `secrets` của `profile.db`** (file đã mã hoá SQLCipher bằng profile key). Implement: `ProfileDbSecretStore` và `InMemoryStore` (cho test).

Lý do chọn bố cục này:
- Windows Credential Manager giới hạn mỗi mục khoảng 2,5 KB, không đủ chỗ để lưu nhiều mật khẩu kèm private key SSH. Chỉ lưu khoá 32 byte thì không bao giờ vượt.
- Trên macOS, app chưa ký Developer ID sẽ bị hỏi lại quyền Keychain sau mỗi lần cập nhật, **cho từng mục**. Với một mục cho mỗi profile, mỗi lần cập nhật chỉ hỏi một lần.
- Cả ba hệ điều hành dùng chung một cách lưu bí mật, chỉ khác chỗ cất profile key. Dễ test hơn.

Khi app khởi động, chọn vault theo thứ tự: `OsKeyVault` nếu có (thử ghi/đọc một mục kiểm tra) → nếu không có thì `PassphraseKeyVault` và hiện thông báo giải thích. Mất profile key (xoá keychain, cài lại hệ điều hành) nghĩa là mất profile. Vì vậy màn hình cài đặt nhắc người dùng định kỳ export profile làm bản sao lưu.
- Bí mật trong bộ nhớ dùng `secrecy::SecretString` / `zeroize`; không implement `Debug`/`Display` lộ nội dung.
- Xoá kết nối → xoá các dòng bí mật tương ứng; xoá profile → xoá file `profile.db`, `profile.key` (nếu có) và mục profile key trong keychain.

### 11.4 Export / import profile

**Định dạng file `.ncprofile`** **[Đề xuất]**:
- Toàn bộ nội dung được mã hoá bằng định dạng **age** với passphrase (crate `age`, KDF scrypt). Dùng định dạng đã được kiểm định thay vì tự ghép thuật toán mã hoá.
- Bên trong là JSON:
  ```json
  {
    "format_version": 1,
    "app_version": "0.1.0",
    "exported_at": "2026-12-12T10:00:00Z",
    "profile": { "name": "Team", "settings": { } },
    "groups": [ ],
    "connections": [ { "config": { }, "secrets": { "DbPassword": "…", "SshKeyPassphrase": "…" } } ],
    "known_hosts": [ ],
    "saved_queries": [ ],
    "query_history": [ ]
  }
  ```
- **Không có đường export không mã hoá** (điều cấm ở mục 2).

**Export:** chọn profile → chọn những kết nối muốn xuất (mặc định: tất cả) → tuỳ chọn: kèm mật khẩu (mặc định **có**), kèm query đã lưu (mặc định có), kèm lịch sử query (mặc định **không**), nhúng nội dung SSH private key cho các kết nối đang dùng đường dẫn file (mặc định không) → nhập passphrase hai lần (tối thiểu 12 ký tự, có thanh đo độ mạnh) → lưu file.

**Import:** chọn file → nhập passphrase (sai passphrase hoặc file bị sửa → báo lỗi rõ ràng, không import gì) → xem trước danh sách → chọn **import thành profile mới** hoặc **gộp vào profile hiện tại** → nếu trùng `id` kết nối: chọn Bỏ qua / Ghi đè / Tạo bản sao (áp dụng cho từng mục hoặc tất cả) → bí mật được ghi vào `profile.db` (đã mã hoá) của máy mới → kết nối dùng đường dẫn SSH key không tồn tại trên máy mới được đánh dấu ⚠ "cần chọn lại file key".

File `format_version` cao hơn bản app hiểu → từ chối kèm thông báo "hãy cập nhật app".

---

## 12. Bảo mật

| Mối đe doạ | Biện pháp |
|---|---|
| Đọc trộm file cấu hình / backup máy | `profile.db` (kể cả bảng `secrets`) được mã hoá SQLCipher; profile key nằm trong keychain của hệ điều hành hoặc được bọc bằng master password; `app.json` không chứa bí mật |
| File export bị lộ (Slack, email) | Mã hoá age + passphrase ≥ 12 ký tự; không có đường export plaintext |
| Bí mật lộ qua frontend/webview | Frontend không bao giờ nhận lại bí mật đã lưu; ô mật khẩu chỉ gửi xuống khi người dùng nhập mới |
| Bí mật lộ qua log / thông báo lỗi | Lớp `tracing` lọc bí mật; connection string trong log luôn bị che mật khẩu; có test kiểm tra |
| MITM trên SSH | Kiểm tra known_hosts; host key thay đổi → chặn |
| MITM trên DB | Hỗ trợ `VerifyFull`; gợi ý bật cho RDS và Prod; cảnh báo khi Prod dùng `Disable`/`Prefer` |
| Webview bị chèn script | CSP chặt (không có remote script, không `eval`); Tauri capabilities chỉ cho phép các command của app + hộp thoại mở/lưu file; không tải nội dung từ URL ngoài; tắt devtools ở bản release |
| Dữ liệu nhạy cảm trong lịch sử query | Có thể tắt lịch sử; mặc định không export lịch sử |
| Thao tác nhầm trên Prod | Mục 10 |

Phụ thuộc Rust được kiểm tra bằng `cargo audit` / `cargo deny`; frontend dùng `npm audit` (hoặc `pnpm audit`) trong CI.

## 13. Đa ngôn ngữ

- Frontend: `i18next` + `react-i18next`, file `ui/src/i18n/{vi,en}.json`. Ngôn ngữ mặc định lấy theo hệ thống; đổi được trong cài đặt, không cần khởi động lại.
- Backend **không** trả về câu chữ hiển thị; lỗi trả về `{ code, params, detail }` (ví dụ `code: "ssh.host_key_mismatch"`). Frontend dịch `code`; `detail` là thông báo gốc từ DB/SSH, hiển thị nguyên văn trong phần "chi tiết".
- Script kiểm tra trong CI: mọi key có ở `en.json` phải có ở `vi.json` và ngược lại; không có chuỗi cứng trong JSX (lint rule).
- Định dạng số và ngày theo locale.

## 14. Frontend

### 14.1 Công nghệ **[Đề xuất]**

| Việc | Lựa chọn |
|---|---|
| Framework | React + TypeScript (strict) + Vite |
| Component | shadcn/ui (Radix + Tailwind): gọn, rõ ràng, có sẵn light/dark |
| Trình soạn SQL / JSON | CodeMirror 6 (`@codemirror/lang-sql` có dialect MySQL/PostgreSQL; autocomplete từ schema thật) |
| Data grid | Glide Data Grid (vẽ bằng canvas, cuộn mượt hàng trăm nghìn dòng, có sửa ô) |
| Trạng thái | Zustand (UI state) + TanStack Query (dữ liệu lấy từ Rust) |
| Layout chia panel | `react-resizable-panels` |
| Binding IPC | `tauri-specta`: sinh kiểu TypeScript từ Rust, hai bên luôn khớp kiểu |
| Test | Vitest + Testing Library |

### 14.2 Bố cục chính

```
┌───────────────────────────────────────────────────────────────────────────┐
│ [Profile: Công việc ▾]  [+ Kết nối]  [Query mới]  [Compare]  [Clone]  ⚙   │
├──────────────────────┬────────────────────────────────────────────────────┤
│ 🔍 Lọc...            │ [orders @ prod-mysql ●PROD ×] [Query 1 @ dev-pg ×] │
│ ▾ Production         │┌──────────────────────────────────────────────────┐│
│   ▾ prod-mysql  PROD ││ PROD · prod-mysql · shop_db       [▶ Chạy] [■]    ││
│     ▾ shop_db        ││ SELECT * FROM orders WHERE status = 'paid'       ││
│       ▸ Tables (42)  ││   AND created_at > NOW() - INTERVAL 1 DAY;       ││
│       ▸ Views (3)    │├──────────────────────────────────────────────────┤│
│   ▸ prod-redis  PROD ││ Kết quả 1 │ Thông báo │ Lịch sử                  ││
│ ▾ Staging            ││ id   │ status │ total   │ created_at              ││
│   ▸ stg-pg   STAGING ││ 1001 │ paid   │ 250000  │ 2026-12-12 09:10        ││
│ ▾ Local              ││ 1002 │ paid   │ 120000  │ 2026-12-12 09:12        ││
│   ▸ local-mongo      ││ 1.240 dòng · 38 ms · auto-commit                 ││
│                      │└──────────────────────────────────────────────────┘│
├──────────────────────┴────────────────────────────────────────────────────┤
│ ● prod-mysql (qua SSH) · MySQL 8.0.36 · UTF-8 · Tiếng Việt                 │
└───────────────────────────────────────────────────────────────────────────┘
```

- Panel trái: cây kết nối theo nhóm, lọc nhanh, menu chuột phải theo loại đối tượng.
- Vùng phải: hệ thống tab (editor, xem bảng, thiết kế bảng, Redis browser, Mongo collection, compare, clone).
- Phím tắt chính: chạy (⌘↵), chạy câu tại con trỏ (⌘⇧↵), tab mới (⌘T), đóng tab (⌘W), format SQL (⌘⇧F), tìm đối tượng (⌘P).
- Theme sáng/tối theo hệ thống.

### 14.3 Hợp đồng IPC
- **Command** (`invoke`) cho các yêu cầu ngắn: CRUD kết nối, mở/đóng kết nối, liệt kê đối tượng, chạy query, lấy trang kết quả.
- **Job** cho thao tác dài: `start_job(kind, params) -> JobId`; tiến độ đẩy về qua Tauri Channel/event `{ job_id, phase, done, total, message }`; `cancel_job(job_id)`.
- Mọi lỗi theo dạng `{ code, params, detail }` (mục 13).

---

## 15. Tính năng theo phase

Mỗi phase kết thúc bằng bản build chạy được trên **macOS, Windows và Linux**, kèm tiêu chí nghiệm thu. Các tiêu chí nghiệm thu phải đạt trên cả ba nền tảng, trừ khi ghi rõ khác.

### Phase 1: Nền móng, MySQL và PostgreSQL
**Phạm vi**
- Workspace, các crate lõi, `DriverRegistry`, `FakeDriver`, `nc-app`, khung UI, i18n vi/en, theme.
- Profile: tạo, đổi tên, xoá, chuyển profile; `profile.db` (SQLCipher) + migration; `OsKeyVault` và `PassphraseKeyVault`; `ProfileDbSecretStore`.
- Quản lý kết nối: thêm, sửa, nhân bản, xoá, nhóm (thư mục), nhãn môi trường, chỉ đọc, test connection.
- Kết nối: TCP, unix socket, URI, TLS (đủ các mức verify, CA bundle RDS), SSH tunnel (password, key, agent, known_hosts).
- Driver MySQL và PostgreSQL: explorer (database/schema, table, view, routine, trigger, sequence, index), xem DDL của đối tượng.
- SQL editor: tô màu, autocomplete (từ khoá + tên bảng/cột thật), format SQL, chạy toàn bộ/câu tại con trỏ/phần bôi đen, huỷ query, nhiều result set, tự lưu tab.
- Grid kết quả: phân trang, sort/filter (với bảng), sửa dữ liệu có xem trước SQL, copy ô/dòng/dạng INSERT, export kết quả ra CSV/JSON.
- An toàn production (toàn bộ mục 10).
- Lịch sử query và query đã lưu.
- Export/import profile mã hoá (toàn bộ mục 11.4).

**Nghiệm thu**
- Qua mạng zero trust, kết nối được tới các database test thật của team (RDS MySQL và Postgres) bằng host/user/password; bật TLS `VerifyFull` với CA bundle RDS cũng kết nối được.
- SSH tunnel (key có passphrase, password, agent; host key mới / host key bị đổi) chạy đúng với container OpenSSH trong integration test trên cả ba nền tảng. Không có bastion thật nên SSH không nghiệm thu với môi trường thật.
- Trên máy Linux không có Secret Service: app tự chuyển sang khoá profile bằng master password, và các bước còn lại vẫn chạy.
- Mở bảng 1 triệu dòng: trang đầu hiện trong < 1 giây trên mạng LAN (không tính thời gian server xử lý), cuộn grid không giật.
- Query chạy 60 giây: UI vẫn thao tác được, bấm huỷ thì query dừng trên server.
- Export profile trên máy A, import trên máy B: kết nối được mà không phải nhập lại mật khẩu; mở file `.ncprofile` bằng text editor không thấy được mật khẩu nào.
- Grep toàn bộ app data dir và log: không có mật khẩu nào dạng plaintext.
- Kết nối Prod chỉ đọc: `DELETE` bị chặn ở client; nếu bỏ qua được client thì server vẫn từ chối.

### Phase 2: Redis và MongoDB
**Redis**
- Kết nối standalone, TLS, ACL user/password, chọn db index, qua SSH. Kết nối Redis Cluster trực tiếp (không qua SSH).
- Duyệt key bằng `SCAN` theo pattern, hiển thị dạng cây theo dấu phân cách (`:` mặc định), không bao giờ dùng `KEYS *`.
- Xem/sửa theo kiểu: string (text/JSON/hex), hash, list, set, zset, stream; TTL (xem, đặt, bỏ); đổi tên, xoá key; thêm key mới.
- Console lệnh Redis có lịch sử; lệnh ghi bị chặn khi chỉ đọc; `FLUSHDB`/`FLUSHALL` phải xác nhận.
- Thông tin server (`INFO`), danh sách client, slowlog.

**MongoDB**
- Kết nối bằng URI (`mongodb://`, `mongodb+srv://`) hoặc form; TLS; authSource; replica set; qua SSH (một node, `directConnection`).
- Explorer: database, collection, view, index.
- Xem document dạng bảng và dạng JSON (cây); lọc bằng filter/projection/sort/limit; sửa, thêm, xoá document (có xác nhận).
- Editor cho `find` và `aggregate` (pipeline dạng JSON), giải thích kế hoạch thực thi (`explain`).
- **Không có shell JavaScript kiểu mongosh [Đề xuất]**: nhúng JS engine hoặc mongosh là khối việc lớn và khó kiểm soát lệnh ghi. Mọi thao tác Mongo đi qua các editor JSON có cấu trúc. Có thể xem xét lại sau.
- Quản lý index: tạo, xoá.
- Export kết quả ra JSON/CSV.

**Nghiệm thu:** duyệt Redis có 1 triệu key mà không chặn server; sửa được một hash và một zset; chạy aggregate trên Mongo, sửa một document và kiểm tra lại bằng query.

### Phase 3: Quản lý cấu trúc và dữ liệu (SQL)
- Thiết kế bảng: cột, kiểu, default, nullable, PK, index, FK, check, comment, option của bảng → **xem trước DDL** → áp dụng.
- Tạo/sửa/xoá view, routine, trigger bằng editor có template.
- Quản lý database/schema: tạo, xoá, đổi charset/collation.
- Export dữ liệu: bảng hoặc kết quả query → CSV, JSON, SQL INSERT, Excel (xlsx).
- Import dữ liệu: CSV/JSON/xlsx vào bảng có ánh xạ cột, xem trước, chạy trong transaction hoặc theo batch.
- Dump SQL (cấu trúc và/hoặc dữ liệu) và **chạy file SQL lớn** theo kiểu stream (không nạp cả file vào bộ nhớ).
- Quản lý user và quyền **[Đề xuất: đưa vào Phase 3]**.

**Nghiệm thu:** tạo bảng mới có FK bằng designer và kiểm tra DDL trên server khớp; import CSV 1 triệu dòng mà không treo UI; chạy dump 1 GB có thanh tiến độ và huỷ được.

### Phase 4: Compare schema
- Chọn nguồn (kết nối + database/schema) và đích; cùng loại engine (MySQL ↔ MySQL, PG ↔ PG). MariaDB ↔ MySQL ở mức best-effort.
- Đối tượng so sánh: table (cột, PK, index, FK, check, option), view, routine, trigger, sequence, kiểu tuỳ biến (PG).
- Tuỳ chọn bỏ qua: comment, giá trị `AUTO_INCREMENT`, charset/collation, thứ tự cột, `DEFINER`, khác biệt khoảng trắng trong thân view/routine.
- Kết quả: cây đối tượng với trạng thái **Thêm / Xoá / Khác / Giống**; lọc theo trạng thái; xem DDL hai bên cạnh nhau có tô sáng khác biệt.
- Chọn những thay đổi muốn áp dụng → **sinh script đồng bộ** với thứ tự đúng (gỡ FK → sửa/xoá → tạo → thêm FK) → sửa được script → lưu ra file hoặc chạy trên đích (áp dụng quy tắc an toàn ở mục 10).
- Cảnh báo những thay đổi có thể mất dữ liệu (xoá cột, thu hẹp kiểu).
- Lõi diff (`nc-diff`) chạy trên `SchemaModel` chuẩn hoá, không phụ thuộc driver; driver chỉ cung cấp `load_model` và `render_changes`.

**Nghiệm thu:** hai database khác nhau 20 điểm (có cột, index, FK, view) → phát hiện đủ 20, không có khác biệt giả; chạy script sinh ra trên đích → compare lại cho kết quả "Giống" toàn bộ.

### Phase 5: Clone DB và chuyển dữ liệu
- **Cùng engine** (MySQL → MySQL, PG → PG): chọn đối tượng; chế độ chỉ cấu trúc / cấu trúc + dữ liệu; đích là database mới hoặc có sẵn (tuỳ chọn xoá trước); thứ tự: tạo bảng (chưa có FK) → nạp dữ liệu → index → FK → view → routine → trigger.
- Nạp dữ liệu: stream từ nguồn, batch `INSERT` nhiều dòng (MySQL), `COPY` (PG); kích thước batch chỉnh được; tắt kiểm tra FK trong lúc nạp; chạy song song nhiều bảng (mặc định 4).
- **Redis → Redis:** `SCAN` + `DUMP`/`RESTORE` giữ TTL; tuỳ chọn ghi đè; lọc theo pattern.
- **Mongo → Mongo:** collection, index, document theo batch.
- Tiến độ theo từng bảng/collection, huỷ được, log lỗi; tuỳ chọn dừng hoặc bỏ qua khi lỗi.
- **Khác engine** (MySQL ↔ PG) là **Phase 5b [Đề xuất]**: bảng ánh xạ kiểu dữ liệu có thể chỉnh. Phase 5 được nghiệm thu khi xong phần cùng engine; 5b làm ngay sau và không chặn việc phát hành bản Phase 5.

**Nghiệm thu:** clone database MySQL 5 GB sang server khác qua SSH, compare cấu trúc sau clone cho kết quả "Giống" và số dòng từng bảng khớp; huỷ giữa chừng thì không để lại trạng thái "nửa vời" mà không thông báo.

### Để sau (chưa xếp phase)
Đăng nhập RDS bằng IAM; SSH jump host; Redis Sentinel; compare **dữ liệu**; sơ đồ ER; query builder trực quan; backup/restore theo lịch; giám sát server; datasource mới (SQLite, SQL Server, ClickHouse, Elasticsearch); tự động cập nhật app.

---

## 16. Chiến lược test

| Tầng | Công cụ | Nội dung bắt buộc |
|---|---|---|
| Unit (Rust) | `cargo test`, `insta` (snapshot), `proptest` cho parser | Tách câu lệnh và classifier cho từng dialect; chuyển đổi `Value`; chuẩn hoá schema; engine diff; DDL sinh ra (snapshot); thứ tự script đồng bộ; export/import profile (roundtrip, sai passphrase, file bị sửa, version mới hơn); không lộ bí mật qua `Debug`/log; validate cấu hình |
| Integration (Rust) | `testcontainers` | Mỗi driver chạy với container thật (MySQL 5.7/8.0, PG 12/16, Redis 7, Mongo 7); SSH tunnel với container OpenSSH; compare và clone end-to-end giữa hai container. Chạy bằng `cargo test --features integration` (cần Docker) |
| Lõi độc lập | `FakeDriver` | Session manager, job, registry, logic UI-agnostic test được không cần DB thật |
| Frontend | Vitest + Testing Library | Store, component chính (form kết nối, grid edit, hộp thoại xác nhận Prod), kiểm tra đủ key i18n |
| E2E | `tauri-driver` + WebdriverIO | `tauri-driver` chạy được trên Windows và Linux (chưa hỗ trợ macOS). Từ Phase 1 có E2E cho các luồng chính: tạo kết nối → chạy query → sửa một ô → export/import profile. macOS được kiểm tra thủ công theo checklist khi phát hành |

Ngưỡng: các crate lõi (`nc-core`, `nc-profile`, `nc-secrets`, `nc-diff`, `nc-transfer`) **≥ 80% line coverage** (`cargo llvm-cov`). Lint: `cargo clippy -D warnings`, `rustfmt`, `tsc --noEmit` strict, ESLint.

## 17. Build và phân phối

- macOS: `.dmg` universal; Windows: `.msi`; Linux: `.AppImage` và `.deb`.
- **CI bắt buộc** chạy trên ma trận macOS / Windows / Linux: build, unit test, lint. Integration test (cần Docker) chạy trên Linux. E2E chạy trên Windows và Linux.
- **Không có Apple Developer ID [Người dùng]:**
  - Bản macOS được ký bằng **một chứng chỉ code-signing tự tạo** (self-signed), giữ cố định qua các bản build **[Đề xuất]**. Nhờ danh tính ký không đổi, Keychain không hỏi lại quyền mỗi lần cập nhật. Nếu chỉ ký ad-hoc, Keychain sẽ hỏi lại sau mỗi bản build. Chứng chỉ và mật khẩu của nó cất ở nơi an toàn (CI secret), không đưa vào repo.
  - App không được notarize nên Gatekeeper chặn ở lần mở đầu tiên. Tài liệu cài đặt hướng dẫn: System Settings → Privacy & Security → "Open Anyway" (macOS 15 không còn cách chuột phải → Open), hoặc chạy `xattr -dr com.apple.quarantine /Applications/Navichicken.app`.
  - Windows chưa ký: SmartScreen sẽ cảnh báo; hướng dẫn chọn "More info → Run anyway".
- Log: `tracing` ghi file xoay vòng trong app data dir, đã lọc bí mật; mức log chỉnh trong cài đặt; có nút "Mở thư mục log".
- Không telemetry.

## 18. Phần để builder quyết định

- Chi tiết chữ ký trait (dùng `async_trait` hay `trait_variant`), cách tổ chức module trong từng crate.
- Thư viện migration SQLite, thư viện format SQL, thư viện xlsx.
- Cấu trúc thư mục bên trong `ui/src/features/*`.
- Nền tảng CI cụ thể (GitHub Actions hoặc tương đương). Thư mục hiện chưa phải git repo. Ma trận ba hệ điều hành là bắt buộc (mục 17).
- Con số mặc định (kích thước trang, giới hạn bộ đệm, batch size) có thể chỉnh theo đo đạc thực tế, miễn đáp ứng tiêu chí nghiệm thu.

## 19. Quyết định sau vòng review

Người dùng trả lời:
- Vào production qua **mạng zero trust**, kết nối trực tiếp bằng host/user/password; **có sẵn kết nối test** → Phase 1 nghiệm thu với DB thật qua zero trust; SSH tunnel nghiệm thu bằng container (mục 8.2, 15).
- Team dùng **macOS, Windows và Linux** → ba nền tảng đều được hỗ trợ đầy đủ, CI bắt buộc chạy cả ba, vault mã hoá bằng master password cho Linux được đưa vào Phase 1 (mục 3, 11.3, 17).
- **Chưa có Apple Developer ID** → ký bằng chứng chỉ tự tạo, không notarize, có hướng dẫn mở app (mục 17).

Quyết định của người viết spec:
- `profile.db` mã hoá SQLCipher; bí mật nằm trong file này; keychain chỉ giữ profile key 32 byte (11.2, 11.3).
- Che mật khẩu trong log và lịch sử query (11.2).
- Không làm shell mongosh (Phase 2).
- Clone khác engine tách thành Phase 5b, không chặn nghiệm thu Phase 5.
- Ký macOS bằng chứng chỉ tự tạo để Keychain không hỏi lại quyền sau mỗi lần cập nhật (17).

Không còn câu hỏi mở nào chặn việc lập kế hoạch Phase 1.
