[English](README.md) | Tiếng Việt

# Navichicken

Navichicken là một ứng dụng desktop quản lý database nhanh và an toàn cho **MySQL**, **PostgreSQL** (kể cả AWS RDS), **Redis** và **MongoDB**, viết bằng **Rust** và **Tauri 2**. App chạy trên macOS, Windows và Linux. Mục tiêu là dùng hằng ngày với nhiều database cùng lúc, và chia sẻ profile kết nối cho đồng nghiệp mà không bao giờ để lộ mật khẩu. Bí mật chỉ nằm ở backend Rust, database profile trên máy được mã hoá, và kết nối production có các lớp bảo vệ chống thao tác phá hoại nhầm.

> Trạng thái: Phase 1 (nền móng, MySQL + PostgreSQL) và Phase 2 (Redis + MongoDB) đã làm xong trên nhánh `feat/phase-2`; Phase 3a (quản lý cấu trúc) đã làm xong trên nhánh `feat/phase-3a`, [checklist nghiệm thu](docs/acceptance/phase-3a.md) chưa chạy. Phiên bản 0.1.0; tag `v0.2.0` chỉ được tạo khi [checklist nghiệm thu Phase 2](docs/acceptance/phase-2.md) đạt trên cả ba nền tảng.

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

## Tính năng (Phase 2)

- **Redis** (6 và 7): standalone, TLS (`rediss://`), ACL user và mật khẩu, chọn database index, qua SSH tunnel; kết nối thẳng tới Redis Cluster (không bao giờ qua SSH).
  - **Duyệt key:** key chỉ được đọc bằng `SCAN` (mỗi lần bấm đọc thêm một trang, lọc theo pattern và theo kiểu), hiển thị dạng cây tách theo dấu phân cách (mặc định `:`, chỉnh được theo từng kết nối). App không bao giờ gửi `KEYS`.
  - **Xem và sửa** string (text, JSON, hex), hash, list, set, sorted set và stream (kèm consumer group); TTL (xem, đặt, bỏ), đổi tên, xoá, thêm key mới. Giá trị lớn được đọc theo từng cửa sổ và bản xem trước, không bao giờ đọc hết một lúc.
  - **Console** có lịch sử (phím lên / xuống), transaction `MULTI` và nút Stop; bảng thông tin server gồm `INFO`, danh sách client và slow log.
- **MongoDB** (5 đến 8): URI `mongodb://` và `mongodb+srv://` hoặc điền form, TLS, `authSource`, replica set, qua SSH tunnel (một server, `directConnection`).
  - **Explorer:** database, collection, view, time-series collection và index.
  - **Tab collection:** filter / projection / sort / skip / limit, đếm số document, mỗi trang 500 document dạng bảng hoặc cây JSON; thêm, sửa (cả document dạng shell JSON, hoặc từng field trong bảng mà giữ nguyên kiểu BSON) và xoá document, thao tác nào cũng được xem lại trước khi chạy.
  - **Tab query:** `find` và `aggregate` (pipeline là một mảng JSON, có gợi ý stage), `explain` (kế hoạch truy vấn hoặc thống kê thực thi).
  - **Index:** tạo (key, tên, unique, sparse, TTL) và xoá. **Export** kết quả ra Extended JSON hoặc CSV.
  - Không có shell JavaScript (không có mongosh): mọi thao tác đi qua các editor JSON có cấu trúc, nhờ vậy lệnh ghi luôn phân loại được.
- **Cùng quy tắc an toàn** như SQL: kết nối chỉ đọc được cưỡng chế ở app và một lần nữa trong driver (lệnh ghi Redis, lệnh ghi Mongo và `$out` / `$merge`), Prod hỏi trước mọi lệnh ghi, `FLUSHDB` / `FLUSHALL` luôn hỏi, `FLUSHALL` trên Prod bắt gõ lại tên kết nối.
- Mật khẩu dán trong URI `redis://`, `rediss://`, `mongodb://` hay `mongodb+srv://` được đưa vào kho bí mật đã mã hoá, giống mật khẩu SQL; dòng console có bí mật (`AUTH`, `CONFIG SET requirepass`, …) được che trong lịch sử.

