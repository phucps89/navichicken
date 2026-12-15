# Checklist nghiệm thu Phase 2

Danh sách này bám theo phần **Nghiệm thu** của Phase 2 trong spec
(`docs/superpowers/specs/2026-12-12-navichicken-design.md`, §15), cộng thêm các mục về
kết nối và an toàn của Redis/MongoDB. Chạy checklist trên cả ba nền tảng trước khi tag
`v0.2.0`. Mỗi ô ghi **✓** (đạt) hoặc **✗** (không đạt, kèm ghi chú ở cuối file). Dòng nào
chỉ áp dụng cho một nền tảng thì các ô còn lại ghi **—**.

Các spec E2E trên CI (`ui/e2e`) được viết để tự động kiểm tra một phần: tạo key hash, sửa
field rồi đọc lại bằng `HGET`, `SET` bị chặn trên kết nối Prod chỉ đọc (`redis.e2e.ts`,
**chỉ chạy trên Linux** vì CI không có Redis cho Windows), insert document, chạy aggregate,
sửa document rồi find lại (`mongo.e2e.ts`, Linux và Windows). Các spec này **chưa chạy lần
nào** (chưa có lần chạy CI nào), nên chưa kiểm tra được gì: khi chúng chạy xanh trên CI thì
ghi lại ở đây. Checklist này vẫn phải chạy tay: trên
macOS (tauri-driver không hỗ trợ macOS), với Redis trên Windows, với server thật của team,
và với bản đã đóng gói (`.dmg` / `.msi` / `.AppImage` / `.deb`) thay vì bản debug.

**Bản build:** `v_____` · **Người kiểm tra:** ______ · **Ngày:** ______

| # | Tiêu chí (spec §15, Phase 2) | macOS | Windows | Linux |
|---|---|:---:|:---:|:---:|
| 1 | Duyệt Redis có **1 triệu key** mà không chặn server: `redis-cli --latency` vẫn phẳng trong lúc duyệt, `SLOWLOG GET` không có dòng `SCAN` nào | | | |
| 2 | Sửa được một **hash** và một **zset** (kiểm tra lại bằng `redis-cli`) | | | |
| 3 | Chạy **aggregate** trên Mongo, sửa một document và kiểm tra lại bằng query | | | |
| 4 | Redis **TLS** (Verify full với CA riêng) + **ACL user**; sai mật khẩu thì báo lỗi rõ ràng | | | |
| 5 | Redis **qua SSH tunnel** | | | |
| 6 | **Redis Cluster** kết nối trực tiếp: duyệt key trên mọi master, console chạy được | | | |
| 7 | Mongo **`mongodb+srv://`** qua mạng zero trust của team (hoặc, nếu SRV không phân giải được, URI `mongodb://` liệt kê host) | | | |
| 8 | Mongo **replica set qua SSH tunnel** với `directConnection` | | | |
| 9 | Kết nối **Prod chỉ đọc**: Redis `SET` và Mongo `$merge` bị chặn, không có gì tới server | | | |
| 10 | `FLUSHALL` trên kết nối **Prod** bắt gõ lại **tên kết nối** | | | |
| 11 | Grep toàn bộ thư mục dữ liệu và log của app tìm mật khẩu test Redis/Mongo: **0 kết quả** | | | |

Ghi chú cho các ô ✗:

-

---

## Chuẩn bị: chạy an toàn, không đụng dữ liệu thật

Giống Phase 1 (xem phần **Chuẩn bị** trong [phase-1.md](phase-1.md)): chạy app với **thư
mục dữ liệu tạm** (`NC_DATA_DIR`, đường dẫn tuyệt đối) và tạo một profile khoá bằng
**master password** (**Profile → New profile…**, tên `Acceptance`, chọn **A master
password**). Profile, lịch sử, tab và log đều nằm trong thư mục tạm, và không có mục nào
được tạo trong Keychain / Credential Manager / Secret Service thật.

Dùng một **mật khẩu test dễ nhận ra** cho mọi kết nối Redis/Mongo, ví dụ
`Accept-Phase2-<ngày>`. Mục 11 sẽ grep đúng chuỗi này. Không dùng mật khẩu thật của người
dùng nào.

