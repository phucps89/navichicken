[English](README.md) | Tiếng Việt

# Navichicken

Navichicken là một ứng dụng desktop quản lý database nhanh và an toàn cho **MySQL** và **PostgreSQL** (kể cả AWS RDS), viết bằng **Rust** và **Tauri 2**. App chạy trên macOS, Windows và Linux. Mục tiêu là dùng hằng ngày với nhiều database cùng lúc, và chia sẻ profile kết nối cho đồng nghiệp mà không bao giờ để lộ mật khẩu. Bí mật chỉ nằm ở backend Rust, database profile trên máy được mã hoá, và kết nối production có các lớp bảo vệ chống thao tác phá hoại nhầm.

> Trạng thái: Phase 1 (nền móng, MySQL + PostgreSQL) đã làm xong trên nhánh `feat/phase-1`. Phiên bản 0.1.0.

## Tính năng (Phase 1)

- **Database:** MySQL (5.7, 8.x) và PostgreSQL (12+, kể cả RDS), mỗi datasource là một crate driver riêng.
- **Kết nối:** TCP, Unix socket, connection URI; TLS (Disable / Prefer / Require / Verify CA / Verify full) kèm sẵn CA bundle của AWS RDS, chạy được cả với MySQL 5.7; SSH tunnel (password, key, agent) có kiểm tra known_hosts và hộp thoại xác nhận host key. Bấm đúp vào một kết nối để mở nó.
- **Profile:** các không gian làm việc tách biệt, được mã hoá; khoá profile nằm trong keychain của hệ điều hành hoặc được bảo vệ bằng master password.
- **Explorer:** database / schema, table, view, routine, trigger, sequence, index, xem DDL. Mỗi loại đối tượng có icon riêng.
- **SQL editor:** tô màu cú pháp, autocomplete (từ khoá và tên bảng/cột thật), format SQL, chạy tại con trỏ / phần bôi đen / toàn bộ, huỷ query, nhiều result set, transaction thủ công (commit / rollback), tab tự lưu mỗi 3 giây.
- **Grid kết quả và dữ liệu bảng:** phân trang phía server, sort, filter (gồm danh sách `IN` / `NOT IN`), sửa ô với date/time picker, danh sách thay đổi chờ áp dụng có **xem trước SQL**, áp dụng trong một transaction. Copy ô / dòng / dạng `INSERT`; export CSV hoặc JSON.
- **An toàn production:** màu theo môi trường (Dev / Staging / Prod / Other), kết nối chỉ đọc được cưỡng chế ở cả client và server, xác nhận lệnh nguy hiểm, gõ lại tên đối tượng cho các lệnh phá hoại nhất.
- **Query đã lưu và lịch sử query** theo profile (mật khẩu trong SQL được che trong lịch sử và log).
- **Export / import profile có mã hoá** (`.ncprofile`, age + passphrase).
- **Phím tắt** có hộp thoại tra cứu (`⌘/` trên macOS, `Ctrl+/` ở nơi khác), theme sáng / tối, giao diện tiếng Việt và English.

## Ảnh chụp màn hình

Ảnh được chụp từ app đang chạy (macOS, bản dev, thư mục dữ liệu cô lập, không có dữ liệu thật).

![Hộp thoại tạo profile: chọn keychain hệ thống hoặc master password](docs/screenshots/new-profile.png)
*Tạo profile: bảo vệ khoá profile bằng keychain của hệ thống hoặc bằng master password.*

TODO: các ảnh còn lại chưa chụp được trong phiên tự động và sẽ được bổ sung vào `docs/screenshots/`:

| Ảnh dự kiến | Nội dung |
|---|---|
| `main-window.png` | Cây kết nối với icon theo loại, SQL editor và grid kết quả |
| `table-data-filter.png` | Tab dữ liệu bảng với filter `IN` và các thay đổi chờ áp dụng được tô sáng |
| `prod-confirm.png` | Hộp thoại xác nhận trên Prod, yêu cầu gõ lại tên |
| `connection-form.png` | Form kết nối, tab TLS / SSH |
| `shortcuts.png` | Hộp thoại phím tắt |
| `export-profile.png` | Hộp thoại export profile |

Lý do: công cụ tự động hoá UI không gõ được chữ vào ô nhập của WebView, và agent tự động không được phép tạo dữ liệu demo trên MySQL local dùng chung. Các ảnh này cần chụp thủ công.

