Hwiniland V1.0 --- 
Phiên bản tài liệu: 1.0 | Nền tảng: Windows x64.
1. Tổng quan
Hwiniland kết hợp Dynamic Island, Floating Dock kiểu macOS, quản lý media và Auto PiP.
2. Yêu cầu hệ thống
  Thành phần                          Yêu cầu
  Máy build                           Windows x64, Rust stable hỗ trợ edition 2024

  Toolchain                           x86_64-pc-windows-msvc

  Công cụ C++                         Visual Studio Build Tools, Desktop development with C++, MSVC x64/x86 và Windows SDK

  Máy sử dụng                         Windows 10 build 19041 trở lên (mục tiêu kiểm thử 22H2 build 19045), hoặc Windows 11 x64

  RAM                                 4 GB trở lên là mục tiêu, chưa xác nhận mức tối thiểu
GPU                                 Direct3D 11; có WARP dự phòng
Windows 10 thông thường đã hết hỗ trợ chính từ tháng 10/2025; nên dùng hệ thống còn nhận bản vá phù hợp. Máy sử dụng không cần cài Rust hoặc Visual Studio nếu kiểm tra phụ thuộc runtime thành công.
3. Chuẩn bị môi trường phát triển
1. Cài Rust từ https://rustup.rs/ (chọn MSVC).
2. Cài Visual Studio Build Tools từ https://visualstudio.microsoft.com/downloads/; chọn workload Desktop development with C++ và Windows SDK.
3. Mở Developer PowerShell for Visual Studio hoặc Terminal mới.
rustup update stable
rustup default stable-x86_64-pc-windows-msvc
rustup target add x86_64-pc-windows-msvc
rustc --version
cargo --version
rustup show
Get-Command link.exe, rc.exe -ErrorAction SilentlyContinue
Nếu link.exe hoặc rc.exe không tìm thấy, mở Developer PowerShell và kiểm tra lại workload/SDK. Không tải DLL hoặc compiler từ nguồn không rõ ràng.

4. Kiểm tra và chạy thử
cargo check
cargo check --all-targets
cargo test
cargo run --release
Dừng nếu có lỗi. cargo check không thay thế kiểm thử thực tế. Release có thin LTO và codegen-units=1, nên build có thể lâu hơn Debug.
5. Khắc phục PowerShell Execution Policy
Lỗi PSSecurityException, not digitally signed xảy ra trước khi script build chạy.
Get-ExecutionPolicy -List
Get-AuthenticodeSignature .\scripts\build-release.ps1
Get-Content .\scripts\build-release.ps1
Đọc và xác minh nguồn script trước khi chạy. Nếu chính sách là RemoteSigned và file đáng tin cậy, có thể bỏ đánh dấu tải từ Internet riêng cho script:
Unblock-File -LiteralPath .\scripts\build-release.ps1
powershell -NoProfile -File .\scripts\build-release.ps1
Nếu máy yêu cầu AllSigned, sử dụng script có chữ ký hợp lệ theo chính sách của tổ chức hoặc build thủ công ở mục 8. Nếu MachinePolicy/UserPolicy được áp dụng, liên hệ quản trị viên. Không thay đổi chính sách bảo mật toàn máy.
6. Build và đóng gói tự động
powershell -NoProfile -File .\scripts\build-release.ps1
Script hiện có thực hiện: cài target MSVC x64, yêu cầu static CRT, tạo lockfile nếu thiếu, check toàn bộ target, chạy test, build release, sao chép EXE thành bộ cài native, tạo ZIP portable và SHA256SUMS.txt. Biến môi trường được khôi phục trong finally.

Tùy chọn -SkipTests chỉ bỏ bước chạy test, vẫn biên dịch test ở bước check --all-targets; không dùng để che lỗi trước khi phát hành.
dist/
  Hwiniland-Setup-x64.exe
  Hwiniland-Portable-x64.zip
  SHA256SUMS.txt