## Tính năng (Phase 3a)

- **Trình thiết kế bảng** (MySQL, PostgreSQL): cột, khoá chính, index, khoá ngoại, check và tuỳ chọn bảng, cho cả bảng mới và bảng có sẵn. Mọi câu lệnh đều được xem trước kèm mức độ ảnh hưởng (tức thì, tại chỗ, ghi lại bảng, khoá bảng) và cờ mất dữ liệu trước khi chạy.
- **View, routine, trigger:** editor có template cho đối tượng mới và sửa đối tượng có sẵn.
- **Database và schema:** tạo, xoá, đổi charset mặc định của database MySQL, đổi tên và xoá bảng từ explorer.

## Ảnh demo

Ảnh được chụp từ app đang chạy (macOS, bản dev, thư mục dữ liệu cô lập, không có dữ liệu thật).

![Hộp thoại tạo profile: chọn keychain hệ thống hoặc master password](docs/screenshots/new-profile.png)
*Tạo profile: bảo vệ khoá profile bằng keychain của hệ thống hoặc bằng master password.*

## Cài đặt

### Cách A: tải bản phát hành

Tải bản cài ở trang **Releases** của repo (do `.github/workflows/release.yml` tạo khi đẩy tag `v*`):

| Hệ điều hành | File |
|---|---|
| macOS 13.3 trở lên (Apple Silicon và Intel) | `Navichicken_<phiên bản>_universal.dmg` |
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

Tạo bằng **New connection**. Chọn loại (MySQL, PostgreSQL, Redis hoặc MongoDB), hoặc dán một URI (`mysql://`, `postgres://`, `redis://`, `rediss://`, `mongodb://`, `mongodb+srv://`): loại kết nối tự đổi theo scheme của URI. Sau đó:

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

### Thiết kế bảng

Mở từ cây explorer: **Thiết kế bảng** trên một bảng, hoặc **Tạo bảng** trên database (MySQL), schema (PostgreSQL) hay nhóm **Bảng**. Sửa ở các tab con rồi bấm **Xem trước & áp dụng**: **Xem trước DDL** liệt kê các câu theo đúng thứ tự sẽ chạy. Chỉ những câu đó được chạy; nếu chúng không còn khớp với bản đã xem thì không chạy gì và bạn xem trước lại. **Mở trong trình soạn thảo** chép chúng sang tab query. Đổi tên được gửi là đổi tên, không bao giờ là xoá rồi tạo lại.

