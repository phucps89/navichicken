# Checklist nghiệm thu Phase 3a

Danh sách này bám theo phần **Nghiệm thu 3a** của thiết kế Phase 3a
(`docs/superpowers/specs/2026-12-15-navichicken-phase-3a-design.md`, §9), cộng thêm các mục
về an toàn và những thứ chỉ app thật mới cho thấy. Chạy trên cả ba nền tảng trước khi tag
bản có Phase 3a. Mỗi ô ghi **✓** (đạt) hoặc **✗** (không đạt, kèm ghi chú). Dòng nào chỉ áp
dụng cho một nền tảng thì các ô còn lại ghi **—**.

`ui/e2e/designer.e2e.ts` trên CI (Linux và Windows) tự kiểm tra một phần của mục 1 và 2.
Spec này **chưa chạy lần nào**: khi chạy xanh trên CI thì ghi lại ở đây. macOS không có
tauri-driver nên phải chạy tay toàn bộ. Nên dùng bản đã đóng gói (`.dmg` / `.msi` /
`.AppImage` / `.deb`).

**Bản build:** `v_____` · **Người kiểm tra:** ______ · **Ngày:** ______

| # | Tiêu chí | macOS | Windows | Linux |
|---|---|:---:|:---:|:---:|
| 1 | Tạo bảng có khoá ngoại bằng designer; DDL trên server khớp bản xem trước (MySQL và PostgreSQL) | | | |
| 2 | Đổi tên cột trên bảng có dữ liệu: một câu đổi tên, dữ liệu còn nguyên | | | |
| 3 | MySQL 8: ALTER cần khoá bị chặn mặc định, chạy được khi chọn **Chạy lại có khoá** | | | |
| 4 | Prod: mọi thao tác DDL đều hỏi xác nhận | | | |
| 5 | PostgreSQL: câu ghi lại bảng bị chặn, chạy được khi chọn **Chạy có khoá** | | | |
| 6 | PostgreSQL: bảng bị session khác khoá thì báo "Bảng đang bận" sau lock timeout | | | |
| 7 | Cấu trúc bị đổi ở nơi khác: không ghi đè; **Tải lại** giữ nguyên lần đổi tên chưa chạy | | | |
| 8 | Bản nháp còn nguyên sau khi thoát và mở lại app | | | |
| 9 | Chuyển charset: xem trước liệt kê các cột bị ảnh hưởng, có cảnh báo mất dữ liệu | | | |
| 10 | MySQL: sửa routine có `DEFINER` lạ dừng lại trước `DROP`, routine còn nguyên | | | |
| 11 | PostgreSQL: các hàm overload hiện riêng, sửa đúng overload | | | |
| 12 | Prod: xoá database / schema bắt gõ lại tên | | | |
| 13 | Kết nối chỉ đọc chặn mọi DDL | | | |
| 14 | Tên cột đang gõ dở được ghi nhận khi chuyển tab, đóng cửa sổ, thoát app (WebKit) | | | |
| 15 | Banner khôi phục định nghĩa gốc còn sau khi khởi động lại; **Áp dụng** bị tắt | | | |
| 16 | Xác nhận sau **Chạy lại có khoá** hiện câu bị server từ chối là *Khoá bảng* | | | |
| 17 | Dòng "hoán đổi tên có thể đã chạy" còn sau khi khởi động lại | | | |
| 18 | macOS 13.3: app chạy được với WebKit tối thiểu (Safari 16.4) | | — | — |

Ghi chú cho các ô ✗:

-

---

## Chuẩn bị: chạy an toàn, không đụng dữ liệu thật

Chạy app với **thư mục dữ liệu tạm** (`NC_DATA_DIR`, đường dẫn tuyệt đối) và một profile
khoá bằng **master password**, như mục **Chuẩn bị** trong [phase-1.md](phase-1.md).

Chỉ dùng **server test dùng một lần**, không bao giờ chạy trên database có dữ liệu thật.
Các port dưới đây khác port mặc định để không đụng server đang chạy trên máy:

```sh
docker run -d --name nc-accept-mysql -e MYSQL_ROOT_PASSWORD=acceptTest3a -e MYSQL_DATABASE=accept -p 127.0.0.1:13306:3306 mysql:8.0
docker run -d --name nc-accept-pg -e POSTGRES_PASSWORD=acceptTest3a -e POSTGRES_DB=accept -p 127.0.0.1:15432:5432 postgres:16
```

Kết nối: `mysql://root:acceptTest3a@127.0.0.1:13306/accept` và
`postgres://postgres:acceptTest3a@127.0.0.1:15432/accept`, môi trường **Dev** trừ khi mục
ghi khác. Mở shell trên server:

```sh
docker exec -it nc-accept-mysql mysql -uroot -pacceptTest3a accept
docker exec -it nc-accept-pg psql -U postgres accept
```

