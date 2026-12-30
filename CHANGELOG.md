# Changelog

## v0.4.1

### Sửa lỗi
- Nút **Export** (và các nút khác) ở thanh công cụ panel Value bị che khi cửa sổ/panel hẹp. Giờ các nút tự xuống dòng thay vì bị cắt.

## v0.4.0

### Tính năng mới
- **Xuất key ra Excel (.xlsx) và CSV**: nút Export ở panel Value hoặc chuột phải vào key. Xuất toàn bộ key (không chỉ phần đang hiển thị), đọc từng lô nhỏ để không làm nghẽn server, có thể huỷ giữa chừng.
  - Cột theo kiểu dữ liệu: list `index, value` · hash `field, value` · set `member` · zset `rank, member, score` · stream `id, time (UTC)` + mỗi field một cột · string JSON tự thành bảng.
  - Excel: tiêu đề cố định + bộ lọc, sheet `Info` (key, kiểu, TTL, thời điểm xuất), text luôn giữ nguyên (không mất số 0 đầu, không chạy công thức), tự sang sheet mới khi quá 1.048.575 dòng.
  - CSV có BOM UTF-8 để Excel mở tiếng Việt đúng.
  - Vị trí lưu chọn bằng hộp thoại của hệ điều hành; có nút "Show in folder" sau khi xuất.

## v0.3.0

### Tính năng mới
- **Kết nối nâng cao**:
  - TLS (`rediss://`), file CA, chứng chỉ client (mTLS), tuỳ chọn bỏ kiểm tra chứng chỉ.
  - SSH tunnel (mật khẩu hoặc private key ed25519/RSA/ECDSA có passphrase), kiểm tra host key (trust on first use). TLS qua SSH kiểm tra đúng tên host thật.
  - Redis Sentinel (nhiều sentinel, tự bỏ qua sentinel chết, mật khẩu sentinel riêng).
  - Chọn DB mặc định cho từng connection và đổi DB nhanh trên status bar (kèm số key mỗi DB).
  - Form kết nối chia tab General / TLS / SSH tunnel / Advanced.
- **Chế độ chỉ đọc (safe mode)**: chặn mọi lệnh ghi ngay ở backend, kể cả trong CLI (hỏi Redis cờ `write` của lệnh). Tự bật cho connection tag đỏ hoặc tên chứa "prod".
- **Redis Streams**: xem entry mới nhất trước, phân trang, thêm/xoá entry, consumer group (pending, lag).
- **Phân tích bộ nhớ (Memory)**: quét toàn bộ keyspace kể cả cluster, gom theo prefix (tự gom ID thành `*`), top key lớn nhất, key không có TTL, xuất CSV. Chế độ nhẹ tay cho production.
- **BullMQ dashboard (Queues)**: tự tìm queue, số job theo trạng thái, xem chi tiết job/log/stacktrace; retry, promote, remove, pause/resume, clean (BullMQ 5, dùng Lua script chính thức). Bull/BullMQ cũ chỉ xem.

### Bảo mật
- Mật khẩu đã lưu được gắn với đúng server của nó; dùng cho host khác phải xác nhận bằng hộp thoại hệ điều hành.
- Truy cập keychain được tuần tự hoá (sửa lỗi Windows Credential Manager đôi khi báo mất mật khẩu khi mở nhiều connection cùng lúc).
- CLI chặn `SELECT`, `MULTI`, `SUBSCRIBE`, `MONITOR` vì làm hỏng kết nối dùng chung.

### Sửa lỗi
- Kết nối thiếu mật khẩu giờ báo lỗi NOAUTH ngay thay vì báo thành công.
- Dữ liệu Queues/Memory được làm mới khi đổi DB hoặc connection.
- Panel bên phải luôn đủ rộng ở cửa sổ nhỏ; bảng tự ẩn cột phụ khi hẹp.
- Không còn tạo trùng connection khi bấm đúp; hỏi trước khi bỏ thay đổi chưa lưu.

## v0.2.0

- Giao diện mới (theme trung tính, không gradient/glow), Connection Manager có sửa/nhân bản/test connection, modal không tự đóng khi click ra ngoài.
- Cây key ảo hoá chịu được hàng triệu key, phím tắt, menu chuột phải; search tự quét tiếp cho đến khi đủ kết quả.
- Mật khẩu lưu trong keychain của hệ điều hành; bật Content Security Policy.
- SCAN chia nhỏ có giới hạn thời gian để không chặn Redis production; nhiều sửa lỗi lõi (mất key khi scan, timeout kết nối, ký tự đặc biệt trong mật khẩu, `RENAMENX`, giữ TTL khi sửa value).