- **Nhãn mức độ:** *Tức thì*, *Tại chỗ (trực tuyến)*, *Ghi lại toàn bộ bảng*, *Khoá bảng*, cộng cờ đỏ *Có thể mất dữ liệu*. Đây là dự đoán theo engine và phiên bản server.
- **Mặc định bị chặn.** Trên PostgreSQL, câu ghi lại hoặc khoá bảng không chạy, ở mọi môi trường, cho tới khi bạn chọn **Chạy có khoá**. Trên MySQL, `ALTER TABLE` yêu cầu server chạy online (`ALGORITHM=INSTANT`, hoặc `INPLACE, LOCK=NONE`), nên server từ chối thay vì khoá; khi đó app đưa ra **Chạy lại có khoá**. Thêm khoá ngoại vào bảng MySQL đã có dữ liệu cần **Chạy có khoá** ngay từ đầu. Lựa chọn chỉ áp dụng cho lần apply kế tiếp: khi đang bật, designer báo rõ và có nút **Về chế độ an toàn**; mọi kết quả apply, lần tải lại hay khởi động lại đều đưa về chế độ an toàn.
- **Chờ khoá** tối đa 5 s (**Cài đặt → Thời gian chờ khoá DDL**, 1 đến 600 s), quá thì báo bảng đang bận.
- **Chạy dở.** MySQL commit từng câu: dừng ở câu lỗi đầu tiên, đọc lại bảng và phần xem trước chỉ còn những gì chưa chạy. PostgreSQL chạy trong một transaction và rollback khi lỗi; `CREATE INDEX CONCURRENTLY` và bước validate ràng buộc chạy sau đó, nên nếu chúng lỗi thì các thay đổi trước vẫn giữ (index dở dang hoặc ràng buộc chưa validate bị gỡ). Mất kết nối và không rõ kết quả thì phải reload trước khi apply tiếp.
- **Thay đổi đồng thời.** Nếu bảng đã đổi trên server từ lúc mở, không chạy gì. **Tải lại** đọc lại và đặt các thay đổi đang soạn lên trên (đổi tên chưa chạy vẫn là đổi tên); phần không ghép được sẽ được liệt kê để bạn quyết định.
- **Bản nháp** tự lưu mỗi 3 giây và khôi phục khi mở lại app. Đóng tab thì bỏ bản nháp.
- **Xác nhận:** mọi câu DDL trên Prod; lệnh xoá và câu có thể mất dữ liệu ở mọi môi trường; trên Prod, xoá bảng, database hay schema phải gõ lại tên. Kết nối chỉ đọc không chạy DDL nào.
- **Khoá ngoại trên MySQL** cần một index bắt đầu bằng các cột của nó. Designer không tự thêm: hãy thêm ở tab **Index**, nếu không thiết kế bị từ chối.
- **Giới hạn:** chỉ sửa bảng đang mở (đổi cột đang được khoá ngoại của bảng khác trỏ tới bị từ chối); PostgreSQL không đổi được thứ tự cột; cột generated, partition và thuộc tính app không tái tạo được thì chỉ đọc hoặc thay đổi bị từ chối.

### View, routine, trigger

Chọn **Tạo mới…** trên nhóm View, Thủ tục, Hàm hay Trigger (mở template), **Sửa** trên đối tượng, **Xoá…** để xoá. **Áp dụng** luôn xem trước các câu lệnh. Không cần `DELIMITER`. Ở chế độ sửa không đổi tên được đối tượng. Nếu đối tượng đã đổi trên server từ lúc mở, không chạy gì; **Tải lại** thay văn bản của bạn bằng bản trên server (có hỏi trước).

- **View MySQL** dùng `CREATE OR REPLACE`. **Routine và trigger MySQL** không có replace nên bị xoá rồi tạo lại: quyền GRANT trên routine bị mất, và lời gọi hay lệnh ghi trong khoảng đó không thấy đối tượng.
  - Routine được tạo thử dưới tên tạm (rồi xoá); thử lỗi thì bản thật không bị đụng.
  - `DEFINER` giữ nguyên như đã viết. Nếu user của bạn không được phép đặt nó thì không xoá gì.
  - Nếu định nghĩa mới lỗi sau khi đã xoá, app chạy lại định nghĩa gốc. Nếu không chạy lại được, hoặc không rõ kết quả, tab giữ định nghĩa gốc, cả qua lần khởi động lại, tới khi bạn bỏ nó, và **Áp dụng** bị tắt trong lúc đó. Đóng tab này sẽ được hỏi trước.
- **PostgreSQL** dùng `CREATE OR REPLACE` khi được (trigger từ bản 14, không thì xoá và tạo trong một transaction). Hàm overload được liệt kê riêng, kèm tham số. Đổi tham số sẽ xoá overload cũ và tạo cái mới. Không sửa được thân `BEGIN ATOMIC`.

### Redis