Dọn sau khi xong: `docker rm -fv nc-accept-mysql nc-accept-pg`.

---

## Cách kiểm tra từng mục

**1. Bảng mới có khoá ngoại.** Trên server: `CREATE TABLE customers (id int PRIMARY KEY);`
Trong app: chuột phải nhóm **Bảng** → **Tạo bảng**, tên `orders`, cột `id` (khoá chính, tự
tăng / identity) và `customer_id` (cùng kiểu với `customers.id`), tab **Index** thêm index trên
`customer_id` (MySQL bắt buộc: thiếu thì app báo khoá ngoại cần index và không có câu nào để
chạy), tab **Khoá ngoại** thêm khoá trỏ tới `customers(id)`. **Xem trước & áp dụng**: thấy
`CREATE TABLE`, index và `FOREIGN KEY`. Áp dụng,
rồi so với `SHOW CREATE TABLE orders;` (MySQL) hoặc `\d orders` (PostgreSQL): tên, kiểu, khoá
và khoá ngoại khớp.

**2. Đổi tên cột.** `INSERT INTO customers VALUES (1); INSERT INTO orders (customer_id) VALUES (1);`
**Thiết kế bảng** `orders`, đổi `customer_id` thành `customer`. Xem trước chỉ có một câu đổi
tên (`RENAME COLUMN` hoặc `CHANGE COLUMN`), không có `DROP`. Áp dụng;
`SELECT customer FROM orders;` trả về dòng cũ.

**3. MySQL bị chặn mặc định.** Thêm vào `orders` một cột `qty int` không thuộc khoá nào, áp
dụng. Đổi kiểu `qty` thành `bigint` rồi áp dụng: server từ chối, app báo không chạy online
được và đưa nút **Chạy lại có khoá**; cấu trúc chưa đổi (`SHOW CREATE TABLE`). Bấm nút, xem
trước lại (không còn `ALGORITHM` / `LOCK`), áp dụng: thành công. Thêm cột `customer2 int` cùng
một index trên nó và áp dụng, rồi thêm khoá ngoại `customer2` → `customers(id)` (bảng đang có
dữ liệu) và áp dụng: bị chặn ngay với hộp **Chạy có khoá**.

**4. Prod.** Tạo kết nối thứ hai tới cùng server, môi trường **Prod**. Thử: thêm cột, tạo view,
sửa view, đổi tên bảng, xoá bảng. Mỗi thao tác đều hiện hộp xác nhận trước khi chạy; bấm
**Huỷ** thì server không đổi. Xoá bảng bắt gõ lại tên bảng.

**5. PostgreSQL bị chặn mặc định.** Trên `orders` có dữ liệu, thêm cột `qty int` không thuộc
khoá nào và áp dụng; rồi đổi `qty` thành `bigint`. Áp dụng: hộp liệt kê câu cần khoá, không có
gì chạy. **Chạy có khoá**, xem trước lại, áp dụng: thành công.

**6. Lock timeout.** Trong `psql`: `BEGIN; SELECT * FROM orders;` và giữ
nguyên transaction (đủ để chặn `ALTER TABLE`, không chặn app đọc cấu trúc). Trong app thêm một cột vào `orders` rồi áp dụng: sau khoảng 5 s (**Cài đặt → Thời gian
chờ khoá DDL**) báo "Bảng đang bận", app không treo. `ROLLBACK;` rồi áp dụng lại: thành công.

**7. Thay đổi đồng thời.** Trong designer đổi tên một cột nhưng chưa áp dụng. Trên server:
`ALTER TABLE orders ADD COLUMN extra int;`. Áp dụng (hoặc đợi xem trước): app báo bảng đã đổi,
không chạy gì. **Tải lại**: thấy cột `extra`, và lần đổi tên vẫn là đổi tên trong xem trước.

**8. Bản nháp qua khởi động lại.** Sửa một bảng và tạo một bảng mới dở dang, mở thêm tab sửa
view. Thoát app (⌘Q / Alt+F4), mở lại: cả ba tab còn nguyên nội dung.

**9. Charset (MySQL).** Bảng có cột chữ với collation riêng và dữ liệu tiếng Việt. **Tuỳ chọn** →
**Chuyển dữ liệu sang charset…**, chọn `latin1`. Hộp thoại và xem trước nêu tên cột có collation
riêng, có nhãn *Có thể mất dữ liệu*, hộp xác nhận có cảnh báo đỏ kể cả trên Dev. Bấm **Huỷ**.

