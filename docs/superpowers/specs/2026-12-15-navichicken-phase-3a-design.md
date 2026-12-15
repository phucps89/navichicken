# Navichicken Phase 3a: quản lý cấu trúc SQL — thiết kế

Bổ sung cho spec chính `docs/superpowers/specs/2026-12-12-navichicken-design.md` (gọi tắt "spec"), mục 15 Phase 3. Phase 3 được tách làm hai: **3a — cấu trúc** (tài liệu này) và **3b — dữ liệu** (export/import, dump, chạy file SQL lớn; thiết kế sau). Mọi quy tắc của spec (an toàn mục 10, bí mật mục 11, i18n, test mục 16) vẫn áp dụng; tài liệu này chỉ ghi phần mới hoặc phần đã quyết khác đi.

## 1. Mục đích

Người dùng (developer/DBA) cần sửa **cấu trúc** MySQL và PostgreSQL ngay trong app, kể cả **bảng đang có dữ liệu trên Prod**, mà không phải tự viết `ALTER TABLE` và không sợ vô tình khoá bảng lâu hoặc mất dữ liệu. 3a cũng đặt nền móng (`SchemaModel`, bộ so sánh, bộ sinh DDL) mà Phase 4 (compare schema) và Phase 5 (clone) dùng lại.

## 2. Mục tiêu, không làm, không được xảy ra

**Mục tiêu**
1. Trình thiết kế bảng: tạo bảng mới và sửa bảng có sẵn — cột (tên, kiểu, nullable, default, auto-increment/identity, comment), khoá chính, index (unique, nhiều cột, kiểu index cơ bản), khoá ngoại (ON DELETE/UPDATE), check constraint, tuỳ chọn bảng (MySQL: engine, charset, collation, comment, auto_increment; PG: comment, tablespace nếu có). Xem trước DDL kèm nhãn mức độ trước khi áp dụng.
2. Tạo/sửa/xoá view, routine (procedure/function) và trigger bằng editor SQL có template.
3. Tạo/xoá database (MySQL) và database/schema (PG); đổi charset/collation mặc định của database MySQL; xem/đặt owner, encoding khi tạo database PG.
4. Xoá và đổi tên bảng từ explorer.

**Không làm trong 3a**
- Quản lý user và quyền (để thành phần riêng sau 3b).
- Import/export/dump/chạy file SQL lớn (3b).
- Compare schema, clone (Phase 4, 5) — chỉ dựng nền dùng chung.
- Tích hợp gh-ost / pt-online-schema-change.
- Partition, sequence/kiểu tuỳ biến PG trong designer (chỉ xem DDL như Phase 1); generated column, sửa partition: ngoài phạm vi, designer hiện chúng chỉ đọc và giữ nguyên.

**Không được xảy ra (anti-goals)**
- Áp dụng một thay đổi mà người dùng không nhìn thấy trong phần xem trước.
- Đổi tên cột/index bị sinh thành xoá + tạo (mất dữ liệu).
- Âm thầm khoá bảng trên server vì app đoán sai mức độ của một ALTER.
- Ghi đè thay đổi cấu trúc người khác vừa làm trên server trong lúc người dùng đang sửa.
- Mất các thay đổi đang soạn dở khi app đóng/mở lại.
- Designer làm rơi thuộc tính mà nó không hiểu (generated column, partition, collation cột...) khi sinh DDL.

## 3. Các cách đã cân nhắc (Approaches)

1. **Mô hình schema + so sánh hai trạng thái** *(đã chọn)*: driver đọc cấu trúc vào `SchemaModel`; designer sửa bản sao có mã định danh ổn định; `nc-diff` so sánh gốc ↔ bản sửa ra `SchemaDiff`; driver `render_changes` sinh DDL theo engine/phiên bản kèm nhãn mức độ. Phase 4 dùng lại nguyên khối; Phase 5 dùng lại `load_model`. Tốn công nhất lúc đầu (mỗi driver phải đọc đủ và chuẩn hoá).
2. **Ghi lại từng thao tác**: designer ghi "thêm cột / đổi tên / đổi kiểu..." và driver sinh DDL từng thao tác. Nhanh hơn cho 3a nhưng Phase 4 vẫn phải xây mô hình + diff, sinh ra hai bộ sinh DDL dễ lệch nhau.
3. **Chỉ sinh văn bản DDL cho người dùng tự sửa**: loại vì không cho sửa bảng thật có cảnh báo.

Người dùng chọn cách 1 (theo đề xuất, khớp spec mục 7.3).