- **Kết nối:** chế độ Standalone hoặc Cluster, database index (cluster chỉ có database 0), ACL user và mật khẩu, TLS, dấu phân cách key. Redis Cluster phải kết nối thẳng: không đi qua SSH tunnel được (các node trả về địa chỉ nội bộ của chúng), và form có báo điều này.
- **Duyệt key:** mở một database (`db0 (n)` dưới tên kết nối) để có tab của nó với ba phần: **Keys**, **Console** và **Server**. Gõ pattern (kiểu glob, mặc định `*`), chọn kiểu nếu muốn, rồi bấm **Scan**: mỗi lần bấm đọc thêm một trang bằng `SCAN`, nên duyệt database có hàng triệu key cũng không làm nghẽn server. Key được gom thành thư mục theo dấu phân cách. Key không phải text hợp lệ được hiển thị dạng escape (`"\xff\x00k"`) và được giữ nguyên từng byte.
- **Xem giá trị:** string dạng text, JSON hoặc hex; hash hoặc set theo trang 100 phần tử, có lọc theo pattern; sorted set theo cửa sổ 100 hạng, tăng hoặc giảm dần (score giữ nguyên dạng chuỗi chính xác); list theo cửa sổ 100 chỉ số (nhảy tới chỉ số, thêm vào đầu hoặc cuối, sửa, xoá phần tử); stream mới nhất trước, kèm consumer group. Giá trị trên 64 KiB chỉ gửi bản xem trước kèm độ dài thật; **Load full** đọc đầy đủ một giá trị (tối đa 64 MiB). Mỗi phần tử được sửa trong một hộp thoại, dạng text hoặc dạng byte escape.
- **Thao tác với key:** đặt hoặc bỏ TTL, đổi tên, xoá, **New key** (mọi kiểu, kèm giá trị đầu tiên và TTL tuỳ chọn). **Xoá key trong trình duyệt key luôn hỏi xác nhận**, ở mọi môi trường.
- **Console:** mỗi dòng một lệnh, Enter để chạy, phím lên / xuống gọi lại các dòng trước (lưu trong lịch sử profile, đã che bí mật). Dùng được `MULTI` / `EXEC`; dấu nhắc cho biết đang mở transaction. **Stop** bỏ lệnh đang chạy (Redis không có cách huỷ phía server; app bỏ kết nối riêng của console và mở kết nối mới cho dòng tiếp theo). Console từ chối `KEYS` (hãy dùng trình duyệt key), `MONITOR`, `SUBSCRIBE` và `AUTH`. `DEL` và `UNLINK` trong console là lệnh ghi bình thường: bị chặn trên kết nối chỉ đọc và chỉ hỏi xác nhận trên Prod, khác với nút Delete của trình duyệt key.
- **Server:** `INFO` (có ô lọc field), danh sách client và slow log; với cluster thì chọn node.

### MongoDB

- **Kết nối:** dán URI `mongodb://` hoặc `mongodb+srv://`, hoặc điền form (host, port, user, `authSource`, replica set, `directConnection`, TLS). URI có nhiều host hoặc có option lạ được giữ nguyên dạng URI (đã bỏ mật khẩu). Qua SSH tunnel MongoDB chỉ tới được một server, nên app luôn đặt `directConnection=true`.
- **Phương án dự phòng cho SRV:** một số mạng (client zero trust, DNS nội bộ công ty) không trả lời được truy vấn SRV của `mongodb+srv://`. Khi đó kết nối báo lỗi "The mongodb+srv:// address could not be resolved" và form gợi ý cách thay thế: URI `mongodb://` liệt kê các host, kèm `tls=true` và `replicaSet` (xem [docs/INSTALL.md](docs/INSTALL.md)).
- **Tab collection:** bấm đúp vào một collection (hoặc **Open data**). Thanh query nhận filter, projection và sort dạng shell JSON (`{status: "paid"}`, `ObjectId("…")`, `ISODate("…")`), cùng skip và limit; **Count** đếm số document khớp filter. Kết quả theo trang 500 document, dạng bảng hoặc cây JSON.
- **Sửa dữ liệu:** **Insert** nhận một document hoặc một mảng; **Edit** mở document đang chọn dạng shell JSON; bấm đúp một ô để sửa riêng field đó mà vẫn giữ kiểu BSON (Int32 vẫn là Int32, Decimal128 vẫn là Decimal128). Lệnh ghi nào cũng được hiện đúng thao tác sẽ chạy (`insertMany`, `replaceOne`, `updateOne`, `deleteMany`) trước khi bấm **Save**; **Delete** luôn hỏi xác nhận. Document đã bị người khác sửa sau lúc tải sẽ không bị ghi đè: app đọc lại trang.
- **Tab query:** chọn **New query here** trên một collection. Chuyển giữa **Find** và **Aggregate** (pipeline là mảng JSON các stage, gõ `$` để có gợi ý stage). `⌘↵` / `Ctrl+Enter` để chạy, **Cancel** dừng lệnh ngay trên server (`killOp`). **Explain** hiện kế hoạch được chọn (kế hoạch truy vấn hoặc thống kê thực thi).
- **Index:** phần **Indexes** của tab collection liệt kê index; tạo mới (key, tên, unique, sparse, TTL) hoặc xoá.
- **Export:** **Export** ghi kết quả ra JSON (Extended JSON chuẩn, không mất dữ liệu) hoặc CSV.

