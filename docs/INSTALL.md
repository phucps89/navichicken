# Cài đặt Navichicken

Navichicken phát hành cho ba nền tảng. Bản cài lấy ở trang **Releases** của repo
(do workflow `.github/workflows/release.yml` tạo khi đẩy tag `v*`):

| Nền tảng | File | Ghi chú |
|---|---|---|
| macOS 13.3 trở lên (Apple Silicon và Intel) | `Navichicken_<phiên bản>_universal.dmg` | Ký bằng chứng chỉ tự ký của dự án, **không** notarize |
| Windows | `Navichicken_<phiên bản>_x64_en-US.msi` | **Chưa ký** |
| Linux | `Navichicken_<phiên bản>_amd64.AppImage`, `Navichicken_<phiên bản>_amd64.deb` | |

App không gửi telemetry và không tự cập nhật: muốn lên bản mới thì tải và cài đè bản mới.

---

## macOS

1. Mở file `.dmg`, kéo **Navichicken** vào thư mục **Applications**.
2. Mở app lần đầu. App không được Apple notarize, nên Gatekeeper sẽ chặn và báo
   không xác minh được nhà phát triển. Có hai cách để mở:
   - **Cách 1 (macOS 15 trở lên):** bấm **Done** để đóng thông báo, vào
     **System Settings → Privacy & Security**, kéo xuống phần **Security**. Ở dòng
     báo "Navichicken" bị chặn, bấm **Open Anyway**, xác nhận bằng mật khẩu hoặc
     Touch ID, rồi bấm **Open Anyway** thêm một lần nữa. Từ macOS 15, cách chuột
     phải → **Open** không còn bỏ qua được Gatekeeper.
   - **Cách 2 (Terminal):** gỡ cờ quarantine mà trình duyệt gắn vào app:

     ```sh
     xattr -dr com.apple.quarantine /Applications/Navichicken.app
     ```

3. Lần đầu app đọc khoá profile trong Keychain, macOS hỏi có cho phép không. Chọn
   **Always Allow**. Mọi bản phát hành đều được ký bằng **cùng một chứng chỉ**, nên
   khi cập nhật lên bản sau, Keychain sẽ không hỏi lại.

Chỉ cần làm bước 2 một lần cho mỗi bản tải về.

## Windows

1. Chạy file `.msi`. Bản cài chưa được ký số, nên Microsoft Defender SmartScreen sẽ
   hiện "Windows protected your PC".
2. Bấm **More info**, rồi bấm **Run anyway**.
3. Làm theo trình cài đặt. App nằm trong Start menu với tên **Navichicken**.

Khoá profile được cất trong Windows Credential Manager.

## Linux

**AppImage** (chạy được trên hầu hết các bản phân phối, không cần cài):

```sh
chmod +x Navichicken_*_amd64.AppImage
./Navichicken_*_amd64.AppImage
```

Nếu AppImage báo thiếu FUSE, cài gói `libfuse2` (Ubuntu 22.04: `sudo apt install libfuse2`;
Ubuntu 24.04: `sudo apt install libfuse2t64`).

**Gói `.deb`** (Debian, Ubuntu và các bản dựa trên chúng):

```sh
sudo apt install ./Navichicken_*_amd64.deb
```

**Khi máy không có Secret Service:** Navichicken cất khoá profile qua Secret Service
(GNOME Keyring, KWallet…). Máy không có dịch vụ này (máy chủ không có desktop, WSL, một
số window manager tối giản) thì app vẫn chạy: khi tạo profile, app chỉ cho chọn khoá
bằng **master password**. Bạn phải nhập mật khẩu này mỗi lần mở profile. **Quên master
password thì không khôi phục được profile**, nên hãy export profile định kỳ
(**Settings → Profile backup → Export profile…**) và cất file ở nơi an toàn.

---

## Dữ liệu và log

| Nền tảng | Thư mục dữ liệu (profile, `app.json`, log trong `logs/`) |
|---|---|
| macOS | `~/Library/Application Support/navichicken` |
| Windows | `%APPDATA%\navichicken` |
| Linux | `~/.local/share/navichicken` |

Biến môi trường `NC_DATA_DIR` thay toàn bộ thư mục này bằng một thư mục khác (phải là
**đường dẫn tuyệt đối**; đường dẫn tương đối bị bỏ qua và app ghi cảnh báo vào log).
Log cũng chuyển theo vào `$NC_DATA_DIR/logs`. E2E test và các checklist nghiệm thu
(`docs/acceptance/phase-1.md`, `docs/acceptance/phase-2.md`) dùng biến này để không đụng
tới dữ liệu thật.

---

## Xử lý sự cố: MongoDB `mongodb+srv://` qua mạng zero trust

**Triệu chứng.** Kết nối bằng URI `mongodb+srv://…` (ví dụ cluster MongoDB Atlas) báo
lỗi *"The mongodb+srv:// address could not be resolved. Enter a mongodb:// URI with the
list of hosts instead."* (mã lỗi `mongo.srv_lookup_failed`, xem trong log). Kết nối
MySQL/Postgres qua cùng mạng vẫn chạy bình thường.