## Cài đặt

### Cách A: tải bản phát hành

Tải bản cài ở trang **Releases** của repo (do `.github/workflows/release.yml` tạo khi đẩy tag `v*`):

| Hệ điều hành | File |
|---|---|
| macOS (Apple Silicon và Intel) | `Navichicken_<phiên bản>_universal.dmg` |
| Windows | `Navichicken_<phiên bản>_x64_en-US.msi` |
| Linux | `Navichicken_<phiên bản>_amd64.AppImage` hoặc `.deb` |

App không gửi telemetry và không tự cập nhật: muốn lên bản mới thì cài đè bản mới. Lưu ý lần chạy đầu (chi tiết ở [docs/INSTALL.md](docs/INSTALL.md)):

- **macOS:** app được ký bằng chứng chỉ tự ký của dự án và **không notarize**. Từ macOS 15: đóng cảnh báo của Gatekeeper, vào **System Settings → Privacy & Security → Open Anyway**. Hoặc chạy `xattr -dr com.apple.quarantine /Applications/Navichicken.app`. Khi Keychain hỏi về khoá profile, chọn **Always Allow**.
- **Windows:** file `.msi` chưa ký số. Ở SmartScreen bấm **More info → Run anyway**.
- **Linux:** `chmod +x Navichicken_*_amd64.AppImage && ./Navichicken_*_amd64.AppImage` (cài `libfuse2` nếu thiếu), hoặc `sudo apt install ./Navichicken_*_amd64.deb`. Máy không có Secret Service (máy chủ không desktop, WSL, window manager tối giản) thì app chỉ cho bảo vệ profile bằng **master password**. Quên mật khẩu này thì không khôi phục được profile, nên hãy export backup.

### Cách B: build từ source

Yêu cầu:

- Rust stable (`rust-toolchain.toml` ghim channel `stable` kèm rustfmt và clippy)
- Node 24 và pnpm 10
- Chỉ Linux: `sudo apt-get install -y pkg-config libdbus-1-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev patchelf`
- macOS: Xcode command line tools. Windows: WebView2 và MSVC build tools.

```sh
pnpm -C ui install        # cài dependency frontend
pnpm -C ui tauri dev      # chạy app ở chế độ phát triển
pnpm -C ui tauri build    # tạo bản cài cho hệ điều hành của bạn
```

Muốn thử app mà không đụng dữ liệu thật, trỏ app tới một thư mục tạm (đường dẫn tuyệt đối): `NC_DATA_DIR=$(mktemp -d) pnpm -C ui tauri dev`.

Thư mục dữ liệu: macOS `~/Library/Application Support/navichicken`, Windows `%APPDATA%\navichicken`, Linux `~/.local/share/navichicken` (log nằm trong `logs/`).

## Hướng dẫn sử dụng

### Profile

Profile là một không gian làm việc tách biệt: kết nối, nhóm, SSH known hosts, query đã lưu, lịch sử, tab đang mở và cài đặt. Mỗi lúc chỉ mở một profile. Khi tạo profile, chọn cách bảo vệ khoá profile 32 byte:

- **Keychain hệ thống** (khuyên dùng): macOS Keychain, Windows Credential Manager, Linux Secret Service.
- **Master password:** nhập mỗi lần mở profile. Tự dùng trên Linux không có Secret Service. Quên mật khẩu thì mất profile, nên hãy giữ một bản export.

### Kết nối

Tạo bằng **New connection**. Chọn loại (MySQL hoặc PostgreSQL), rồi:

- **Endpoint:** TCP (host và port), Unix socket (macOS / Linux) hoặc URI. Mật khẩu dán trong URI được chuyển vào kho bí mật đã mã hoá và bị bỏ khỏi URI lưu lại.
- **TLS:** Disable, Prefer (mặc định), Require, Verify CA, Verify full. Với host `*.rds.amazonaws.com`, app gợi ý Verify full cùng CA bundle RDS có sẵn. Server MySQL 5.7 chỉ có cipher DHE sẽ tự lùi về không mã hoá ở chế độ Prefer, kèm cảnh báo.
- **SSH tunnel:** password, private key (có passphrase) hoặc agent. Lần đầu gặp một host, app hỏi có tin host key không; host key bị đổi thì kết nối bị chặn (nếu đổi là chủ ý, xoá key cũ ở **Settings → Known hosts**).
- **Môi trường** (Dev / Staging / Prod / Other), **chỉ đọc**, nhóm (thư mục) và database mặc định.
- **Test connection** trước khi lưu. Bấm đúp vào kết nối trong cây để mở.