### Giới hạn đã biết (Phase 2)

- Export từ **tab collection** chỉ gồm trang đang hiển thị (tối đa 500 document). Muốn export nhiều hơn, chạy find trong **tab query** rồi export ở đó.
- Document lớn hơn khoảng **8 MiB** không thay thế được từ hộp thoại **Edit** (lệnh thay thế có kiểm tra mang theo document hai lần nên server từ chối); sửa từng field trong bảng vẫn được.

### An toàn khi làm việc với production

| Cơ chế | Hành vi |
|---|---|
| Màu môi trường | Prod đỏ, Staging cam, Dev xanh, ở tab, thanh trạng thái, header editor và cây kết nối. Tiêu đề cửa sổ có `[PROD]`. |
| Chỉ đọc | Lệnh ghi bị chặn bởi bộ phân loại ở client và cả bởi session phía server (transaction `READ ONLY` / `default_transaction_read_only`). |
| Lệnh nguy hiểm | `DROP`, `TRUNCATE`, `DELETE` / `UPDATE` không có `WHERE` luôn hỏi xác nhận, hiện câu lệnh và tên kết nối. |
| Kết nối Prod | Mọi lệnh ghi hoặc DDL đều hỏi xác nhận; các lệnh phá hoại nhất yêu cầu **gõ lại tên đối tượng**. |
| Redis | Chế độ chỉ đọc chặn mọi lệnh ghi, kể cả lệnh xếp hàng trong `MULTI`, lệnh trong `EVAL` / `FCALL`, hay lệnh không nhận ra (lệnh lạ được coi là lệnh ghi). `FLUSHDB` / `FLUSHALL` luôn hỏi; trên Prod, `FLUSHALL` bắt gõ lại **tên kết nối**. Xoá key từ trình duyệt key luôn hỏi. |
| MongoDB | Chế độ chỉ đọc chặn insert, update, delete, thay đổi index và pipeline có `$out` / `$merge` (ở bất kỳ vị trí nào trong pipeline), ở app và một lần nữa trong driver. Xoá document luôn hỏi. |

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
| Grid | Tìm trong dữ liệu | `⌘F` | `Ctrl+F` |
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
cargo test --workspace --features integration   # MySQL / PostgreSQL / Redis / MongoDB / SSH thật trong Docker
pnpm -C ui test                                 # kiểm tra key i18n + Vitest
pnpm -C ui e2e                                  # WebdriverIO + tauri-driver (CI Linux / Windows)
```

- Integration test khởi chạy container (MySQL 5.7 và 8.0, PostgreSQL 12 và 16, Redis 7.2 và 6.2, một Redis Cluster ba node, MongoDB 7.0 và 5.0, một OpenSSH server, một image MySQL 5.7 có TLS). Build trước các image chỉ dùng cho test bằng `scripts/build-test-images.sh`. Bộ test Redis và MongoDB chạy với `-- --test-threads=1`.
- Các spec E2E (`ui/e2e`) kiểm tra profile, query và sửa dữ liệu SQL, Redis (sửa hash, console, chặn lệnh ghi khi chỉ đọc) và MongoDB (insert, aggregate, sửa document). Trỏ chúng tới các server dùng một lần qua `NC_E2E_MYSQL_URI`, `NC_E2E_POSTGRES_URI`, `NC_E2E_REDIS_URI` và `NC_E2E_MONGO_URI` (xem `ui/e2e/env.ts`).
- Spec designer (`ui/e2e/designer.e2e.ts`) tạo bảng có khoá ngoại và đổi tên cột trên MySQL và PostgreSQL. Integration test của app (`cargo test -p nc-app --features integration -- --test-threads=1`) gồm cả bộ DDL.
- Muốn chạy integration test MySQL trên một server có sẵn, đặt `NC_TEST_MYSQL_URL` (ví dụ `mysql://user:pass@127.0.0.1:3306`) chỉ trong shell của bạn. Không commit biến này.