**Nguyên nhân.** App phân giải tên host bằng resolver của hệ điều hành, nên đi đúng
đường của client zero trust. Riêng `mongodb+srv://` cần thêm một truy vấn DNS loại
**SRV** (danh sách host) và **TXT** (option như `replicaSet`, `authSource`). Truy vấn
này do driver MongoDB tự gửi tới DNS server, không qua resolver của hệ điều hành. Nhiều
client zero trust và DNS nội bộ chỉ trả lời bản ghi A/AAAA, nên truy vấn SRV thất bại.

**Cách sửa: dùng URI `mongodb://` liệt kê host.**

1. Lấy danh sách host và option. Cách dễ nhất với Atlas: **Connect → Drivers**, chọn một
   phiên bản driver cũ (chuỗi kết nối dạng `mongodb://`, không có `+srv`), rồi copy chuỗi
   đó. Hoặc tra trên một máy có DNS bình thường (tên cluster ví dụ là
   `cluster0.example.net`):

   ```sh
   nslookup -type=SRV _mongodb._tcp.cluster0.example.net   # các host và port
   nslookup -type=TXT cluster0.example.net                 # replicaSet=…&authSource=…
   ```

2. Ghép thành URI `mongodb://` với **đủ** các host, và thêm ba option mà `+srv` vốn tự
   bật:
   - `tls=true` (`mongodb+srv://` luôn bật TLS, còn `mongodb://` thì không);
   - `replicaSet=<tên trong bản ghi TXT>`;
   - `authSource=<giá trị trong bản ghi TXT>` (Atlas thường là `admin`).

   ```text
   mongodb://user@host-00.example.net:27017,host-01.example.net:27017,host-02.example.net:27017/mydb?tls=true&replicaSet=atlas-abc123-shard-0&authSource=admin
   ```

3. Trong app: **New connection**, dán URI vào ô URI rồi bấm **Fill in** (hoặc dán URI
   vào phần endpoint **URI**), nhập mật khẩu ở ô mật khẩu, rồi **Test connection**. Mật
   khẩu có dán trong URI thì app cũng tự chuyển vào kho bí mật và bỏ khỏi URI lưu lại.

Lưu ý:

- Các host trong danh sách phải phân giải và kết nối được qua client zero trust (bản
  ghi A thường vẫn chạy). Nếu không, báo cho người quản trị mạng mở các host đó.
- Khi cluster đổi host (Atlas nâng cấp, thêm node), danh sách cũ có thể hết đúng: lấy
  lại danh sách theo bước 1.
- Qua **SSH tunnel**, app chỉ tới được một server: dùng URI một host với
  `directConnection=true` (app tự bật) thay vì cả danh sách.

---

## Dành cho người giữ repo: chứng chỉ ký bản macOS

Dự án không có Apple Developer ID, nên bản macOS được ký bằng **một chứng chỉ
code-signing tự tạo**. Chứng chỉ phải **giữ nguyên qua mọi bản phát hành**: Keychain
nhận diện app theo danh tính ký, nên đổi chứng chỉ thì người dùng sẽ bị hỏi lại quyền
truy cập khoá profile. Nếu chỉ ký ad-hoc, Keychain sẽ hỏi lại sau mỗi bản build.

Việc này chỉ làm **một lần**, trên một máy Mac.

### 1. Tạo chứng chỉ bằng Keychain Access

1. Mở **Keychain Access** (Applications → Utilities).
2. Trên thanh menu, chọn **Keychain Access → Certificate Assistant → Create a Certificate…**
3. Điền:
   - **Name:** `Navichicken Code Signing`. Đây là *common name* của chứng chỉ, và CI
     dùng nó làm `APPLE_SIGNING_IDENTITY`.
   - **Identity Type:** `Self Signed Root`
   - **Certificate Type:** `Code Signing`
   - Đánh dấu **Let me override defaults**. Chứng chỉ hết hạn thì phải tạo chứng chỉ
     mới, nghĩa là đổi danh tính ký, nên hãy đặt thời hạn dài.
4. Bấm **Continue**. Ở màn hình tiếp theo, đặt **Validity Period (days)** là `3650`
   (10 năm).
5. Bấm **Continue** qua các màn hình còn lại và giữ giá trị mặc định: thông tin người
   cấp, khoá RSA 2048 bit, extension *Key Usage* và *Extended Key Usage* (Code Signing).
   Ở bước **Specify a Location**, chọn keychain **login**.
6. Bấm **Create**, rồi **Done**.

Kiểm tra trong Terminal:

```sh
security find-identity -p codesigning
```

Kết quả phải có một dòng `"Navichicken Code Signing"`. Dòng này có thể kèm
`CSSMERR_TP_NOT_TRUSTED` vì chứng chỉ tự ký không được Apple tin cậy. Điều đó không
ảnh hưởng: `codesign` vẫn ký được.

### 2. Export ra file `.p12`