. Build thủ công không cần chạy file PS1
Chạy từng lệnh trong PowerShell; dừng ngay nếu cargo trả lỗi. Mở phiên Terminal riêng để không ảnh hưởng biến môi trường phiên khác.
cd D:\SourceCode\Hwiniland
rustup target add x86_64-pc-windows-msvc
$env:RUSTFLAGS = (($env:RUSTFLAGS, '-C target-feature=+crt-static') -join ' ').Trim()
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) 'target'
if (-not (Test-Path Cargo.lock)) { cargo generate-lockfile }
cargo check --locked --all-targets --target x86_64-pc-windows-msvc
cargo test --locked --target x86_64-pc-windows-msvc
cargo build --locked --release --target x86_64-pc-windows-msvc
Chỉ khi tất cả lệnh thành công:
$exe = '.\target\x86_64-pc-windows-msvc\release\Hwiniland.exe'
New-Item -ItemType Directory -Force .\dist | Out-Null
Copy-Item $exe .\dist\Hwiniland-Setup-x64.exe -Force
Compress-Archive -LiteralPath $exe -DestinationPath .\dist\Hwiniland-Portable-x64.zip -Force
Get-FileHash .\dist\Hwiniland-Setup-x64.exe, .\dist\Hwiniland-Portable-x64.zip -Algorithm SHA256 | ForEach-Object {
    '{0}  {1}' -f $_.Hash.ToLowerInvariant(), (Split-Path -Leaf $_.Path)
} | Set-Content .\dist\SHA256SUMS.txt -Encoding ASCII
Đóng Terminal sau khi hoàn tất. Tên EXE có chữ Setup kích hoạt installer native khi chạy không tham số; không cần Inno Setup.
8. Cài đặt trên máy sạch
1. Sao chép Hwiniland-Setup-x64.exe và checksum sang máy thử nghiệm.
2. Kiểm tra SHA256 bằng Get-FileHash và so sánh với checksum nhận từ nguồn đáng tin cậy.
3. Chạy bộ cài, chọn thư mục và hoàn tất. Thư mục mặc định dự kiến là %LOCALAPPDATA%\Programs\Hwiniland.
4. Bản cài mới tạo data/config.toml nếu chưa có, bật Dock và sử dụng thiết lập khởi động cùng Windows hiện có (mặc định bật).
5. Dock chỉ thay thế Taskbar sau khi khởi tạo thành công và watchdog hoạt động.
Bản portable: giải nén ZIP và chạy Hwiniland.exe; không tự kích hoạt Dock theo luồng cài mới. Không đổi tên portable thành tên chứa Setup. Bản chưa ký có thể bị SmartScreen cảnh báo; xác minh nguồn và chữ ký trước khi phân phối.
9. Sử dụng và tùy chỉnh Dock
Mở Settings > Taskbar. Có thể chỉnh vị trí, kích thước, khoảng cách, icon, magnification, auto-hide và màn hình. Sao lưu config trước khi sửa; thoát ứng dụng rồi sửa mục hiện có, không tạo mục trùng.
[taskbar]
enabled = true
preview = false
shape = "island"
edge = "bottom"
width = "fit"
height = 46
gap = 0
icons = 140
zoom = true
autohide = false
under = false
Đây là cấu hình tùy chọn theo thông số bạn đã chỉnh; mặc định V3.6 là height=60, gap=8. Không thay thế toàn bộ file config bằng đoạn trên.

10. Troubleshooting
  Lỗi                                 Hướng xử lý
  Script not digitally signed         Mục 6 hoặc build thủ công mục 8

  link.exe/rc.exe missing             Cài MSVC/SDK và mở Developer PowerShell

  RC2135 app.manifest                 Kiểm tra res/app.rc và res/app.manifest, chạy từ root

  embed_resource unresolved           Kiểm tra \(build-dependencies\) embed-resource

  rrule unresolved trong test         Kiểm tra \(dev-dependencies\) rrule = "0.14.0"

  AppxManifest.xml missing            Kiểm tra không trộn mã Store cũ với standalone V3.6

  Cargo.lock needs update             Xem thay đổi dependency, cập nhật lockfile có chủ đích rồi chạy lại --locked

  Dock không hiện                     Kiểm tra Settings, GPU, watchdog; giữ Taskbar gốc

  PiP không hiện                      Kiểm tra media session, trạng thái Playing và cửa sổ nguồn
CPU cao                             Chạy release, kiểm tra WARP, tắt hiệu ứng/zoom nếu cần
Thu thập log khi lỗi:
cargo check --all-targets 2>&1 | Tee-Object -FilePath build-check.log
cargo test 2>&1 | Tee-Object -FilePath build-test.log