## 4. Mức bảo vệ khi ALTER bảng thật (đã chọn: mức B)

Ba mức đã cân nhắc: A chỉ cảnh báo; **B cảnh báo + để server tự chặn** *(đã chọn)*; C thêm gh-ost/pt-osc (để sau).

- **Nhãn mức độ** cho mỗi câu DDL trong phần xem trước, do driver tính theo engine và phiên bản server:
  - `Instant` — chỉ đổi metadata (vd. MySQL 8.0.12+ thêm cột cuối bảng ALGORITHM=INSTANT; PG 11+ thêm cột có default không volatile).
  - `InPlace` — không ghi lại bảng, có thể chạy lâu nhưng không khoá ghi (MySQL INPLACE + LOCK=NONE; PG `CREATE INDEX CONCURRENTLY`).
  - `Rewrite` — phải ghi lại toàn bộ bảng.
  - `Locking` — khoá ghi (hoặc khoá hoàn toàn) trong lúc chạy.
  - `DataLoss` (cờ riêng, cộng thêm) — có thể mất/cắt dữ liệu: xoá cột/bảng/index unique, thu hẹp kiểu/độ dài/độ chính xác, đổi kiểu không tương thích, `NULL` → `NOT NULL` khi có thể có NULL, đổi charset làm hỏng ký tự.
  - Kèm một câu giải thích ngắn (i18n en/vi).
- **MySQL**: mỗi `ALTER TABLE` mặc định mang `ALGORITHM=INSTANT` hoặc `ALGORITHM=INPLACE, LOCK=NONE` theo nhãn dự đoán. Nếu server từ chối ("ALGORITHM=... is not supported..." / tương tự), app hiện lỗi dễ hiểu và cho chọn **"Chạy lại kiểu có khoá"** (bỏ mệnh đề, hoặc `ALGORITHM=COPY`), lựa chọn này đi qua cổng an toàn như một DDL mới. MySQL 5.7 không có INSTANT: chỉ dùng INPLACE/COPY. MariaDB best-effort: dùng cùng cú pháp khi server hỗ trợ.
- **PostgreSQL**: mỗi lần áp dụng chạy trong session có `SET lock_timeout = '5s'` (mặc định, chỉnh được trong cài đặt) và `statement_timeout` theo query timeout của kết nối. Hết `lock_timeout` → lỗi "bảng đang bận, thử lại sau", không treo truy vấn khác. Index mới dùng `CREATE INDEX CONCURRENTLY` (ngoài transaction) khi bảng đã có dữ liệu. **Vì PG không có cơ chế để server từ chối như `ALGORITHM/LOCK`, câu có nhãn `Rewrite` hoặc `Locking` bị chặn mặc định ở mọi môi trường** và chỉ chạy khi người dùng chủ động chọn "Chạy kiểu có khoá" (giống MySQL) *(người dùng chọn)*.
- **MySQL** cũng đặt `lock_wait_timeout` ngắn (mặc định 5 s, cùng cài đặt) cho session áp dụng, để khoá metadata không dồn ứ ngay cả với `INSTANT` *(quyết định của người viết)*.
- **Transaction**: PG — các câu không có `CONCURRENTLY` chạy trong một transaction (DDL của PG là transactional), lỗi thì rollback hết. MySQL — DDL tự commit từng câu: chạy tuần tự, dừng ở câu lỗi đầu tiên, báo rõ câu nào đã chạy và câu nào chưa, rồi tải lại cấu trúc từ server.
- **Cổng an toàn** (spec mục 10, đã có từ Phase 1/2 — `safety_gate`, `gated`): mọi DDL trên Prod phải xác nhận; `DROP` ở mọi môi trường phải xác nhận, và trên **Prod** `DROP TABLE`/`DROP DATABASE`/`DROP SCHEMA` phải gõ lại tên (giữ đúng quy tắc spec mục 10, không đổi luật lõi); câu có `DataLoss` hiện cảnh báo đỏ trong hộp xác nhận ở **mọi môi trường** và luôn phải xác nhận; kết nối chỉ đọc chặn hết.
- **Khoá ngoại**: designer chỉ sửa đúng bảng đang mở. Thay đổi một cột/khoá đang được khoá ngoại của **bảng khác** trỏ tới (đổi kiểu, xoá, đổi PK) bị chặn, kèm danh sách bảng trỏ tới. Thêm khoá ngoại vào bảng MySQL đã có dữ liệu luôn đi đường "Chạy kiểu có khoá" (`ALGORITHM=COPY`); app không bao giờ tắt `foreign_key_checks` *(người dùng chọn)*.
- **Chạy dở và chạy lại**: sau khi MySQL dừng giữa chừng hoặc người dùng chọn "Chạy kiểu có khoá", app đọc lại cấu trúc từ server, ghép bản nháp vào (mục 5), rồi **xem trước lại từ đầu** — những câu đã chạy không còn trong danh sách *(quyết định của người viết)*.