## v0.1.5

### Features & Improvements
- **Hỗ trợ Redis Cluster hoàn chỉnh**:
  - Tự động phát hiện và quét đa Master Nodes qua `CLUSTER NODES`, giải quyết triệt để vấn đề tìm kiếm bị sót key do phân vùng slot hash.
  - Tăng tốc truy vấn loại dữ liệu (`TYPE`) gấp 10x-50x bằng Redis Pipelining.
  - Hiển thị chính xác tổng số keys toàn cụm cluster qua `DBSIZE` và tổng dung lượng RAM tiêu thụ.
- **Nâng cấp Bộ tìm kiếm (Search Bar)**:
  - Bổ sung 3 chế độ tìm kiếm: **Contains** (mặc định), **Prefix**, **Exact**.
  - Tự động nhận diện wildcard `*` và `?`.
  - Khắc phục lỗi trả về rỗng khi không tìm thấy exact key.
- **Bộ công cụ Select All & Batch Actions**:
  - Master checkbox 3 trạng thái (Unchecked, Indeterminate `—`, Checked `✓`).
  - Checkbox chọn theo từng thư mục (Folder) trong Tree View.
  - Thanh thao tác hàng loạt: chọn All, None, Invert, **Copy Key Names** vào clipboard, và xóa hàng loạt với modal xác nhận.
  - Phím tắt `Ctrl+A` / `Cmd+A` để chọn toàn bộ key nhanh.
- **Tạo Key Mới (+ New Key)**:
  - Modal tạo nhanh key trực tiếp cho các kiểu dữ liệu: String, Hash, List, Set, ZSet với TTL tùy chọn.
- **Giao diện người dùng hiện đại (Modern Dark UI)**:
  - Thiết kế lại theme với phong cách neon dark tương phản cao, badge dữ liệu phát sáng, thanh trạng thái máy chủ rõ ràng.

## v0.1.4

### Features
- **Auto-Update**: Tích hợp `tauri-plugin-updater` giúp ứng dụng tự động kiểm tra và cập nhật khi có bản mới. Hiển thị thanh tiến trình tải xuống trực quan.
- **Exact & Like Mode**: Chuyển đổi linh hoạt giữa tìm chính xác và tìm kiếm theo Full SCAN (chống quá tải server).
- **Resizable Panels**: Cho phép kéo dãn Sidebar và danh sách Key giống VS Code, lưu trạng thái kích thước vào bộ nhớ.
- **Sidebar thông minh hơn**: Phân loại màu sắc theo môi trường (PROD/UAT/DEV), thẻ trạng thái kết nối trực quan.

### Bug Fixes
- **Fix tìm kiếm bị sót Key**: Thay vì dùng `SCAN` 1 batch như cũ, giờ đã chuyển sang Full SCAN cho đến `cursor = 0` đảm bảo không bị lặp hay sót key.
- **Sửa lỗi UI/UX**: Tự động ẩn nút "Scan more" khi đang trong chế độ tìm kiếm để tránh nhầm lẫn.
- **Fix đường dẫn import**: Sửa lại các đường dẫn type bị sai (`Cannot find module`).

## v0.1.2

### Bug Fixes
- **Fix duplicate saved connections**: Deduplicate theo URL thay vì ID
- **Auto-reconnect khi mở app**: Tự kết nối lại connection cuối cùng, vào thẳng giao diện chính
- **Click saved = auto-connect**: Click vào saved connection sẽ connect luôn thay vì chỉ fill form
- **Always save connection**: Mọi kết nối thành công đều được lưu lại
- **Fix folder load-more button**: Button "Show more" trong tree view folder hoạt động đúng

## v0.1.1

### Bug Fixes
- **Fix Redis Cluster connection**: Sử dụng `ClusterClient::builder()` với retry (3 lần) và timeout (5s) thay vì `ClusterClient::new()`
- **Fallback thông minh**: Nếu cluster connect thất bại → tự thử standalone, và ngược lại
- **Fix URL auth**: Xử lý đúng trường hợp URL đã chứa auth khi thêm password

## v0.1.0

### Features
- Multi-connection support (DEV, UAT, PROD) với tab switching
- Hỗ trợ Redis Standalone và Cluster (auto-detect qua dấu `,`)
- Tree View: gom nhóm key theo prefix (`:` và `.`)
- Flat View: phân trang 50 keys/page
- CRUD cho tất cả data types: String, Hash, List, Set, ZSet
- JSON syntax highlighting với Raw/Formatted toggle
- Redis CLI Console tích hợp
- Confirmation dialog cho disconnect và delete
- Search với debounce và wildcard `*`
- Saved Connections (localStorage)