### Kết quả

| Bộ test | Kết quả | Nguồn |
|---|---|---|
| `cargo test --workspace -q` | **853 pass**, 0 fail, 2 ignored | Chạy ngày 2026-12-14, commit `f22e10c` cộng thay đổi docs/E2E của Phase 2, macOS |
| `pnpm -C ui test` | **455 test pass** trong 80 file; kiểm tra i18n: 1107 key ở cả hai ngôn ngữ | Chạy ngày 2026-12-14, cùng mã nguồn |
| Integration (Docker), Redis 7.2 / 6.2 / Cluster | 39 pass (`nc-driver-redis --test redis`, `--test-threads=1`); 2 test chỉ pass khi chạy lại, sau lỗi ánh xạ port của Docker Desktop | Chạy ngày 2026-12-14, cùng mã nguồn, macOS |
| Integration (Docker), MongoDB 7.0 / 5.0 | 32 pass (`nc-driver-mongo --test mongo`, `--test-threads=1`); 1 test chỉ pass khi chạy lại, sau cùng lỗi Docker đó | Chạy ngày 2026-12-14, cùng mã nguồn, macOS |
| Integration (Docker), MySQL 5.7 và 8.0 | 58 pass (bộ integration của `nc-driver-mysql`, cả hai phiên bản) | Ghi trong báo cáo task 21, commit `ea47509` (2026-12-13); số test đã tăng thêm sau đó |
| Integration (Docker), PostgreSQL 12 và 16 | 46 pass (bộ integration của `nc-driver-postgres`, cả hai phiên bản) | Cùng báo cáo và commit |
| Test TLS MySQL 5.7 | Thêm ở `3f04e91` (image `mysql57-tls`: lỗi handshake và fallback của Prefer); pass tại commit đó | Báo cáo task 14 |
| Integration SSH tunnel | 15 pass, 1 ignored | Báo cáo task 13 |
| Coverage của `nc-core`, `nc-secrets`, `nc-profile` | **96,97 % số dòng** (ngưỡng: 80 %) | `cargo llvm-cov`, báo cáo task 26 (đến commit `b9b0784`); chưa chạy lại |
| E2E (`ui/e2e`) | **Chưa chạy lần nào** | Xem bên dưới |

Các dòng integration MySQL, PostgreSQL, TLS, SSH và coverage là số liệu *đã ghi lại* gần nhất trong báo cáo phát triển (lưu cục bộ, không nằm trong repo), không phải kết quả chạy mới; mỗi số gắn với commit mà nó lấy ra. Các spec E2E (`ui/e2e`, WebdriverIO + tauri-driver) chỉ chạy trên CI Linux và Windows vì tauri-driver không hỗ trợ macOS, và **chưa chạy lần nào** (spec Redis chỉ chạy trên Linux). macOS được kiểm tra tay theo [docs/acceptance/phase-1.md](docs/acceptance/phase-1.md) và [docs/acceptance/phase-2.md](docs/acceptance/phase-2.md).