## 5. Trình thiết kế bảng (UI)

```
┌ Thiết kế: shop.orders  [Prod] ─────────────────────────────────┐
│ [Cột] [Index] [Khoá ngoại] [Check] [Tuỳ chọn] [Xem trước DDL]  │
├────────────────────────────────────────────────────────────────┤
│ #  Tên        Kiểu          Null  Default   Khoá  Comment      │
│ 1  id         bigint        ☐               PK                 │
│ 2  customer   int           ☐                     ← đã đổi tên │
│ 3  note       varchar(255)  ☑     NULL            + cột mới    │
│ [+ Thêm cột] [↑] [↓] [Xoá]                                     │
├────────────────────────────────────────────────────────────────┤
│ 3 thay đổi · ⚠ 1 ghi lại cả bảng · ⛔ 0 mất dữ liệu             │
│                         [Huỷ thay đổi]   [Xem trước & áp dụng] │
└────────────────────────────────────────────────────────────────┘
```

- Mở từ cây explorer: chuột phải bảng → "Thiết kế bảng"; chuột phải database/schema → "Bảng mới". Tab kind mới `table_design` (một tab cho mỗi bảng; bảng mới có tab riêng).
- Mỗi cột/index/khoá ngoại/check mang **mã định danh ổn định** từ lúc mở; đổi tên = cùng mã, tên mới → `RENAME COLUMN`/`RENAME INDEX` (MySQL 5.7: `CHANGE COLUMN` giữ nguyên định nghĩa).
- Thanh tóm tắt luôn hiện số thay đổi và số câu `Rewrite`/`Locking`/`DataLoss`.
- Tab "Xem trước DDL": danh sách câu lệnh theo đúng thứ tự sẽ chạy, mỗi câu có nhãn và giải thích; chỉ đọc (sửa tay DDL thì mở sang editor SQL bằng nút "Mở trong editor" — khi đó là câu SQL thường đi qua cổng an toàn của editor).
- Kiểm tra hợp lệ trước khi cho áp dụng: tên trùng, kiểu không hợp lệ cho engine, khoá ngoại trỏ cột không cùng kiểu, PK rỗng khi có auto-increment... báo ngay trên ô.
- **Thay đổi dang dở** tự lưu như tab editor (spec: 3 giây vào `profile.db`), khôi phục khi mở lại app.
- **Phát hiện thay đổi đồng thời**: lúc mở lưu "dấu vân tay" của cấu trúc bảng (băm của `SchemaModel` đã chuẩn hoá, không tính giá trị `AUTO_INCREMENT` hiện tại). Trước khi áp dụng, đọc lại cấu trúc; khác dấu vân tay → không chạy, báo "cấu trúc bảng đã thay đổi trên server" và cho tải lại.
- **Ghép bản nháp vào cấu trúc mới** *(quyết định của người viết)*: autosave lưu **bản gốc lúc mở (kèm mã định danh)** và **bản nháp**. Khi tải lại (thay đổi đồng thời, chạy dở, mở lại app), app khớp từng phần tử của cấu trúc mới với bản gốc theo tên gốc để **giữ nguyên mã định danh**, rồi áp lại những thay đổi trong bản nháp lên cấu trúc mới; phần nào không ghép được (phần tử bị người khác xoá/đổi) được đánh dấu xung đột để người dùng xử lý từng mục. Nhờ giữ mã định danh, một lần đổi tên chưa chạy vẫn là đổi tên sau khi tải lại.
- Bảng mới: DDL là `CREATE TABLE` (+ index/khoá ngoại theo thứ tự hợp lệ); nhãn `Instant`.
- Thuộc tính designer không hiểu (generated column, partition, collation riêng của cột, option lạ): hiện chỉ đọc, **giữ nguyên** khi sinh DDL; nếu một thay đổi buộc phải tái tạo định nghĩa cột có thuộc tính lạ thì designer chặn thay đổi đó và giải thích, thay vì làm rơi thuộc tính.
- **Charset/collation của bảng MySQL** *(quyết định của người viết)*: ô trong tab Tuỳ chọn chỉ đổi **mặc định** (`DEFAULT CHARSET/COLLATE`, nhãn `Instant`, chỉ ảnh hưởng cột tạo sau). Chuyển dữ liệu sang charset khác là thao tác riêng "Chuyển dữ liệu sang charset…" (`CONVERT TO CHARACTER SET`), nhãn `Rewrite` + `DataLoss`, và xem trước liệt kê những cột có collation riêng sẽ bị đổi.
- **Xoá và đổi tên bảng** từ explorer thuộc 3a *(quyết định của người viết)*: "Xoá bảng" (`DROP TABLE`, qua cổng an toàn) và "Đổi tên bảng" (`RENAME TABLE` / `ALTER TABLE … RENAME TO`); tab thiết kế đang mở của bảng đó được báo để tải lại. `TRUNCATE` là thao tác dữ liệu, không thuộc 3a.
- PG không cho đổi thứ tự cột: nút ↑/↓ chỉ có với MySQL (`AFTER`/`FIRST`), với PG hiện lý do *(quyết định của người viết)*.

