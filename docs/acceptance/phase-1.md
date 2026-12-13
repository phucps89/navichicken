# Checklist nghiệm thu Phase 1

Danh sách này bám theo phần **Nghiệm thu** của Phase 1 trong spec
(`docs/superpowers/specs/2026-12-12-navichicken-design.md`, §15). Mỗi bản phát hành chạy
checklist trên cả ba nền tảng. Mỗi ô ghi **✓** (đạt) hoặc **✗** (không đạt, kèm ghi chú
ở cuối file). Dòng nào chỉ áp dụng cho một nền tảng thì các ô còn lại ghi **—**.

E2E trên CI (`ui/e2e`, chạy trên Windows và Linux) đã tự động kiểm tra một phần các
mục: chạy query, sửa ô, export/import profile, `DELETE` bị chặn, vault master
password. Checklist này vẫn phải chạy tay: trên macOS (tauri-driver không hỗ trợ
macOS), với database thật của team, và với bản đã đóng gói (`.dmg` / `.msi` /
`.AppImage` / `.deb`) thay vì bản debug.

**Bản build:** `v_____` · **Người kiểm tra:** ______ · **Ngày:** ______

| # | Tiêu chí (spec §15, Phase 1) | macOS | Windows | Linux |
|---|---|:---:|:---:|:---:|
| 1 | Qua mạng zero trust, kết nối được tới database test thật của team (RDS **MySQL** và RDS **Postgres**) bằng host/user/password | | | |
| 2 | Cùng hai kết nối đó, bật TLS **Verify CA and host name** (`VerifyFull`) với CA bundle RDS có sẵn trong app: vẫn kết nối được | | | |
| 3 | SSH tunnel (key có passphrase, password, agent; host key mới / host key bị đổi) chạy đúng với container OpenSSH trong integration test | | | |
| 4 | Linux không có Secret Service: app tự chuyển sang khoá profile bằng master password, các bước còn lại vẫn chạy | — | — | |
| 5 | Mở bảng **1 triệu dòng**: trang đầu hiện trong **< 1 giây** trên LAN (không tính thời gian server xử lý), cuộn grid không giật | | | |
| 6 | Query chạy **60 giây**: UI vẫn thao tác được; bấm **Stop** thì query dừng trên server | | | |
| 7 | Export profile trên máy A, import trên máy B: kết nối được mà không phải nhập lại mật khẩu | | | |
| 8 | Mở file `.ncprofile` bằng text editor: không thấy mật khẩu nào | | | |
| 9 | Grep toàn bộ thư mục dữ liệu của app và thư mục log tìm mật khẩu test: **0 kết quả** | | | |
| 10 | Kết nối **Prod chỉ đọc**: `DELETE` bị chặn ở client | | | |
| 11 | Kết nối Prod chỉ đọc: nếu bỏ qua được client thì server vẫn từ chối ghi (phiên được đặt read-only) | | | |
| 12 | Kill app khi đang soạn query; mở lại thì tab vẫn còn, đủ nội dung | | | |

Ghi chú cho các ô ✗:

-

---

## Chuẩn bị: chạy an toàn, không đụng dữ liệu thật

Mọi bước bên dưới chạy app với **thư mục dữ liệu tạm** (`NC_DATA_DIR`) và **profile
khoá bằng master password**. Cách này giữ an toàn vì ba lý do:

- Profile, lịch sử, tab và log đều nằm trong thư mục tạm. Dữ liệu thật trong thư mục
  mặc định (xem `docs/INSTALL.md`) không bị đọc hay ghi.
- Profile master password không tạo mục nào trong Keychain / Credential Manager /
  Secret Service thật.
- Kiểm tra xong, chỉ cần xoá thư mục tạm.

`NC_DATA_DIR` phải là đường dẫn tuyệt đối. Log nằm trong `$NC_DATA_DIR/logs`. Log có
dòng `data dir set by NC_DATA_DIR`, nhờ đó kiểm tra được app đã nhận biến.

**macOS** (Terminal):

```sh
export NC_DATA_DIR="$(mktemp -d)"
/Applications/Navichicken.app/Contents/MacOS/navichicken
```

**Windows** (PowerShell):

```powershell
$env:NC_DATA_DIR = (New-Item -ItemType Directory -Path "$env:TEMP\nc-accept-$(Get-Random)").FullName
& "$env:ProgramFiles\Navichicken\navichicken.exe"   # sửa đường dẫn nếu cài chỗ khác
```

**Linux**:

```sh
export NC_DATA_DIR="$(mktemp -d)"
./Navichicken_*_amd64.AppImage      # hoặc: navichicken  (bản cài từ .deb)
```

Trong app: **Profile → New profile…**, đặt tên `Acceptance`, chọn **A master password**,
rồi đặt một master password chỉ dùng cho lần kiểm tra này.

Dùng một **mật khẩu test dễ nhận ra** cho các kết nối (ví dụ tài khoản test riêng có mật
khẩu `Accept-Phase1-<ngày>`). Mục 9 sẽ grep đúng chuỗi này. Không dùng mật khẩu thật
của người dùng nào.

---

## Cách kiểm tra từng mục

**1–2. RDS qua zero trust, có `VerifyFull`.** Bật client zero trust của team. Tạo kết nối
MySQL và Postgres tới host RDS test (dán URI hoặc điền host/user/password), rồi bấm
**Test connection**: mọi bước phải đạt. Tiếp theo, ở tab **TLS**, chọn **Verify CA and
host name** và bật **Use the bundled Amazon RDS certificates** (hoặc bấm **Use RDS
settings** trên gợi ý RDS). Test lại, rồi mở kết nối và chạy `SELECT 1`.

