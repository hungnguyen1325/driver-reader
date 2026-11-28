# SmartIDReader (`driver-reader`)

Ứng dụng desktop Windows (Rust + Tauri v2 + React/TypeScript) dùng để đọc dữ liệu từ đầu đọc mã vạch / CCCD qua cổng nối tiếp (COM / USB CDC) và tự động dán dữ liệu đã quét vào ô nhập liệu đang focus.

## Tính năng chính

- **Đọc cổng COM ổn định cho đầu đọc 2D**:
  - Hỗ trợ bật tín hiệu điều khiển `DTR`/`RTS` và bộ đệm Win32 mở rộng (`SetupComm(16384, 4096)`) giúp đọc trọn vẹn chuỗi dữ liệu dài từ đầu đọc USB CDC / Serial mà không bị cắt đoạn.
  - Hỗ trợ cấu hình đầy đủ thông số Serial: `BaudRate`, `DataBits`, `Parity` (`none`, `odd`, `even`, `mark`, `space`), `StopBits` (`1.0`, `1.5`, `2.0`) và `Encoding` (`utf8`, `ascii`, `latin1`).
- **Tự động dán & thao tác sau khi quét**:
  - Đưa dữ liệu vào clipboard (`CF_UNICODETEXT`), gửi tổ hợp `Ctrl+V` qua Win32 `SendInput`, và tùy chọn gửi phím kết thúc (`Enter`, `Tab` hoặc không gửi phím) với độ trễ cấu hình được (`PasteDelayMs`, `EnterDelayMs`).
  - Hỗ trợ khôi phục nội dung clipboard trước đó (`RestoreClipboard`) và chống lặp dữ liệu trùng trong khoảng thời gian cấu hình (`DeduplicateSeconds`).
  - Hiển thị thanh **Lần quét cuối** và nút bật/tắt **Tạm dừng tự động dán** ngay trên UI hoặc từ System Tray.
- **Nhận diện đúng thiết bị & tự động kết nối lại**:
  - Lưu kèm thông tin nhận diện thiết bị USB (`VendorId`, `ProductId`, `DeviceName`, `SerialNumber`) để kết nối lại đúng thiết bị nếu số cổng COM thay đổi khi cắm sang cổng USB khác (ưu tiên khớp `Port` -> `SerialNumber` -> `VID/PID` hoặc `DeviceName` không trùng).
  - Không tự động dò bừa khi chưa chọn cổng; khi chưa cấu hình sẽ giữ trạng thái `"Chưa chọn cổng kết nối"`.
  - Lắng nghe sự kiện cắm/rút thiết bị phần cứng qua Win32 `WM_DEVICECHANGE`.
- **Lọc cổng cân điện tử**:
  - Tùy chọn `FilterScalePorts` tự động loại trừ các cổng có dấu hiệu là cân điện tử (quản lý danh sách `ExcludedPorts`) và chặn tự động dán dữ liệu dạng trọng lượng cân.
- **Chạy nền, System Tray & khởi động cùng Windows**:
  - Chỉ cho phép chạy một instance duy nhất (`Global\SmartIDReader_SingleInstance` + named pipe `\\.\pipe\SmartIDReader_Pipe`), mở lại cửa sổ đang chạy nếu người dùng khởi chạy lần hai.
  - Đóng cửa sổ sẽ thu gọn xuống khay hệ thống (System Tray) với menu mở bảng điều khiển, tạm dừng/tiếp tục dán, kết nối lại cổng COM và thoát ứng dụng.
  - Tích hợp khởi động cùng Windows qua Task Scheduler (`SmartIDReader`, theo User SID) và fallback Registry `HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run` nếu không có quyền admin.
- **Lưu trữ cấu hình & log xoay vòng**:
  - File cấu hình `settings.setting` được lưu cạnh file `.exe` (nếu có quyền ghi) hoặc fallback về `%LOCALAPPDATA%\SmartIDReader\settings.setting`.
  - Log nền ghi theo ngày tại `%LOCALAPPDATA%\SmartIDReader\logs\smartid-YYYY-MM-DD.log` (giữ 7 ngày gần nhất).

## Yêu cầu môi trường

- **Hệ điều hành**: Windows 10/11 (các module Serial Win32, Clipboard/SendInput, Hotplug và Auto-start sử dụng Win32 API).
- **Node.js** & **npm**
- **Rust toolchain** (`cargo`, `rustc` hỗ trợ edition `2024`) và **Microsoft Edge WebView2** / công cụ build Tauri v2 trên Windows.

## Cài đặt & phát triển

```powershell
# Cài đặt dependencies frontend
npm install

# Chạy ở chế độ dev (Tauri + Vite)
npm run tauri dev

# Build frontend
npm run build

# Kiểm tra lint & unit test backend Rust
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml

# Đóng gói ứng dụng Windows
npm run tauri build
```

## Tham số dòng lệnh

- `--hidden`: Khởi động ẩn dưới khay hệ thống (không hiện cửa sổ chính và bỏ qua hộp thoại hỏi quyền UAC khi không có quyền admin).
- `--no-admin`: Chạy không yêu cầu nâng quyền admin.
- `--no-mutex`: Bỏ qua kiểm tra single-instance mutex.

## Cấu trúc dự án

```text
├── index.html                  # Entry HTML cho Vite/React
├── package.json                # Script và dependencies frontend (React 19, Vite, Tauri API)
├── src/                        # Giao diện React + TypeScript (App.tsx, App.css, main.tsx, types.ts)
└── src-tauri/
    ├── Cargo.toml              # Dependencies Rust (Tauri v2, serialport, winreg, windows-sys, ...)
    ├── tauri.conf.json         # Cấu hình cửa sổ & đóng gói Tauri (SmartIDReader)
    └── src/
        ├── main.rs             # Điểm khởi chạy ứng dụng Windows / Tauri
        ├── lib.rs              # Khởi tạo Tauri, lệnh IPC, system tray và điều phối vòng đời
        ├── models.rs           # Struct AppSettings và các model truyền nhận frontend/backend
        ├── serial_service.rs   # Quét/lọc cổng COM, nhận diện thiết bị USB, đọc dữ liệu nối tiếp
        ├── settings.rs         # Đọc/ghi settings.setting (exe dir / LOCALAPPDATA fallback)
        ├── logger.rs           # Ghi log theo ngày tại LOCALAPPDATA\SmartIDReader\logs
        ├── admin.rs            # Kiểm tra và xử lý nâng quyền Administrator (UAC)
        ├── autostart.rs        # Đăng ký/hủy Task Scheduler & Registry Run
        ├── single_instance.rs  # Khóa single-instance mutex và named pipe
        ├── hotplug.rs          # Cửa sổ Win32 ẩn lắng nghe WM_DEVICECHANGE
        └── keyboard.rs         # Clipboard & giả lập Ctrl+V / Enter / Tab qua Win32 SendInput
```