### Explorer

Duyệt database / schema cùng table, view, routine, trigger, sequence, index. Có ô lọc nhanh ở đầu cây, menu chuột phải theo loại đối tượng, **View DDL** cho mọi đối tượng, và `⌘P` / `Ctrl+P` để mở nhanh.

### SQL editor

- Chạy: `⌘↵` chạy câu tại con trỏ (hoặc phần bôi đen); `⌘⇧↵` chạy toàn bộ. Script nhiều câu cho ra mỗi câu một tab kết quả và dừng ở lỗi đầu tiên.
- **Stop** huỷ query ngay trên server.
- Auto-commit bật mặc định; chuyển sang **transaction thủ công** để có nút Commit / Rollback. Thanh trạng thái hiện thời gian chạy, số dòng và trạng thái transaction.
- Tab tự lưu mỗi 3 giây và được khôi phục khi mở lại app.

### Grid kết quả và dữ liệu bảng

- Mở bảng thì phân trang phía server (`LIMIT` / `OFFSET`), có sort và filter. Filter hỗ trợ so sánh, `LIKE`, `IS NULL`, và `IN` / `NOT IN` với danh sách phân tách bằng dấu phẩy (đặt trong dấu nháy nếu giá trị có dấu phẩy).
- Chỉ sửa được khi dòng đến từ một bảng có khoá chính hoặc unique key không null (nếu không, grid chỉ đọc và nói rõ lý do). Sửa ô (cột ngày giờ có picker), thêm hoặc xoá dòng; thay đổi nằm ở trạng thái chờ và được tô sáng. Xem lại ở **SQL preview**, rồi **Apply**: tất cả chạy trong một transaction, mỗi `UPDATE` / `DELETE` theo khoá và phải ảnh hưởng đúng 1 dòng, sai thì rollback toàn bộ.
- Copy ô, dòng, hoặc dòng dạng `INSERT`. Export kết quả ra **CSV** hoặc **JSON**.

### An toàn khi làm việc với production

| Cơ chế | Hành vi |
|---|---|
| Màu môi trường | Prod đỏ, Staging cam, Dev xanh, ở tab, thanh trạng thái, header editor và cây kết nối. Tiêu đề cửa sổ có `[PROD]`. |
| Chỉ đọc | Lệnh ghi bị chặn bởi bộ phân loại ở client và cả bởi session phía server (transaction `READ ONLY` / `default_transaction_read_only`). |
| Lệnh nguy hiểm | `DROP`, `TRUNCATE`, `DELETE` / `UPDATE` không có `WHERE` luôn hỏi xác nhận, hiện câu lệnh và tên kết nối. |
| Kết nối Prod | Mọi lệnh ghi hoặc DDL đều hỏi xác nhận; các lệnh phá hoại nhất yêu cầu **gõ lại tên đối tượng**. |

### Query đã lưu và lịch sử

Lưu nội dung editor thành query đã lưu (theo kết nối / database). Lịch sử ghi lại mọi lần chạy theo profile, có ô tìm kiếm hiểu Unicode; tắt được trong Settings. Mật khẩu trong `IDENTIFIED BY`, `PASSWORD '...'`, URI và các mẫu tương tự được che.

### Export và import profile

**Settings → Profile backup → Export profile…** tạo file `.ncprofile`: chọn kết nối, có kèm mật khẩu hay không (mặc định có), query đã lưu (mặc định có), lịch sử (mặc định không) và nhúng SSH key (mặc định không). Passphrase tối thiểu **12 ký tự** (có thanh đo độ mạnh). Không có đường export không mã hoá. **Import** hỏi passphrase, hiện bản xem trước, cho chọn import thành profile mới hoặc gộp, và xử lý kết nối trùng (bỏ qua / ghi đè / tạo bản sao).

### Phím tắt

Trên macOS phím bổ trợ là `⌘`; trên Windows và Linux là `Ctrl`. Mở bảng tra cứu bằng `⌘/` (ngoài SQL editor, vì trong editor phím này bật/tắt comment) hoặc bằng nút trong Settings.