## 6. View, routine, trigger

- Chuột phải nhóm "Views/Routines/Triggers" → "Mới…" mở editor SQL điền sẵn template theo engine; chuột phải đối tượng → "Sửa" mở editor với DDL hiện có (từ `object_ddl`, Phase 1).
- Áp dụng: MySQL view `CREATE OR REPLACE VIEW`; MySQL routine/trigger không có OR REPLACE → `DROP` + `CREATE` trong cùng lần áp dụng, hộp xác nhận nói rõ đối tượng bị tạo lại (quyền GRANT riêng trên routine có thể mất — cảnh báo). PG: `CREATE OR REPLACE` cho view/function/procedure khi chữ ký không đổi; đổi chữ ký → `DROP` + `CREATE` có cảnh báo; trigger PG `CREATE OR REPLACE TRIGGER` (PG 14+) hoặc drop + create.
- **MySQL `DROP` + `CREATE` không mất đối tượng** *(người dùng chọn)*: giữ nguyên `DEFINER` như DDL gốc. **Routine**: trước khi `DROP`, app tạo một bản tên tạm (cùng thân, cùng definer) để kiểm tra cú pháp và quyền, xoá bản tạm, rồi mới `DROP` + `CREATE` bản thật; bản tạm lỗi → dừng, bản thật không bị đụng. **Trigger**: không tạo bản tạm (trigger tạm sẽ chạy với dữ liệu thật); app kiểm tra trước quyền tạo với `DEFINER` đó (definer là user hiện tại, hoặc có `SET_USER_ID`/`SUPER`) và từ chối trước khi `DROP` nếu thiếu. Nếu `CREATE` vẫn lỗi sau `DROP`, app báo rõ và hiện DDL gốc để khôi phục.
- **Nhận diện đối tượng khi sửa** *(quyết định của người viết)*: tab sửa lưu danh tính gốc (loại, schema, tên, và chữ ký với hàm/procedure PG). Explorer liệt kê **từng overload** của hàm PG riêng (`ObjectRef` mang thêm chữ ký). App chỉ đọc phần đầu câu `CREATE` (loại, tên, chữ ký) để so với danh tính gốc: đổi tên trong văn bản ở chế độ "Sửa" bị từ chối (muốn tạo đối tượng mới thì dùng "Mới…"); chữ ký PG đổi → `DROP` + `CREATE` có cảnh báo. Văn bản có thêm câu sau (vd. `COMMENT ON`, `GRANT`) được chạy theo thứ tự, mỗi câu qua cổng an toàn.
- Xoá: qua cổng an toàn (xác nhận ở mọi môi trường như `DROP`).
- Dùng cùng cơ chế phân tách câu lệnh của editor; thân routine MySQL cần `DELIMITER` — app tự xử lý (gửi một câu `CREATE PROCEDURE` nguyên khối, không cần người dùng gõ `DELIMITER`).

## 7. Database và schema

- MySQL: tạo database (tên, charset, collation — danh sách lấy từ server); đổi charset/collation mặc định (`ALTER DATABASE`, cảnh báo chỉ ảnh hưởng bảng tạo sau); xoá (xác nhận ở mọi môi trường, gõ lại tên trên Prod).
- PG: tạo database (tên, owner, encoding, locale/template khi server cho phép); tạo/xoá schema (`CREATE SCHEMA`, `DROP SCHEMA` — có tuỳ chọn `CASCADE` hiển thị rõ; xác nhận ở mọi môi trường, gõ lại tên trên Prod); không đổi encoding database sau khi tạo (PG không hỗ trợ).
- Cây explorer tải lại sau mỗi thay đổi.