**Server test dùng một lần.** Các mục 1, 2, 3, 9, 10 cần một Redis và một MongoDB **không
chứa dữ liệu thật** (mục 1 tạo 1 triệu key, mục 10 có nút xoá toàn bộ). Cách nhanh nhất là
Docker, trên các port khác port mặc định để không đụng Redis/Mongo đang chạy trên máy.
Các lệnh dưới đây viết cho shell kiểu sh (macOS, Linux; trên Windows dùng Git Bash hoặc
WSL):

```sh
docker run -d --name nc-accept-redis -p 127.0.0.1:16379:6379 redis:7.2
docker run -d --name nc-accept-mongo -p 127.0.0.1:37017:27017 mongo:7.0
```

Kết nối trong app: `redis://127.0.0.1:16379/0` và `mongodb://127.0.0.1:37017/accept`.

---

## Cách kiểm tra từng mục

**1. Redis 1 triệu key.** Tạo key (có dấu `:` để có cây thư mục), rồi xoá slow log để chỉ
còn những gì xảy ra trong lúc duyệt:

```sh
docker exec nc-accept-redis redis-cli EVAL "for i=1,1000000 do redis.call('SET','nc:accept:'..(i%100)..':'..i,'v') end return redis.call('DBSIZE')" 0
docker exec nc-accept-redis redis-cli CONFIG SET slowlog-log-slower-than 10000   # 10 ms (mặc định)
docker exec nc-accept-redis redis-cli SLOWLOG RESET
```

Trong một terminal khác, đo độ trễ suốt lúc duyệt:

```sh
docker exec -it nc-accept-redis redis-cli --latency
```

Trong app, mở kết nối, mở `db0 (1000000)`. Ở phần **Keys**, để pattern `*` và bấm **Scan**,
rồi bấm **Load more** liên tục khoảng 30 giây, mở vài thư mục `nc:accept:…`, chọn vài key.
Thử thêm pattern `nc:accept:7:*` rồi **Scan**. Trong lúc đó các con số `min/max/avg` của
`--latency` phải giữ ổn định (không có đỉnh nhảy vọt so với lúc chưa duyệt), và app không
bị đứng. Cuối cùng:

```sh
docker exec nc-accept-redis redis-cli SLOWLOG GET 128
```

Không được có dòng nào chứa `SCAN`. (Phần **Server → Slow log** trong app cũng hiện cùng
danh sách này.)

**2. Sửa hash và zset.** Tạo dữ liệu:

```sh
docker exec nc-accept-redis redis-cli HSET accept:hash name alpha qty 1
docker exec nc-accept-redis redis-cli ZADD accept:zset 1 a 2 b
```

Trong app, **Scan** với pattern `accept:*`. Chọn `accept:hash`, bấm nút sửa (bút chì) ở
field `name`, đổi thành `gamma`, **Save**; thêm field mới bằng **Add field**. Chọn
`accept:zset`, sửa score của `a` thành `5`, đổi tên member `b` thành `c`. Kiểm tra:

```sh
docker exec nc-accept-redis redis-cli HGETALL accept:hash      # name gamma, qty 1, field mới
docker exec nc-accept-redis redis-cli ZRANGE accept:zset 0 -1 WITHSCORES   # c 2, a 5
```

**3. Aggregate, sửa document, kiểm tra bằng query.** Tạo dữ liệu:

```sh
docker exec nc-accept-mongo mongosh --quiet accept --eval 'db.orders.insertMany([{_id: 1, status: "paid", total: 10}, {_id: 2, status: "paid", total: 5}, {_id: 3, status: "new", total: 7}])'
```

Trong app, mở kết nối, mở database `accept`, chuột phải `orders` → **New query here**.
Chọn **Aggregate**, chạy
`[{$match: {status: "paid"}}, {$group: {_id: "$status", sum: {$sum: "$total"}}}]`:
kết quả `sum` là `15`. Mở `orders` (**Open data**), chọn document `_id: 2`, **Edit**, đổi
`total` thành `50`, **Review** → **Save**. Quay lại tab query, chọn **Find**, filter
`{_id: 2}`, **Run**: `total` là `50`. Chạy lại aggregate: `sum` là `60`.