## Cấu trúc dự án

| Đường dẫn | Vai trò |
|---|---|
| `crates/nc-core` | Trait driver, mô hình giá trị, bộ phân loại và tách câu SQL, che bí mật, `FakeDriver` |
| `crates/nc-driver-mysql` | Driver MySQL / MariaDB |
| `crates/nc-driver-postgres` | Driver PostgreSQL |
| `crates/nc-driver-redis` | Driver Redis (standalone và cluster, duyệt key, console) |
| `crates/nc-driver-mongo` | Driver MongoDB (find, aggregate, explain, ghi dữ liệu, index) |
| `crates/nc-profile` | Database profile mã hoá (SQLCipher), migration, export / import |
| `crates/nc-secrets` | Key vault (keychain OS, master password) và kho bí mật |
| `crates/nc-tunnel` | SSH tunnel và xử lý known_hosts |
| `crates/nc-testkit` | Tiện ích test và image Docker (sshd, MySQL 5.7 TLS, Redis Cluster) |
| `src-tauri` | App desktop (`nc-app`): Tauri command, engine chạy query, logging |
| `ui` | Frontend React + TypeScript (Vite, CodeMirror, glide-data-grid, i18next) và spec E2E |
| `scripts` | Build image test, SQL seed 1 triệu dòng, cập nhật RDS CA |
| `docs` | Spec, plan, hướng dẫn cài đặt, checklist nghiệm thu |

## Tài liệu

- Spec thiết kế: [docs/superpowers/specs/2026-12-12-navichicken-design.md](docs/superpowers/specs/2026-12-12-navichicken-design.md)
- Plan Phase 1: [docs/superpowers/plans/2026-12-12-navichicken-phase-1.md](docs/superpowers/plans/2026-12-12-navichicken-phase-1.md)
- Plan Phase 2: [docs/superpowers/plans/2026-12-13-navichicken-phase-2.md](docs/superpowers/plans/2026-12-13-navichicken-phase-2.md)
- Hướng dẫn cài đặt: [docs/INSTALL.md](docs/INSTALL.md)
- Thiết kế và plan Phase 3a: [thiết kế](docs/superpowers/specs/2026-12-15-navichicken-phase-3a-design.md), [plan](docs/superpowers/plans/2026-12-15-navichicken-phase-3a.md)
- Checklist nghiệm thu: [Phase 1](docs/acceptance/phase-1.md), [Phase 2](docs/acceptance/phase-2.md), [Phase 3a](docs/acceptance/phase-3a.md)

## Lộ trình

- **Phase 1** (đã xong): nền móng, MySQL và PostgreSQL.
- **Phase 2** (đã xong trên nhánh này, chờ nghiệm thu): Redis và MongoDB (duyệt key, console, xem document, editor find / aggregate).
- **Phase 3a** (đã làm xong, chờ nghiệm thu): thiết kế bảng, editor view / routine / trigger, quản lý database và schema.
- **Phase 3b:** import / export dữ liệu (CSV, JSON, SQL, xlsx), dump SQL và chạy file lớn; user và quyền để sau.
- **Phase 4:** compare schema, sinh script đồng bộ.
- **Phase 5:** clone database và chuyển dữ liệu (cùng engine trước, khác engine ở 5b).
- **Để sau:** đăng nhập RDS bằng IAM, SSH jump host, Redis Sentinel, shell MongoDB (chỉ khi vẫn phân loại được lệnh ghi), compare dữ liệu, sơ đồ ER, thêm datasource, tự cập nhật.

## Giấy phép

Giấy phép MIT — xem [LICENSE](LICENSE).