## 8. Kiến trúc (theo spec mục 5–7)

- **`nc-core`**: kiểu `SchemaModel` (spec 7.3: `Table`, `Column`, `PrimaryKey`, `Index`, `ForeignKey`, `Check`, `TableOptions`, `View`, `Routine`, `Trigger`; `Sequence`/`CustomType` khai báo cho Phase 4 nhưng 3a chỉ đọc), mỗi phần tử có `id` ổn định trong phạm vi một phiên thiết kế; `SchemaDiff` (danh sách thay đổi có kiểu); `DdlStatement { sql, impact: Impact, data_loss: bool, explain_key, params, transactional: bool }`; mở rộng trait `SchemaIntrospector` với `load_model(scope)` và `SqlDialect`/driver với `render_changes(diff, opts) -> Vec<DdlStatement>`.
- **`nc-diff`** (crate mới, spec mục 5): so sánh hai `SchemaModel` → `SchemaDiff`, dùng `id` để nhận đổi tên; không phụ thuộc driver. Thứ tự thay đổi an toàn (gỡ FK → sửa/xoá → tạo → thêm FK) đặt ở đây để Phase 4 dùng lại.
- **Driver MySQL / PG**: `load_model` đọc `information_schema` / `pg_catalog` và **chuẩn hoá** (spec 7.3, vd. `int(11)` ≡ `int` trên MySQL 8, alias kiểu PG); `render_changes` sinh DDL theo phiên bản server và tính nhãn `Impact`/`DataLoss`.
- **App (`src-tauri`)**: lệnh mới (đăng ký đủ 3 nơi) — `load_table_model`, `preview_table_changes` (trả câu DDL + nhãn + dấu vân tay), `apply_table_changes` (kiểm dấu vân tay → gated → chạy theo quy tắc mục 4), `create_database`/`alter_database`/`drop_database`, `create_schema`/`drop_schema`, `apply_object_ddl` (view/routine/trigger). Tất cả đi qua `gated` (Phase 2 Task 17) với payload mô tả đủ câu lệnh sẽ chạy.
- **UI**: tab `table_design`, các dialog database/schema, menu explorer, template editor; i18n en/vi; autosave mở rộng cho tab mới (thay đổi đang soạn lưu dạng JSON của bản sửa + dấu vân tay gốc).

## 9. Kiểm thử và nghiệm thu

- Unit: chuẩn hoá schema (MySQL 5.7/8.0/8.4, PG 12–17), `nc-diff` (đổi tên vs xoá+thêm, thứ tự FK), DDL sinh ra (snapshot `insta` cho từng phiên bản), nhãn `Impact`/`DataLoss` (bảng tình huống), template.
- Integration (testcontainers): MySQL 5.7 + 8.0, PG 12 + 16 — tạo bảng có FK bằng mô hình → áp dụng → `load_model` lại khớp; đổi tên cột giữ dữ liệu; MySQL ALTER bị server từ chối với `LOCK=NONE` rồi "chạy lại kiểu có khoá"; PG câu `Rewrite` bị chặn mặc định rồi chạy khi chọn "chạy kiểu có khoá"; PG `lock_timeout` khi bảng bị khoá bởi session khác; phát hiện thay đổi đồng thời và ghép bản nháp sau khi tải lại (đổi tên chưa chạy vẫn là đổi tên); MySQL sửa routine với `DEFINER` không đủ quyền → dừng trước `DROP`, routine còn nguyên.
- Frontend (Vitest) và E2E (Linux/Windows): tạo bảng có FK qua designer, sửa cột, xem trước, áp dụng.
- **Nghiệm thu 3a** (từ spec Phase 3, phần cấu trúc): tạo bảng mới có FK bằng designer và DDL trên server khớp; đổi tên cột trên bảng có dữ liệu giữ nguyên dữ liệu; một ALTER cần khoá trên MySQL 8 bị chặn mặc định và chạy được khi chọn "chạy lại kiểu có khoá"; trên Prod mọi thao tác đều đi qua xác nhận.

## 10. Để người làm tự quyết

Cấu trúc chi tiết của kiểu Rust/TS, tên file, cách vẽ lưới cột (dùng lại Glide hay bảng HTML có ô nhập), danh sách kiểu dữ liệu gợi ý theo engine, nội dung template cụ thể, ngưỡng "bảng đã có dữ liệu" để chọn `CONCURRENTLY`, cách băm dấu vân tay — miễn là giữ đúng các quyết định ở mục 2–9.