**3. SSH tunnel.** Không có bastion thật, nên mục này nghiệm thu bằng integration test
với container OpenSSH:

```sh
scripts/build-test-images.sh
cargo test -p nc-tunnel --features integration
```

Job `integration` trên CI chạy test này trên Linux. Trên macOS và Windows, chạy lệnh trên
ở máy có Docker, rồi ghi ✓ nếu toàn bộ test SSH đạt.

**4. Linux không có Secret Service.** Cách chắc chắn nhất là dùng một máy (hoặc VM)
không cài GNOME Keyring/KWallet. Trên máy desktop thường, có thể chặn app tới session
D-Bus bằng một địa chỉ bus không tồn tại. Khi đó keyring không truy cập được:

```sh
NC_DATA_DIR="$(mktemp -d)" DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent ./Navichicken_*_amd64.AppImage
```

Mở **New profile…**: lựa chọn system keychain bị tắt và có thông báo phải dùng master
password. Tạo profile, tạo kết nối, chạy query, đóng app, mở lại và unlock bằng master
password. Mọi bước phải chạy được.

**5. Bảng 1 triệu dòng.** Tạo bảng trên database test trong LAN:

```sql
-- MySQL 8
SET SESSION cte_max_recursion_depth = 1000001;
CREATE TABLE big (id BIGINT PRIMARY KEY, payload VARCHAR(100));
INSERT INTO big
  WITH RECURSIVE seq (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 1000000)
  SELECT n, CONCAT('row-', n) FROM seq;

-- PostgreSQL
CREATE TABLE big (id BIGINT PRIMARY KEY, payload VARCHAR(100));
INSERT INTO big SELECT g, 'row-' || g FROM generate_series(1, 1000000) g;
```

Trong explorer, chuột phải bảng `big` và chọn **Open data**: trang đầu (500 dòng) hiện
trong dưới 1 giây. Kéo thanh cuộn nhanh xuống giữa rồi xuống cuối: grid không đứng hình,
các dòng hiện dần.

**6. Query 60 giây.** Chạy `SELECT SLEEP(60)` (MySQL) hoặc `SELECT pg_sleep(60)` (Postgres).
Trong lúc query chạy, mở tab khác, cuộn cây kết nối, mở Settings: UI phải phản hồi.
Bấm **Stop** (hoặc Esc). Từ một kết nối khác, kiểm tra query đã biến mất trên server:

```sql
SHOW PROCESSLIST;                                                    -- MySQL
SELECT pid, state, query FROM pg_stat_activity WHERE query LIKE '%pg_sleep%';  -- Postgres
```

**7–8. Export/import giữa hai máy.** Trên máy A: **Settings → Profile backup → Export
profile…**, giữ **Saved passwords and keys**, đặt passphrase (ít nhất 12 ký tự). Mở file
`.ncprofile` bằng text editor và tìm mật khẩu test: không được thấy (mục 8). Chép file
sang máy B (cũng chạy với `NC_DATA_DIR` tạm), chọn **Import profile…** → **A new
profile**. Mở một kết nối đã import: kết nối được ngay, không bị hỏi mật khẩu.

**9. Không có mật khẩu dạng plaintext trên đĩa.** Sau khi làm xong các mục trên (đã
kết nối, chạy query, export/import), đóng app rồi grep thư mục dữ liệu. Log nằm trong
đó:

```sh
grep -rla 'Accept-Phase1-<ngày>' "$NC_DATA_DIR"; echo "matches: $?"   # 1 = không tìm thấy
```

```powershell
Get-ChildItem -Recurse -File $env:NC_DATA_DIR | Select-String -SimpleMatch 'Accept-Phase1-<ngày>' -List
# không in ra dòng nào
```

Lặp lại với master password và passphrase export. Kết quả phải rỗng.

**10–11. Prod chỉ đọc.** Tạo kết nối với **Environment = Prod** và bật **Read-only
connection**. Mở kết nối, chạy `DELETE FROM big WHERE id = 1`: tab **Messages** báo câu
lệnh bị chặn, không có gì được thực thi, và dòng vẫn còn (`SELECT * FROM big WHERE id = 1`).
Với mục 11, trên chính kết nối đó, kiểm tra phiên đã ở chế độ read-only phía server:

```sql
SELECT @@transaction_read_only;        -- MySQL: 1
SHOW default_transaction_read_only;    -- Postgres: on
```

Integration test `mysql_read_only_session_rejects_dml` và `pg_read_only_rejects_ddl_and_dml`
(chạy bằng `cargo test --workspace --features integration`) kiểm tra rằng server từ chối
ghi trong phiên như vậy.

**12. Kill app khi đang soạn query.** Mở tab query, gõ vài dòng SQL. Đợi ít nhất 3 giây
(chu kỳ tự lưu tab), rồi kill tiến trình:

```sh
pkill -9 -x navichicken                    # macOS / Linux (tên tiến trình chính xác)
```

```powershell
taskkill /F /IM navichicken.exe            # Windows
```

Mở lại app (cùng `NC_DATA_DIR`) và unlock profile: tab vẫn còn, nội dung đúng như đã gõ.

---

## Dọn dẹp

Đóng app, rồi xoá thư mục tạm `$NC_DATA_DIR` (Windows: `$env:NC_DATA_DIR`). Xoá bảng
`big` và tài khoản test trên database nếu không dùng nữa.