| Khu vực | Hành động | macOS | Windows / Linux |
|---|---|---|---|
| Chung | Tab query mới | `⌘T` | `Ctrl+T` |
| Chung | Đóng tab | `⌘W` | `Ctrl+W` |
| Chung | Mở nhanh đối tượng | `⌘P` | `Ctrl+P` |
| Chung | Phím tắt | `⌘/` | `Ctrl+/` |
| Grid | Áp dụng thay đổi | `⌘S` | `Ctrl+S` |
| Grid | Làm mới | `⌘R` / `F5` | `Ctrl+R` / `F5` |
| Grid | Bỏ thay đổi | `⌘⇧Z` | `Ctrl+Shift+Z` |
| Grid | Thêm dòng | `⌘I` | `Ctrl+I` |
| Grid | Xoá dòng | `⌘⌫` | `Ctrl+Delete` |
| Grid | Copy dạng INSERT | `⌘⇧C` | `Ctrl+Shift+C` |
| Cây | Làm mới | `F5` / `⌘R` | `F5` / `Ctrl+R` |
| Cây | Mở | `Enter` | `Enter` |
| Editor | Chạy câu / phần bôi đen | `⌘↵` | `Ctrl+Enter` |
| Editor | Chạy tất cả | `⌘⇧↵` | `Ctrl+Shift+Enter` |
| Editor | Format SQL | `⌘⇧F` | `Ctrl+Shift+F` |
| Editor | Lưu query | `⌘S` | `Ctrl+S` |
| Editor | Bật/tắt comment | `⌘/` | `Ctrl+/` |

Nguồn chuẩn: [`ui/src/lib/shortcuts.ts`](ui/src/lib/shortcuts.ts).

### Ngôn ngữ và theme

Tiếng Việt và English (`ui/src/i18n/{vi,en}.json`). Mặc định theo hệ thống; đổi ở **Settings**, không cần khởi động lại. Theme sáng / tối theo hệ thống.

## Bảo mật

- **Bí mật không rời khỏi Rust.** Webview không bao giờ nhận lại mật khẩu đã lưu; ô mật khẩu chỉ gửi xuống những gì bạn vừa nhập. Lỗi trả về dạng mã và được dịch ở UI.
- **Lưu trữ local được mã hoá.** `profile.db` là database SQLCipher (gồm cả bảng `secrets`). Khoá ngẫu nhiên 256-bit nằm trong keychain của hệ điều hành hoặc được bọc bằng master password (age). `app.json` không chứa bí mật.
- **Chỉ có export mã hoá.** File `.ncprofile` dùng age với passphrase từ 12 ký tự.
- **Log và lịch sử được che** theo các mẫu mật khẩu đã biết.
- **Webview chặt:** CSP nghiêm ngặt, Tauri capability tối thiểu, không tải nội dung từ ngoài.
- **Không telemetry, không tự cập nhật.**
- Dependency được kiểm tra bằng `cargo deny` và `pnpm audit`.

## Kiểm thử

```sh
cargo test --workspace                          # unit test + test với fake driver, không cần Docker
cargo test --workspace --features integration   # MySQL / PostgreSQL / SSH thật trong Docker
pnpm -C ui test                                 # kiểm tra key i18n + Vitest
pnpm -C ui e2e                                  # WebdriverIO + tauri-driver (CI Linux / Windows)
```

- Integration test khởi chạy container (MySQL 5.7 và 8.0, PostgreSQL 12 và 16, một OpenSSH server, một image MySQL 5.7 có TLS). Build trước các image chỉ dùng cho test bằng `scripts/build-test-images.sh`.
- Muốn chạy integration test MySQL trên một server có sẵn, đặt `NC_TEST_MYSQL_URL` (ví dụ `mysql://user:pass@127.0.0.1:3306`) chỉ trong shell của bạn. Không commit biến này.

### Kết quả