1. Trong Keychain Access, chọn keychain **login**, rồi chọn mục **My Certificates**.
2. Mở rộng dòng **Navichicken Code Signing** (phải thấy private key nằm bên dưới).
3. Chuột phải vào chứng chỉ, chọn **Export "Navichicken Code Signing"…**
4. Chọn **File Format:** `Personal Information Exchange (.p12)`, lưu thành
   `navichicken-signing.p12`.
5. Đặt **mật khẩu mạnh** cho file. Đây sẽ là giá trị của `MACOS_CERT_PASSWORD`.
6. macOS hỏi mật khẩu đăng nhập của máy để cho export private key. Nhập mật khẩu đó.

### 3. Đưa vào GitHub secrets

Trên GitHub, vào **Settings → Secrets and variables → Actions → New repository secret**
và tạo hai secret:

| Secret | Giá trị |
|---|---|
| `MACOS_CERT_P12_BASE64` | Nội dung file `.p12`, mã hoá base64 |
| `MACOS_CERT_PASSWORD` | Mật khẩu đặt ở bước 2.5 |

Để lấy chuỗi base64 và chép vào clipboard:

```sh
base64 -i navichicken-signing.p12 | pbcopy
```

Hoặc đặt cả hai secret bằng GitHub CLI. Lệnh dưới đây tự hỏi mật khẩu, nên mật khẩu
không nằm trong lịch sử shell:

```sh
base64 -i navichicken-signing.p12 | gh secret set MACOS_CERT_P12_BASE64
gh secret set MACOS_CERT_PASSWORD
```

Sau đó:

- Cất file `.p12` và mật khẩu của nó vào trình quản lý mật khẩu của team (bản dự phòng
  duy nhất ngoài GitHub), rồi xoá file khỏi ổ đĩa. **Không bao giờ** commit file này
  vào repo.
- Muốn đổi máy giữ chứng chỉ thì import lại chính file `.p12` này. Không tạo chứng
  chỉ mới.

### 4. Cách workflow ký bản macOS

Khi có tag `v*`, job macOS của `release.yml` làm các bước sau:

1. Giải mã secret ra một file tạm, import vào một **keychain tạm** có mật khẩu ngẫu
   nhiên, rồi xoá file tạm.
2. Lấy common name của chứng chỉ và đặt vào `APPLE_SIGNING_IDENTITY`.
3. Cho `tauri-action` build bản universal `.dmg`. App được ký bằng danh tính trên,
   và không notarize.
4. Xoá keychain tạm ở bước cuối. Bước này luôn chạy, kể cả khi build lỗi.

Workflow không in secret ra log. Nếu thiếu một trong hai secret, job macOS dừng với
thông báo lỗi.

### 5. Phát hành

```sh
git tag v0.1.0
git push origin v0.1.0
```

Tag có dấu `-` (ví dụ `v0.1.0-rc.1`) được đánh dấu là pre-release. Workflow tạo một
**draft release** gồm `.dmg`, `.msi`, `.AppImage` và `.deb`. Kiểm tra bản build theo
`docs/acceptance/phase-1.md`, rồi bấm **Publish release**.

Kiểm tra chữ ký của bản macOS sau khi cài:

```sh
codesign -dv --verbose=2 /Applications/Navichicken.app 2>&1 | grep Authority
# Authority=Navichicken Code Signing
```

Kiểm tra Keychain không hỏi lại quyền khi cập nhật:

1. Cài bản `rc.1`, tạo một profile dùng system keychain, chọn **Always Allow**.
2. Cài đè bản `rc.2`, rồi mở lại profile đó. Lần này macOS không được hỏi lại.

### 6. Ký luôn bản dev để Keychain không hỏi lại

Khi chạy bản dev (`cargo tauri dev` hoặc `cargo run`), binary chưa được ký nên mỗi
lần build lại, macOS coi đó là một app khác và hỏi lại mật khẩu keychain, kể cả khi
trước đó đã chọn **Always Allow**.

Repo đã cấu hình sẵn `.cargo/config.toml` để cargo chạy app qua
`scripts/macos-dev-sign.sh`. Nếu máy có chứng chỉ `Navichicken Code Signing` (bước 1
ở trên), script ký binary `navichicken` bằng chứng chỉ đó, với cùng identifier
`dev.navichicken.desktop` như bản phát hành, rồi mới mở app. Binary test không bị ký.
Máy không có chứng chỉ thì app vẫn chạy như cũ, chỉ in một dòng nhắc.

Cách dùng:

1. Tạo chứng chỉ theo bước 1 (nếu đã có trên máy thì bỏ qua). Máy chỉ để dev, không
   cần export `.p12`.
2. Chạy `cargo tauri dev` như bình thường. Lần đầu:
   - macOS có thể hỏi cho `codesign` dùng khoá của chứng chỉ: chọn **Always Allow**.
   - Hộp thoại keychain của Navichicken hiện thêm một lần: nhập mật khẩu và chọn
     **Always Allow** (không phải **Allow**).
3. Từ đó, build lại hay mở lại app đều không bị hỏi nữa.

Muốn dùng chứng chỉ có tên khác, đặt biến môi trường `NC_DEV_SIGNING_IDENTITY` bằng
common name của chứng chỉ đó.