**10. DEFINER lạ (MySQL).** Bằng root: `CREATE PROCEDURE p() SELECT 1;` rồi
`CREATE USER 'low'@'%' IDENTIFIED BY 'acceptTest3a'; GRANT SELECT, CREATE ROUTINE, ALTER ROUTINE, EXECUTE ON accept.* TO 'low'@'%'; GRANT SHOW_ROUTINE ON *.* TO 'low'@'%';`
Kết nối bằng `low`, **Sửa** `p`, đổi thân, áp dụng: báo lỗi (kiểm tra thử thất bại hoặc không
được đặt DEFINER), không xoá gì. `SHOW CREATE PROCEDURE p;` không đổi, không còn procedure tạm
`p__nc_probe_…`.

**11. Overload (PostgreSQL).** `CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql AS 'select a';`
và `CREATE FUNCTION f(a text) RETURNS text LANGUAGE sql AS 'select a';`. Cây hiện hai dòng `f`
kèm tham số. **Sửa** bản `text`, đổi thân, áp dụng: bản `int` không đổi. Đổi kiểu tham số: xem
trước có xoá overload cũ và tạo mới, có cảnh báo.

**12. Xoá database / schema trên Prod.** Tạo database (MySQL) và schema (PostgreSQL) tên
`nc_drop_me`, rồi xoá qua kết nối Prod: nút xác nhận chỉ bật khi gõ đúng tên. **Huỷ** một lần
(còn nguyên), rồi xoá thật.

**13. Chỉ đọc.** Kết nối **chỉ đọc**: designer không sửa và không áp dụng được, editor đối tượng
không áp dụng được, xoá / đổi tên từ explorer bị chặn. Server không đổi.

**14. Tên cột đang gõ (WebKit).** Trong designer, gõ tên cột mới và **không** bấm Enter hay
click ra ngoài, rồi lần lượt: (a) chuyển sang tab khác bằng click và bằng phím tắt, quay lại:
tên còn; (b) đóng cửa sổ, mở lại: tên còn; (c) thoát bằng ⌘Q / menu Quit, mở lại: tên còn. Lặp
lại với gõ tiếng Việt đang dở (bộ gõ chưa commit).

**15. Banner khôi phục.** Cần một lần tạo lại mà app không biết kết quả. Đặt **Cài đặt → Thời
gian chờ khoá DDL** = 600. Bằng root: `CREATE TABLE t (a int);
CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW SET @x = 1;`. Trong một session khác giữ
khoá metadata: `BEGIN; SELECT * FROM t;`. Trong app **Sửa** `trg`, đổi thân, **Áp dụng**, xác
nhận, và khi app còn đang chờ thì thoát app. `ROLLBACK;`, mở lại app: tab trigger có banner nói
đối tượng có thể đã bị xoá, kèm định nghĩa gốc; **Áp dụng** bị tắt; đóng tab thì bị hỏi trước;
**Đóng tất cả tab** nói rõ có tab giữ định nghĩa gốc. Kiểm tra `SHOW TRIGGERS;`, khôi phục nếu
cần, rồi **Tải lại** hoặc **Đã khôi phục / Bỏ**.

**16. Câu bị từ chối trong xác nhận.** Làm lại mục 3 trên kết nối **Prod**: sau **Chạy lại có
khoá** và **Áp dụng**, hộp xác nhận hiện câu đó là *Khoá bảng* kèm giải thích server đã từ chối
chạy online. Huỷ rồi áp dụng lại: vẫn hiện như vậy.

**17. Hoán đổi tên qua khởi động lại.** Trên MySQL: `CREATE TABLE s (a int, b int);
INSERT INTO s VALUES (1, 2);`, lock timeout 600 như mục 15. Trong designer hoán đổi tên
(`a`→`tmp`, `b`→`a`, `tmp`→`b`). Session khác: `BEGIN; SELECT * FROM s;`. **Áp dụng**, khi app
còn đang chờ thì thoát app. `ROLLBACK;`, mở lại app: dòng "lần hoán đổi tên này có thể đã chạy"
hiện, **Áp dụng** bị tắt. Khởi động lại lần nữa: dòng đó vẫn hiện cho tới khi chọn **Giữ chờ áp
dụng** hoặc **Bỏ hoán đổi**. Đối chiếu `SELECT * FROM s;` trước khi chọn.

**18. WebKit tối thiểu (macOS 13.3).** Giao diện dùng `Array.at`, `findLastIndex` (Safari 15.4),
`toSpliced` (Safari 16.0), và Tailwind 4 cần Safari 16.4, nên `tauri.conf.json` đặt
`minimumSystemVersion` là 13.3, bản macOS đầu tiên có sẵn Safari 16.4. Trên macOS 13.3 (Safari
gốc): mở designer, thêm / xoá / đổi thứ tự cột, index và khoá ngoại, giao diện có style, không có
lỗi. Ghi phiên bản đã thử, và nếu không có máy macOS 13.3 thì ghi "chưa kiểm tra".