| Bộ test | Kết quả | Nguồn |
|---|---|---|
| `cargo test --workspace -q` | **543 pass**, 0 fail, 2 ignored | Chạy ngày 2026-12-13, commit `face7d1`, macOS |
| `pnpm -C ui test` | **169 test pass** trong 41 file; kiểm tra i18n: 626 key ở cả hai ngôn ngữ | Chạy ngày 2026-12-13, commit `face7d1` |
| Integration (Docker), MySQL 5.7 và 8.0 | 58 pass (bộ integration của `nc-driver-mysql`, cả hai phiên bản) | Ghi trong báo cáo task 21, commit `ea47509` (2026-12-13); số test đã tăng thêm sau đó |
| Integration (Docker), PostgreSQL 12 và 16 | 46 pass (bộ integration của `nc-driver-postgres`, cả hai phiên bản) | Cùng báo cáo và commit |
| Test TLS MySQL 5.7 | Thêm ở `3f04e91` (image `mysql57-tls`: lỗi handshake và fallback của Prefer); pass tại commit đó | Báo cáo task 14 |
| Integration SSH tunnel | 15 pass, 1 ignored | Báo cáo task 13 |
| Coverage của `nc-core`, `nc-secrets`, `nc-profile` | **96,97 % số dòng** (ngưỡng: 80 %) | `cargo llvm-cov`, báo cáo task 26 (đến commit `b9b0784`); chưa chạy lại |
| E2E (`ui/e2e`) | **Chưa chạy lần nào** | Xem bên dưới |

Các dòng integration và coverage là số liệu *đã ghi lại* gần nhất trong báo cáo phát triển (lưu cục bộ, không nằm trong repo), không phải kết quả chạy mới; mỗi số gắn với commit mà nó lấy ra. Các spec E2E (`ui/e2e`, WebdriverIO + tauri-driver) chỉ chạy trên CI Linux và Windows vì tauri-driver không hỗ trợ macOS, và **chưa chạy lần nào**. macOS được kiểm tra tay theo [docs/acceptance/phase-1.md](docs/acceptance/phase-1.md).

## Cấu trúc dự án

| Đường dẫn | Vai trò |
|---|---|
| `crates/nc-core` | Trait driver, mô hình giá trị, bộ phân loại và tách câu SQL, che bí mật, `FakeDriver` |
| `crates/nc-driver-mysql` | Driver MySQL / MariaDB |
| `crates/nc-driver-postgres` | Driver PostgreSQL |
| `crates/nc-profile` | Database profile mã hoá (SQLCipher), migration, export / import |
| `crates/nc-secrets` | Key vault (keychain OS, master password) và kho bí mật |
| `crates/nc-tunnel` | SSH tunnel và xử lý known_hosts |
| `crates/nc-testkit` | Tiện ích test và image Docker (sshd, MySQL 5.7 TLS) |
| `src-tauri` | App desktop (`nc-app`): Tauri command, engine chạy query, logging |
| `ui` | Frontend React + TypeScript (Vite, CodeMirror, glide-data-grid, i18next) và spec E2E |
| `scripts` | Build image test, SQL seed 1 triệu dòng, cập nhật RDS CA |
| `docs` | Spec, plan, hướng dẫn cài đặt, checklist nghiệm thu |

## Tài liệu

- Spec thiết kế: [docs/superpowers/specs/2026-12-12-navichicken-design.md](docs/superpowers/specs/2026-12-12-navichicken-design.md)
- Plan Phase 1: [docs/superpowers/plans/2026-12-12-navichicken-phase-1.md](docs/superpowers/plans/2026-12-12-navichicken-phase-1.md)
- Hướng dẫn cài đặt: [docs/INSTALL.md](docs/INSTALL.md)
- Checklist nghiệm thu: [docs/acceptance/phase-1.md](docs/acceptance/phase-1.md)

## Lộ trình

- **Phase 1** (đã xong trên nhánh này): nền móng, MySQL và PostgreSQL.
- **Phase 2:** Redis và MongoDB (duyệt key, console, xem document, editor find / aggregate).
- **Phase 3:** thiết kế bảng, editor DDL, import / export dữ liệu (CSV, JSON, SQL, xlsx), dump SQL và chạy file lớn, quản lý user và quyền.
- **Phase 4:** compare schema, sinh script đồng bộ.
- **Phase 5:** clone database và chuyển dữ liệu (cùng engine trước, khác engine ở 5b).
- **Để sau:** đăng nhập RDS bằng IAM, SSH jump host, Redis Sentinel, compare dữ liệu, sơ đồ ER, thêm datasource, tự cập nhật.

## Giấy phép

Giấy phép MIT — xem [LICENSE](LICENSE).