**4. Redis TLS + ACL user.** Dùng Redis có TLS và ACL của team nếu có (ví dụ ElastiCache bật
in-transit encryption và RBAC user). Nếu không, dựng nhanh một server với CA riêng:

```sh
mkdir nc-accept-tls && cd nc-accept-tls
openssl req -x509 -newkey rsa:2048 -nodes -days 7 -subj "/CN=nc-accept-ca" -keyout ca.key -out ca.crt
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout redis.key -out redis.csr
printf "subjectAltName=DNS:localhost,IP:127.0.0.1\n" > san.ext
openssl x509 -req -in redis.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 7 -extfile san.ext -out redis.crt
chmod 644 redis.key
docker run -d --name nc-accept-redis-tls -p 127.0.0.1:16380:6380 -v "$PWD:/tls:ro" redis:7.2 \
  redis-server --port 0 --tls-port 6380 --tls-cert-file /tls/redis.crt --tls-key-file /tls/redis.key \
  --tls-ca-cert-file /tls/ca.crt --tls-auth-clients no
docker exec nc-accept-redis-tls redis-cli --tls --cacert /tls/ca.crt -p 6380 \
  ACL SETUSER accept on '>Accept-Phase2-<ngày>' '~*' '&*' '+@all'
```

Trong app, dán `rediss://accept:Accept-Phase2-<ngày>@localhost:16380/0` rồi **Fill in**. Ở
tab **TLS** chọn **Verify CA and host name** và chọn file `ca.crt`. **Test connection**:
mọi bước đạt. Mở kết nối, chạy `ACL WHOAMI` trong console: trả về `accept`. Sửa kết nối
với mật khẩu sai: kết nối báo lỗi xác thực rõ ràng, không treo. Bỏ CA (để Verify full với
CA hệ thống): kết nối bị từ chối vì chứng chỉ không tin cậy.

**5. Redis qua SSH.** Với bastion thật của team: tạo kết nối Redis tới host nội bộ, bật
**SSH tunnel** (key có passphrase hoặc agent), **Test connection**, mở và duyệt key. Không
có bastion thì nghiệm thu bằng integration test với container OpenSSH (máy có Docker):

```sh
scripts/build-test-images.sh
cargo test -p nc-driver-redis --features integration --test redis -- --test-threads=1 redis_tunnel_via_sshd
```

Job `integration` trên CI chạy test này trên Linux; trên macOS/Windows ghi ✓ nếu test đạt.

**6. Redis Cluster trực tiếp.** Dùng cluster của team, hoặc một cluster ba node trong một
container (công bố `127.0.0.1` để máy host kết nối được):

```sh
docker run -d --name nc-accept-cluster -p 127.0.0.1:17000-17002:17000-17002 redis:7.2 sh -c '
  for p in 17000 17001 17002; do
    redis-server --port $p --cluster-enabled yes --cluster-config-file nodes-$p.conf \
      --cluster-announce-ip 127.0.0.1 --daemonize yes
  done
  sleep 1
  redis-cli --cluster create 127.0.0.1:17000 127.0.0.1:17001 127.0.0.1:17002 --cluster-replicas 0 --cluster-yes
  tail -f /dev/null'
docker exec nc-accept-cluster sh -c 'for i in $(seq 1 300); do redis-cli -c -p 17000 SET k:$i v >/dev/null; done'
```

Trong app tạo kết nối Redis, **Mode = Cluster**, host `127.0.0.1`, port `17000`. Bật
**SSH tunnel** thì form phải báo lỗi (cluster không đi qua SSH). Tắt SSH, mở kết nối: cây
chỉ có `db0 (cluster)`. **Scan** cho đủ **300** key (key nằm trên cả ba master). Console:
`GET k:1` chạy được; `MULTI` và `SELECT 1` bị từ chối kèm lý do. **Server** cho chọn từng
node. Lưu ý: cluster công bố **tên host** (thường gặp ở cloud) hiện chưa duyệt được, xem
"Giới hạn đã biết" trong README.

**7. Mongo `mongodb+srv://` qua zero trust.** Bật client zero trust của team. Dán URI
`mongodb+srv://<user>@<cluster>/<db>` của cluster test, nhập mật khẩu, **Test connection**,
mở và duyệt collection. Nếu báo *"The mongodb+srv:// address could not be resolved"*, làm
theo phần **MongoDB `mongodb+srv://` qua mạng zero trust** trong
[docs/INSTALL.md](../INSTALL.md) (URI `mongodb://` liệt kê host, `tls=true`, `replicaSet`):
kết nối như vậy phải chạy được thì mới ghi ✓, kèm ghi chú cách nào đã dùng.

**8. Mongo replica set qua SSH với `directConnection`.** Với bastion thật: tạo kết nối Mongo
tới **một** member của replica set (host nội bộ), bật **SSH tunnel**. Form hiện cảnh báo chỉ
tới được một server và ô `directConnection` luôn bật. **Test connection**, mở, chạy một
find. Không có bastion thì nghiệm thu bằng integration test:

```sh
scripts/build-test-images.sh
cargo test -p nc-driver-mongo --features integration --test mongo -- --test-threads=1 mongo_tunnel_via_sshd_single_node
```

**9. Prod chỉ đọc chặn Redis `SET` và Mongo `$merge`.** Tạo kết nối tới server test với
**Environment = Prod** và bật **Read-only connection** (một cho Redis, một cho Mongo).

- Redis: mở `db0`, phần **Console**, chạy `SET accept:blocked v`. Hộp thoại **Not run** báo
  *"Blocked: this connection is read-only…"*, console ghi `Not run.`. Kiểm tra:
  `docker exec nc-accept-redis redis-cli EXISTS accept:blocked` trả về `0`. Thử thêm
  `MULTI`, `SET accept:blocked v`: lệnh `SET` xếp hàng cũng bị chặn.
- Mongo: tab query trên `orders`, **Aggregate**, chạy
  `[{$match: {}}, {$merge: {into: "accept_merged"}}]`: hộp thoại **Not run** cùng thông báo.
  Bấm **Explain** với pipeline đó cũng bị chặn. Kiểm tra:
  `docker exec nc-accept-mongo mongosh --quiet accept --eval 'db.getCollectionNames()'`
  không có `accept_merged`.

**10. `FLUSHALL` trên Prod.** Chỉ làm trên server test (`nc-accept-redis`). Tạo kết nối Redis
**Prod, không bật chỉ đọc**, tên ví dụ `Accept prod redis`. Trong console chạy `FLUSHALL`.
Hộp thoại xác nhận hiện tên kết nối, lý do *"deletes every key of every database…"* và ô
**Type Accept prod redis to confirm**: nút xác nhận chỉ bật khi gõ đúng (phân biệt hoa
thường). Bấm **Cancel**: console ghi `Not run.`, và
`docker exec nc-accept-redis redis-cli DBSIZE` vẫn như trước. (Có thể gõ tên và xác nhận để
thấy lệnh chạy thật, vì đây là server dùng một lần.)

**11. Không có mật khẩu dạng plaintext trên đĩa.** Sau khi làm xong các mục trên (đã dán
URI có mật khẩu, kết nối, chạy console và query), đóng app rồi grep thư mục dữ liệu. Log
nằm trong đó:

```sh
grep -rla 'Accept-Phase2-<ngày>' "$NC_DATA_DIR"; echo "matches: $?"   # 1 = không tìm thấy
```

```powershell
Get-ChildItem -Recurse -File $env:NC_DATA_DIR | Select-String -SimpleMatch 'Accept-Phase2-<ngày>' -List
# không in ra dòng nào
```

Lặp lại với mật khẩu của kết nối Mongo/Redis của team (mục 4–8) và với master password.
Kết quả phải rỗng.

---

## Dọn dẹp

Đóng app, xoá thư mục tạm `$NC_DATA_DIR` (Windows: `$env:NC_DATA_DIR`), rồi xoá các
container và thư mục đã tạo:

```sh
docker rm -f nc-accept-redis nc-accept-mongo nc-accept-redis-tls nc-accept-cluster
rm -r nc-accept-tls
```

Xoá user ACL / dữ liệu test trên server của team nếu không dùng nữa.
