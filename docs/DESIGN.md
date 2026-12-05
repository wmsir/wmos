# WMOS (`v10.0.0`) 系统设计与架构文档

> 本文档严格对应仓库当前实现代码，所有地址、常数、数据结构、中断向量、串口标记与构建/验证流程均以实际源码为准。

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 1. 项目概览与工程定位

**WMOS**（crate `wmos-kernel` v0.1.0 / 里程碑 `v10.0.0`）是一个基于 **Rust Stable (`#![no_std]`, `#![no_main]`, `edition = "2021"`)** 与 **Limine v10 引导协议** 构建的独立 `x86_64` 微内核**个人桌面操作系统**（兼顾图片壁纸与桌面图标快捷方式、macOS Sequoia 可视化 Finder/App Store 体验、Mac / Linux POSIX 命令行兼容、可插拔图形外壳与按需启停的可选设备/沙箱子系统）。

- **工程与工具链约束**：
  - 锁定工具链 `channel = "stable"`，目标三元组 `x86_64-unknown-none`（见 [rust-toolchain.toml](../rust-toolchain.toml)）。
  - 编译参数通过 [kernel/.cargo/config.toml](../kernel/.cargo/config.toml) 指定 `"-C", "relocation-model=static", "-C", "code-model=kernel"`；必须在 `kernel/` 目录内执行 `cargo build` 以确保 Cargo 加载该配置。
  - `panic = "abort"`，Release 配置 `opt-level = 2`、`lto = false`（见 [kernel/Cargo.toml](../kernel/Cargo.toml)）。
  - **纯整数无浮点**：内核及图形子系统严禁使用 `f32` / `f64`，渐变插值、进度条比例、Bresenham 光栅化、字体缩放与坐标布局全部采用整数运算（含 `u128` 乘法避免溢出）。
  - **动态堆分配 (`extern crate alloc`)**：通过 [kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs) 提供 IRQ 安全合并式自由链表全局分配器，支撑 `Box`、`Vec`、`String`、`BTreeMap`、RAM 双缓冲帧缓存、FAT32 索引、快照存储、任务内核栈与 RAMFS。
  - **禁用 nightly 特性**：中断入口（[kernel/src/arch/idt.rs](../kernel/src/arch/idt.rs)）与协作式上下文切换（[kernel/src/task/mod.rs](../kernel/src/task/mod.rs)）均采用 `core::arch::global_asm!` 实现，不使用 `extern "x86-interrupt"` 或 `#[alloc_error_handler]`。
- **研发与验证模式**：
  - 本地负责内核、Python Agent SDK、ESP32 固件与 11 章实战课程编写及 `cargo build --release` 静态编译与 ELF64 校验；
  - 完整系统镜像打包（ISO/IMG/QCOW2/VMDK/VHD）与虚拟化双阶段验证（Boot #1 覆盖硬件授权/沙箱/SATA/Modbus/OTA/Fleet/Kiosk，Boot #2 通过 `-netdev user,id=n0,hostfwd=tcp:127.0.0.1:18080-:8080` 运行 `tools/wmos_agent_sdk.py --smoke-test`）由 **GitHub Actions**（`ubuntu-latest`）中的 QEMU Legacy BIOS 与 UEFI (OVMF) 无头自动化流水线完成。

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 2. 系统总体分层架构

```mermaid
flowchart TD
    Boot["Limine v10 Bootloader\n(BIOS / UEFI)"] --> Entry["kmain\nkernel/src/main.rs"]
    Entry --> BootInfo["BootSummary / FramebufferInfo\nkernel/src/boot_info.rs"]
    Entry --> Arch["Arch Layer\ngdt / idt / syscall(SandboxPolicy) / serial(COM1+COM2) / pic / pit / rtc"]
    Entry --> Mem["Memory Layer\npmm / vmm (UserAddressSpace) / heap"]
    Entry --> Crypto["Crypto Layer\nSHA-256 (kernel/src/crypto/sha256.rs)"]
    Entry --> Drivers["Drivers Layer\npci / ahci (SATA RW) / e1000 (NIC DMA) / ps2 / kbd / mouse"]
    Entry --> FS["Storage Layer\nRAMFS(Snapshot) + FAT32 RW/RO /disk/ (kernel/src/fs/{mod,fat32}.rs)"]
    Entry --> Task["RTOS Scheduler & WDT\nkernel/src/task/mod.rs (Priority + Watchdog)"]
    Entry --> Net["Network & HTTP :8080 Layer\nARP / DHCP / ICMP / UDP / TCP / httpd.rs"]
    Entry --> License["License & Appliance Engine\nkernel/src/license/mod.rs"]
    Entry --> Sandbox["AI Agent Sandbox & Audit\nkernel/src/sandbox/mod.rs"]
    Entry --> IoT["IoT & Fleet Layer\nIoT Bus + Fleet Signage (kernel/src/iot/{mod,fleet}.rs)"]
    Entry --> OTA["OTA Engine\nHTTP + SHA-256 Verified (kernel/src/ota/mod.rs)"]
    Entry --> Pkg["App Bundle & Pkg Manager\n/Applications/*.app + /disk/apps.cfg (kernel/src/pkg/mod.rs)"]
    Entry --> User["Ring-3 Userland\nELF64 Loader + SandboxPolicy (kernel/src/user/elf.rs)"]
    Entry --> Loop["Low-Power Event Loop\nnet::poll() + wdt_kick() + yield_now() + sti_and_hlt()"]

    Drivers --> FS
    Drivers --> Net
    Drivers --> Loop
    Drivers --> License
    Crypto --> License
    FS --> License
    FS --> Sandbox
    User --> Sandbox
    License --> Sandbox
    Sandbox --> Net
    Net --> IoT
    Net --> OTA
    Crypto --> OTA
    FS --> OTA
    Arch --> IoT
    Net --> Loop
    Arch --> User
    Mem --> User
    Arch --> Loop
    Task --> Loop
    Loop --> Desktop["DesktopState\nkernel/src/gfx/desktop.rs"]
    Desktop --> FB["Double-Buffered Framebuffer & Image Blitter\nkernel/src/gfx/{fb,color}.rs (BMP/PPM Cover/Stretch/Tile)"]
    Desktop --> Wallpaper["Image Wallpaper Engine\nkernel/src/gfx/wallpaper.rs (/home/wmos/Pictures + /disk/wall.cfg)"]
    Desktop --> Shortcuts["Desktop Icons & .lnk Shortcuts\nkernel/src/gfx/shortcuts.rs (/home/wmos/Desktop + /disk/desk.cfg)"]
    Desktop --> Plugin["Pluggable UI Shell Plugins\nkernel/src/gfx/plugin.rs (macOS/Classic/Terminal/Kiosk)"]
    Desktop --> Kiosk["Full-Screen Kiosk View\nkernel/src/gfx/kiosk.rs"]
    Desktop --> Apps["9 GUI Apps & Spotlight\napps.rs (Finder / TextEdit / Calc / Paint / AppStore / Settings / IoT) & ui.rs"]
    Desktop --> Shell["Mac/Linux POSIX TerminalState\nkernel/src/shell.rs (94 cmds: Wallpaper/Shortcut/Brew/Pkg/Trash)"]
    Kiosk --> IoT
    Kiosk --> Task
    Kiosk --> FS
    Kiosk --> License
    Kiosk --> Sandbox
    Kiosk --> Net
    Shell --> Crypto
    Shell --> FS
    Shell --> Mem
    Shell --> Drivers
    Shell --> Net
    Shell --> IoT
    Shell --> OTA
    Shell --> User
    Shell --> Task
    Shell --> Arch
    Shell --> License
    Shell --> Sandbox
    Apps --> FS
    Apps --> Pkg
    Apps --> Wallpaper
    Apps --> Shortcuts
    Wallpaper --> FS
    Wallpaper --> Net
    Shortcuts --> FS
    Shortcuts --> Pkg
    Pkg --> Shortcuts
    Shell --> Wallpaper
    Shell --> Shortcuts
    Apps --> Net
    Apps --> IoT
    Shell --> Pkg
    FS --> Pkg
    Net --> Pkg
    User --> Pkg
```

### 仓库目录与模块职责对照表

| 路径 | 职责说明 |
| :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- | :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- |
| [AGENTS.md](../AGENTS.md) | 仓库强制工程规范与代码-文档同步规则 |
| [README.md](../README.md) | 项目总览、产物下载、11 章课程入口及 QEMU/VirtualBox/VMware/ESP32/SDK 运行指南 |
| [rust-toolchain.toml](../rust-toolchain.toml) | 锁定 Rust `stable` 工具链与 `x86_64-unknown-none` 目标 |
| [.gitignore](../.gitignore) | 忽略 `/kernel/target/`、`/dist/`、`/limine/`、`/iso_root/` 及镜像产物 |
| [.gitattributes](../.gitattributes) | 强制 `*.sh` 脚本在 Git 检出/提交时保持 LF (`\n`) |
| [.github/workflows/build.yml](../.github/workflows/build.yml) | GitHub Actions 自动编译、`py_compile` 校验、打包、QEMU 双阶段验证、8 项产物上传与 `v*` Release 自动发布 |
| [boot/limine.conf](../boot/limine.conf) | Limine v10 引导配置（`timeout: 1`，`protocol: limine`，`boot():/boot/wmos-kernel`） |
| [docs/DESIGN.md](DESIGN.md) | 系统架构与核心子系统设计文档（本文档） |
| [docs/CHANGELOG.md](CHANGELOG.md) | 版本里程碑与变更追踪日志 |
| [docs/COMMERCIAL.md](COMMERCIAL.md) | 工业边缘控制器、智能物联网网关与数字标牌产品化方案说明 |
| [docs/HARDWARE_KIT.md](HARDWARE_KIT.md) | ESP32-S3 实机硬件实验套件 BOM 清单与 COM2/Wi-Fi 接线指南 |
| [docs/APPLIANCE_AND_SANDBOX.md](APPLIANCE_AND_SANDBOX.md) | 垂直行业设备 OS 商业授权与 AI Agent 安全沙箱 API / Python SDK 落地指南 |
| [docs/book/README.md](book/README.md) | 11 章内核实战课程目录（对应 `docs/book/01-boot-and-ci.md` 至 `docs/book/11-appliance-license-and-ai-sandbox.md`） |
| [firmware/esp32_wmos_node/esp32_wmos_node.ino](../firmware/esp32_wmos_node/esp32_wmos_node.ino) | ESP32-S3 实机配套节点固件（COM2 UART 行协议 + Wi-Fi HTTP/MQTT/Modbus 联动） |
| [tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py) | 纯 Python 3 标准库 AI Agent 沙箱客户端 `WmosSandboxClient`、`rollback_guard` 与 `--smoke-test` 冒烟套件 |
| [scripts/build-images.sh](../scripts/build-images.sh) | 编译链接 `user/hello.S` 为 `dist/hello.elf` 并构建 `wmos.iso`、`wmos.img`、`wmos.qcow2`、`wmos.vmdk`、`wmos.vhd` 与 `SHA256SUMS.txt` |
| [scripts/verify-qemu.sh](../scripts/verify-qemu.sh) | 无头 QEMU BIOS + UEFI Boot #1/#2（`hostfwd=tcp:127.0.0.1:18080-:8080` + Python SDK 实测 + 双截图）验证脚本 |
| [user/hello.S](../user/hello.S) | 独立 Ring-3 x86_64 AT&T 汇编用户程序（链接至 `0x400000` 并打包为 `/bin/hello.elf`） |
| [kernel/Cargo.toml](../kernel/Cargo.toml) | `wmos-kernel` crate 元数据与 `limine = "0.5"` 依赖 |
| [kernel/.cargo/config.toml](../kernel/.cargo/config.toml) | 裸机目标与 `relocation-model=static`、`code-model=kernel` 编译参数 |
| [kernel/build.rs](../kernel/build.rs) | 传入 `-T kernel/linker-x86_64.ld` 链接参数并监听脚本变更 |
| [kernel/linker-x86_64.ld](../kernel/linker-x86_64.ld) | 高半核 ELF64 链接脚本（基址 `0xffffffff80000000`） |
| [kernel/src/main.rs](../kernel/src/main.rs) | `kmain` 初始化序列（`license::init`、`pkg::init`、`wallpaper::init`、`shortcuts::init`、`sandbox::init`、`httpd::init`、`sha256::self_test`、`wdt_kick`）与事件主循环 |
| [kernel/src/boot_info.rs](../kernel/src/boot_info.rs) | `BootSummary` 与 `FramebufferInfo` 引导信息契约 |
| [kernel/src/license/mod.rs](../kernel/src/license/mod.rs) | 硬件绑定 SHA-256 离线授权（`LicenseTier`、`ApplianceMode`、`generate_key`、`activate`、`/disk/license.key`） |
| [kernel/src/sandbox/mod.rs](../kernel/src/sandbox/mod.rs) | `CAP_*` 能力位掩码、RAMFS 快照（`snap_*`）、不可变审计日志与 JSON-RPC 调度 `handle_agent_json` |
| [kernel/src/crypto/mod.rs](../kernel/src/crypto/mod.rs) | 密码学子系统导出：`sha256` |
| [kernel/src/crypto/sha256.rs](../kernel/src/crypto/sha256.rs) | 纯 Rust `#![no_std]` FIPS 180-4 SHA-256 摘要实现（`Sha256`、`digest`、`hex`、`self_test`） |
| [kernel/src/ota/mod.rs](../kernel/src/ota/mod.rs) | 自验签 HTTP OTA 下载引擎（`OtaResult`、`pull_verified`） |
| [kernel/src/pkg/mod.rs](../kernel/src/pkg/mod.rs) | macOS `.app` 包管理器（6 款 `CATALOG` 应用、`/Applications/<Name>.app/Info.plist` 生成、`/disk/apps.cfg` 持久化、卸载清理快捷方式与 `install`/`remove`/`launch`） |
| [kernel/src/shell.rs](../kernel/src/shell.rs) | Mac/Linux POSIX `TerminalState`（管道/重定向/链式执行/目录/`brew --desktop`/`pkg`/`installer`/`trash`/`wallpaper`/`shortcut`/`desktop`/94 条命令、Tab 补全与 `ShellAction`） |
| [kernel/src/task/mod.rs](../kernel/src/task/mod.rs) | 3 任务 RTOS 优先级调度器（`TaskPriority`）、`global_asm!` 上下文切换与软件看门狗（`WdtStats`、`wdt_kick`） |
| [kernel/src/user/mod.rs](../kernel/src/user/mod.rs) | 用户态子系统导出：`elf` |
| [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) | ELF64 `ET_EXEC` 加载器、`UserAddressSpace` 隔离、16 KiB 用户栈与 `run_elf_sandboxed` / `SandboxPolicy` |
| [kernel/src/net/mod.rs](../kernel/src/net/mod.rs) | `NetConfig`、IPv4/ARP/DHCPv4/ICMP/UDP 协议栈与按需放行的 `httpd::on_tcp_packet` 8080 分发 |
| [kernel/src/net/tcp.rs](../kernel/src/net/tcp.rs) | 同步 `TcpStream` 状态机、`http_get`、`http_get_body`（`128 KiB` 上限）、MQTT 3.1.1 与 Modbus/TCP（FC `0x03`/`0x06`） |
| [kernel/src/net/httpd.rs](../kernel/src/net/httpd.rs) | 可选按需启停嵌入式 HTTP/1.1 `:8080` 服务器（个人模式默认 `ENABLED = false`；`httpd start` 开启） |
| [kernel/src/iot/mod.rs](../kernel/src/iot/mod.rs) | IoT 设备注册表与统一控制总线（`DeviceKind`、`SmartDevice`、`toggle`、`mcu_send`、`set_endpoint`） |
| [kernel/src/iot/fleet.rs](../kernel/src/iot/fleet.rs) | `FleetSignage` 远程数字标牌公告存储与 HTTP 同步（`init`、`snapshot`、`sync`） |
| [kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs) | 统一文件系统层：RAMFS 树形目录（`RAMDIRS`/`mkdir`/`rmdir`/`remove_tree`/`copy`/`rename`、`.Trash` 移入/还原/清空与快照钩子）、FAT32 `/disk/<8.3>` 与只读锁 |
| [kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs) | GPT (`EFI PART`, `ef00`) 与 FAT32 BPB/簇链/LFN+8.3 读写及根目录文件增删驱动 |
| [kernel/src/arch/mod.rs](../kernel/src/arch/mod.rs) | 架构层导出：`cpu`、`gdt`、`idt`、`io`、`pic`、`pit`、`rtc`、`serial`、`syscall` |
| [kernel/src/arch/io.rs](../kernel/src/arch/io.rs) | 端口 I/O：`inb`、`outb`、`inw`、`outw`、`inl`、`outl` 与 `io_wait` |
| [kernel/src/arch/cpu.rs](../kernel/src/arch/cpu.rs) | `cli`、`sti`、`hlt`、`sti_and_hlt`、`halt_loop`、`rdtsc`、`read_cr3`、`invlpg`、`reboot`、`shutdown` |
| [kernel/src/arch/serial.rs](../kernel/src/arch/serial.rs) | COM1 (`0x3F8`) 内核串口日志与 COM2 (`0x2F8`) 115200 8N1 外部 MCU 行通信驱动 |
| [kernel/src/arch/gdt.rs](../kernel/src/arch/gdt.rs) | 7 项 64 位 GDT（含 `USER_DS`/`USER_CS`）、`Tss`、`TSS_RSP0_STACK` 与 `DOUBLE_FAULT_STACK`（IST1） |
| [kernel/src/arch/pic.rs](../kernel/src/arch/pic.rs) | 双 8259 PIC 重映射（`0x20`/`0x28`）、IRQ 掩码配置与 `send_eoi` |
| [kernel/src/arch/pit.rs](../kernel/src/arch/pit.rs) | 8254 PIT 通道 0（100 Hz）全局滴答计数 |
| [kernel/src/arch/rtc.rs](../kernel/src/arch/rtc.rs) | CMOS (`0x70`/`0x71`) 实时时钟 `RtcDateTime` 读取与 BCD/12h 解码 |
| [kernel/src/arch/idt.rs](../kernel/src/arch/idt.rs) | 256 项 IDT、`global_asm!` 中断桩、`isr_dispatch` 与 CPL=3 用户态异常隔离恢复 |
| [kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs) | `IA32_EFER.SCE`/`STAR`/`LSTAR`/`FMASK` 配置、16 KiB `SYSCALL_STACK`、`global_asm!` 快速系统调用与用户态进出蹦床 |
| [kernel/src/mem/mod.rs](../kernel/src/mem/mod.rs) | 内存管理导出：`heap`、`pmm`、`vmm` |
| [kernel/src/mem/pmm.rs](../kernel/src/mem/pmm.rs) | 128 KiB 物理页帧位图分配器（最高 4 GiB）与 `PmmStats` |
| [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) | 4 级页表映射/解映射、`USER_ACCESSIBLE`、`UserAddressSpace` 隔离与自检 |
| [kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs) | `HEAP_START` 内核堆映射、`#[global_allocator]` 与自检 |
| [kernel/src/drivers/mod.rs](../kernel/src/drivers/mod.rs) | 设备驱动导出：`ahci`、`e1000`、`keyboard`、`mouse`、`pci`、`ps2` |
| [kernel/src/drivers/pci.rs](../kernel/src/drivers/pci.rs) | PCI 配置空间（`0xCF8`/`0xCFC`）总线 `0..=7` 设备枚举（含 `bar0`/`bar5`）与厂商/类别映射 |
| [kernel/src/drivers/ahci.rs](../kernel/src/drivers/ahci.rs) | AHCI SATA 控制器 DMA 读写驱动（`IDENTIFY 0xEC`、`READ_DMA_EXT 0x25`、`WRITE_DMA_EXT 0x35`、`FLUSH_CACHE_EXT 0xEA`） |
| [kernel/src/drivers/e1000.rs](../kernel/src/drivers/e1000.rs) | Intel e1000/e1000e NIC DMA 驱动（MMIO 128 KiB、16 槽 RX/TX 环与 `NicInfo`） |
| [kernel/src/drivers/ps2.rs](../kernel/src/drivers/ps2.rs) | 8042 PS/2 双端口控制器与鼠标流模式安全初始化 |
| [kernel/src/drivers/keyboard.rs](../kernel/src/drivers/keyboard.rs) | Set 1 + `0xE0` + `LEFT_CTRL` 键盘扫描码解码（含 `F1`/`F2`/`F3`/`F4`/`Home`/`End`/`Delete`/`Ctrl(u8)`）与 128 槽 SPSC 队列 |
| [kernel/src/drivers/mouse.rs](../kernel/src/drivers/mouse.rs) | IRQ12 3 字节 PS/2 鼠标包同步解码与原子坐标状态 |
| [kernel/src/gfx/mod.rs](../kernel/src/gfx/mod.rs) | 图形层导出：`apps`、`color`、`desktop`、`fb`、`font`、`kiosk`、`plugin`、`shortcuts`、`ui`、`wallpaper` 及 `DesktopState` |
| [kernel/src/gfx/color.rs](../kernel/src/gfx/color.rs) | RGBX/BGRX 掩码打包与 4 套主题（`Theme::{Dark, Light, Ocean, Amber}` + `ThemePalette`） |
| [kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs) | 双缓冲 RAM 帧缓存、整数圆角矩形、BMP/PPM 整数自适应像素块传输（`blit_rgb_image`/`blit_rgb_thumbnail`）与 MMIO 局部刷新 |
| [kernel/src/gfx/font.rs](../kernel/src/gfx/font.rs) | 95 字符 `0x20..=0x7E` 的 `8x8` 点阵字库 |
| [kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs) | 24/32-bit BMP 与 P6 PPM 解码器、24-bit BMP 编码器、4 张内置 Sequoia/Sonoma/Aurora/Ocean `.bmp` 壁纸、`Cover/Stretch/Tile` 适配、HTTP 拉取与 `/disk/wall.cfg` 持久化 |
| [kernel/src/gfx/shortcuts.rs](../kernel/src/gfx/shortcuts.rs) | 4 个内置系统桌面图标 + 用户与软件快捷方式（`.lnk` 描述文件、安装联动与 `/disk/desk.cfg` 持久化） |
| [kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs) | 可插拔 UI 外壳注册表（`UiShellPlugin`、`UiPluginId::{MacOs, Classic, Terminal, Kiosk}`、Top Menu Bar 含 `[DT]`/`[Find]` 与 9 图标 Dock） |
| [kernel/src/gfx/kiosk.rs](../kernel/src/gfx/kiosk.rs) | 全屏 Kiosk 数字标牌看板视图（`DISK RO`/`DISK RW` 徽章、2x 时钟、Fleet 公告卡与底部状态栏） |
| [kernel/src/gfx/ui.rs](../kernel/src/gfx/ui.rs) | `StackBuf<N>`、`Window::draw_themed`（macOS 居中标题与交通灯 `Close`/`Minimize`/`Zoom`）与 `CursorLayer` |
| [kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs) | 桌面应用：Sequoia `Finder`（含图片缩略图、`[Set BG]`/`[+DT]`）、`TextEdit`、`CalculatorApp`、`PaintApp`（`Save`/`SetBG`）、`AppStoreApp`（`[AutoDT]`/`[+DT]`）、`SettingsApp`（壁纸选单/适配切换）与 `IotApp` |
| [kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs) | `DesktopState` 9 窗口合成器、桌面图标网格/双击/拖放、桌面右键上下文菜单、`F4` 显示桌面、`F1` Spotlight 与 Dock 控制 |

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 3. 内存空间与链接布局

### 3.1 高半核 ELF64 链接布局（`kernel/linker-x86_64.ld`）

- **目标格式与入口**：`OUTPUT_FORMAT(elf64-x86-64)`、`ENTRY(kmain)`。
- **高半核起始虚拟地址**：`. = 0xffffffff80000000;`（配合 `code-model=kernel` 处于高 2 GiB 地址空间）。
- **程序头 (`PHDRS`)**：3 个 `PT_LOAD` 段：`text`、页对齐后的 `rodata`、页对齐后的 `data`（含 `.bss` 和 `COMMON`）。
- **Limine 请求段保护**：在 `.data` 段中显式保留 `KEEP(*(.requests_start_marker))`、`KEEP(*(.requests))`、`KEEP(*(.requests_end_marker))`，并丢弃 `.eh_frame*` 与 `.note .note.*`。

### 3.2 Limine 请求、PMM、VMM、Heap 与 MMIO 虚拟地址布局

[kernel/src/main.rs](../kernel/src/main.rs) 注册 4 项 Limine 请求（`BASE_REVISION`、`FRAMEBUFFER_REQUEST`、`MEMORY_MAP_REQUEST`、`HHDM_REQUEST`），`BootSummary::from_limine` 统计 `usable_ram_bytes` 与 `total_ram_bytes`。

| 虚拟/物理地址空间 | 用途与容量参数 | 定义位置 |
| :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- | :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- | :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- |
| `0x0000_0000_0040_0000` .. `< 0x0000_7000_0000_0000` (`USER_ADDR_CEIL`) | Ring-3 用户态 ELF64 `PT_LOAD` 隔离映射区（低半部每进程独立 PML4 + `USER_ACCESSIBLE`） | [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) |
| `0x0000_7FFF_F000_0000` .. `0x0000_7FFF_F000_4000` (`USER_STACK_BASE`, 4 页 = 16 KiB) | Ring-3 用户态隔离栈区（初始 `USER_RSP_INIT = 0x0000_7FFF_F000_3FF0`，16 字节对齐） | [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) |
| `0x0000_0000_0010_0000` (`MIN_USABLE_PHYS`) .. `4 GiB` (`MAX_PHYS`) | PMM 4 KiB 页帧位图管理区（`[u64; 16384]` = 128 KiB，最多 `1_048_576` 帧，1 MiB 以下保留） | [kernel/src/mem/pmm.rs](../kernel/src/mem/pmm.rs) |
| `0xffff_8000_0000_0000` (HHDM 基址) | Limine 物理内存直映区，供 VMM 访问四级页表及 AHCI 访问物理 DMA 帧 | [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) |
| `0xffff_9000_0000_0000` (`TEST_BASE`, 最多扫描 4096 页) | VMM `self_test()` 动态映射/写入 `0x574D_4F53_CAFE_BABE`/解映射测试虚址段 | [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) |
| `0xffff_a000_0000_0000` (`HEAP_START`, 2 MiB .. 16 MiB) | 内核堆区（`MIN_PAGES = 512` .. `MAX_PAGES = 4096`，映射 `PRESENT \| WRITABLE`） | [kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs) |
| `0xffff_b000_0000_0000` (`AHCI_MMIO_VIRT`, 2 页 = 8 KiB) | AHCI HBA BAR5 寄存器映射区（`PRESENT \| WRITABLE \| WRITE_THROUGH \| CACHE_DISABLE`） | [kernel/src/drivers/ahci.rs](../kernel/src/drivers/ahci.rs) |
| `0xffff_b001_0000_0000` (`E1000_MMIO_VIRT`, 32 页 = 128 KiB) | Intel e1000 NIC BAR0 寄存器映射区（`PRESENT \| WRITABLE \| WRITE_THROUGH \| CACHE_DISABLE`） | [kernel/src/drivers/e1000.rs](../kernel/src/drivers/e1000.rs) |
| `0xffff_ffff_8000_0000` | 内核 ELF64 高半核代码/只读数据/数据/BSS 映射基址 | [kernel/linker-x86_64.ld](../kernel/linker-x86_64.ld) |

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 4. 启动时序与串口状态契约

### 4.1 从引导移交到调度事件循环

```mermaid
sequenceDiagram
    participant Limine as "Limine v10"
    participant KMain as "kmain (main.rs)"
    participant Arch as "GDT/PIC/IDT/PIT/RTC"
    participant Mem as "PMM / VMM / Heap / SHA256"
    participant Bus as "PCI / AHCI / e1000"
    participant FS as "RAMFS & FAT32"
    participant Task as "Scheduler & WDT"
    participant Net as "Net (DHCP/TCP/HTTP/MQTT/Modbus + httpd :8080)"
    participant Sec as "License & AI Sandbox"
    participant IoT as "IoT & Fleet Signage"
    participant UI as "Desktop & Kiosk"

    Limine->>KMain: "Enter kmain() with HHDM, MemMap, FB"
    KMain->>KMain: "cli() + serial::init() -> [wmos] boot ok (v9.0.0)"
    KMain->>Arch: "gdt::init() + pic::init() + idt::init() + syscall::init()"
    KMain->>Arch: "com2_init() -> [wmos] com2 mcu uart ok"
    KMain->>Mem: "pmm/vmm/heap init + sha256::self_test() -> [wmos] sha256 self-test ok"
    KMain->>Arch: "rtc::read() -> [wmos] rtc ok"
    KMain->>FS: "fs::init() + self_test() -> [wmos] fs ok"
    KMain->>Bus: "pci::init() + ahci::init() -> [wmos] ahci ok disks=0|1"
    KMain->>FS: "fs::mount_fat32_disk() -> [wmos] disk fat32 ok|skipped"
    KMain->>Task: "task::init() (2 initial yields) -> [wmos] sched ok"
    KMain->>Bus: "e1000::init() -> [wmos] e1000 ok|skipped"
    KMain->>Net: "net::init() -> [wmos] net ok ip=10.0.2.15"
    KMain->>Sec: "license::init() + self_test() -> [wmos] license ok hw=12HEX tier=COM|PRO|ENT"
    KMain->>FS: "pkg::init() -> [wmos] pkg ok catalog=6 installed=<n>"
    KMain->>UI: "wallpaper::init() + shortcuts::init() -> [wmos] wallpaper ok + shortcuts ok"
    KMain->>Sec: "sandbox::init() -> [wmos] sandbox ok"
    KMain->>Net: "net::httpd::init() -> [wmos] httpd standby (personal mode)"
    KMain->>IoT: "iot::init() + fleet::init() -> [wmos] iot hub ok devices=4"
    KMain->>Arch: "pit::init() + mouse::set_bounds + ps2::init() -> [wmos] pit+ps2 ok"
    KMain->>UI: "DesktopState::new() -> [wmos] ui plugin=macos + desktop rendered"
    KMain->>Task: "task::wdt_kick() + sti() -> [wmos] ready"
    loop "RTOS Priority/WDT + HTTP :8080 + IRQ Event Loop"
        KMain->>Net: "net::poll() -> httpd::on_tcp_packet (port 8080)"
        KMain->>UI: "handle_key / handle_mouse / handle_tick(>=20)"
        KMain->>Task: "wdt_kick() (every UI tick) + task::yield_now()"
        KMain->>KMain: "cli() + check empty + sti_and_hlt()"
    end
```

### 4.2 COM1 串口驱动与状态标记契约

COM1（端口 `0x3F8`，[kernel/src/arch/serial.rs](../kernel/src/arch/serial.rs)）初始化为 `115200` 波特率、`8N1`、14 字节 FIFO（`0xC7`），执行环回自检后恢复 `MCR = 0x0F`。

| 串口标记 | 输出位置 | 含义与验证要求 |
| :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- | :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- | :### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

--- |
| `[wmos] boot ok (v10.0.0)` | `main.rs` | COM1 初始化完成（BIOS/UEFI 必检前缀 `[wmos] boot ok`） |
| `[wmos] gdt+tss ok` | `main.rs` | 64 位 GDT、TSS 与 IST1 双重错误栈加载完成（BIOS/UEFI 必检） |
| `[wmos] idt+pic ok` | `main.rs` | 双 8259 PIC 重映射与 256 项 IDT 加载完成（BIOS/UEFI 必检） |
| `[wmos] syscall+ring3 ok` | `main.rs` | 7 项 GDT（含 Ring-3 段）及 `SYSCALL`/`SYSRET` MSR 配置完成（BIOS/UEFI 必检） |
| `[wmos] com2 mcu uart ok` | `main.rs` | COM2 (`0x2F8`, 115200 8N1) 外部 MCU 串口通道初始化完成（BIOS/UEFI 必检） |
| `[wmos] pmm ok free=<n> total=<n> frames` | `main.rs` | PMM 位图初始化完成（BIOS/UEFI 必检前缀 `[wmos] pmm ok`） |
| `[wmos] vmm self-test ok` | `main.rs` | VMM 4 级页表自检通过（BIOS/UEFI 必检） |
| `[wmos] heap ok size=<kib> KiB` | `main.rs` | 内核堆映射与自由链表初始化完成（BIOS/UEFI 必检前缀 `[wmos] heap ok`） |
| `[wmos] heap self-test ok` | `main.rs` | `Box`/`Vec`/`String` 分配与合并释放自检通过（BIOS/UEFI 必检） |
| `[wmos] sha256 self-test ok` | `main.rs` | 纯 Rust FIPS 180-4 SHA-256 标准向量 `"abc"` 摘要自检通过（BIOS/UEFI 必检） |
| `[wmos] rtc ok YYYY-MM-DD HH:MM:SS` | `main.rs` | CMOS RTC 首次一致读取成功（BIOS/UEFI 必检前缀 `[wmos] rtc ok`） |
| `[wmos] fs ok files=<n> bytes=<b>` | `main.rs` | RAMFS 预置文件加载及自检通过（BIOS/UEFI 必检前缀 `[wmos] fs ok`） |
| `[wmos] pci ok devices=<n>` | `main.rs` | PCI 总线 `0..=7` 枚举完成（BIOS/UEFI 必检前缀 `[wmos] pci ok`） |
| `[wmos] ahci ok disks=<0\|1> model=<m> sectors=<s>` | `main.rs` | AHCI 探测与 `IDENTIFY` 完成（BIOS/UEFI 必检前缀 `[wmos] ahci ok`；UEFI 挂载磁盘必检 `[wmos] ahci ok disks=1`） |
| `[wmos] disk fat32 ok files=<n>` / `[wmos] disk fat32 skipped` | `main.rs` | 挂盘时索引 `/disk/` 文件数（UEFI 必检 `[wmos] disk fat32 ok`）；无盘时打印 `skipped` |
| `[wmos] sched ok tasks=<n>` | `main.rs` | 3 任务 RTOS 调度器初始化且至少完成 2 次上下文切换（BIOS/UEFI 必检前缀 `[wmos] sched ok`） |
| `[wmos] license ok hw=<12HEX> tier=<COM\|PRO\|ENT>` | `license/mod.rs` | 硬件指纹授权引擎初始化并加载 `/disk/license.key`（BIOS/UEFI 必检前缀 `[wmos] license ok`；Boot #2 必检 `tier=PRO`） |
| `[wmos] sandbox ok` | `main.rs` | AI Agent 安全沙箱初始化并采集 `"base"` RAMFS 基线快照（BIOS/UEFI 必检） |
| `[wmos] httpd standby (personal mode)` | `main.rs` | 个人模式默认不监听 HTTP `:8080` 后端（BIOS/UEFI 必检） |
| `[wmos] httpd started port=8080` / `[wmos] httpd stopped` | `httpd.rs` | 用户通过 `httpd start|stop` 或 `Settings` 按需启停可选 HTTP 服务器（Boot #2 SDK 联调必检 `started`） |
| `[wmos] ui plugin=<macos\|classic\|terminal\|kiosk>` | `desktop.rs` | 初始化或热切换可插拔桌面 UI 外壳（BIOS/UEFI 必检初始 `[wmos] ui plugin=macos`；Boot #1 覆盖多插件切换） |
| `[wmos] ui theme=<Dark\|Light\|Ocean\|Amber>` | `desktop.rs` | 切换外观主题色板（UEFI Boot #1 必检 `Light` 与 `Dark`） |
| `[wmos] e1000 ok mac=<mac>` / `[wmos] e1000 skipped` | `main.rs` | 检测到 Intel e1000/e1000e 并完成 MMIO 与收发环初始化（UEFI Boot #1 必检前缀 `[wmos] e1000 ok mac=`） |
| `[wmos] net ok ip=<ip> gw=<gw>` | `main.rs` | IPv4/ARP/ICMP/UDP/TCP 协议栈启动（UEFI Boot #1 必检前缀 `[wmos] net ok ip=10.0.2.15`） |
| `[wmos] iot hub ok devices=<n>` | `main.rs` | IoT 设备中心初始化完成（预置 4 台设备，BIOS/UEFI 必检前缀 `[wmos] iot hub ok`） |
| `[wmos] pit+ps2 ok` | `main.rs` | 100 Hz PIT 与 8042 PS/2 初始化完成（BIOS/UEFI 必检） |
| `[wmos] limine rev=<r> hhdm=<hex>` | `main.rs` | 打印 Limine 协议版本号与 HHDM 基址 |
| `[wmos] memmap entries=<n> usable=<m> MiB total=<m> MiB` | `main.rs` | 打印物理内存表项数及可用/总内存 MiB |
| `[wmos] fb=<w>x<h> bpp=<b> pitch=<p>` | `main.rs` | 打印帧缓冲分辨率、位深与行距（BIOS/UEFI 必检前缀 `[wmos] fb=`） |
| `[wmos] fb double-buffer ok (<w>x<h>, <kib> KiB)` | `desktop.rs` | RAM 双缓冲分配成功（BIOS/UEFI 必检前缀 `[wmos] fb double-buffer ok`） |
| `[wmos] desktop rendered` | `main.rs` | 初始桌面、窗口、任务栏与光标渲染完成（BIOS/UEFI 必检） |
| `[wmos] ready` | `main.rs` | 已执行 `wdt_kick()` 与 `sti()` 开启中断并进入主循环（BIOS/UEFI 必检） |
| `[wmos] mouse active (<x>, <y>)` | `desktop.rs` | 首次收到鼠标有效数据包（UEFI 交互必检前缀 `[wmos] mouse active`） |
| `[wmos] cmd: <cmd>` | `shell.rs` | 终端执行命令（UEFI Boot #1 覆盖 `license`/`appliance`/`snap`/`sandbox`/`httpd`/`modbus`/`ota`/`fleet`/`kiosk` 及网络/磁盘指令；Boot #2 冷重启必检 `cat /disk/persist.txt`） |
| `[wmos] license keygen <key>` | `shell.rs` | `license keygen` 生成并输出 `WMOS-<COM\|PRO\|ENT>-<12HEX>` 密钥（UEFI Boot #1 必检 `WMOS-PRO-`） |
| `[wmos] license activated tier=<COMMUNITY\|PRO\|ENTERPRISE>` | `license/mod.rs` | 大小写不敏感验签激活密钥并持久化 `/disk/license.key`（UEFI Boot #1 必检 `tier=PRO`） |
| `[wmos] appliance mode=<desktop\|nas\|router\|thinclient\|sandbox>` | `license/mod.rs` | 切换垂直行业设备工作人格（UEFI Boot #1 必检 `mode=sandbox`） |
| `[wmos] sandbox test ok` | `shell.rs` | `sandbox test` 完成快照回滚、能力拒绝与 Ring-3 配额拦截自检（UEFI Boot #1 必检） |
| `[wmos] sandbox quota exceeded` | `syscall.rs` | Ring-3 进程超出 `SandboxPolicy.max_syscalls` 或违规写时由内核安全终止（退出码 `-2`，Boot #1/#2 必检） |
| `[wmos] agent allow <op>` / `[wmos] agent deny <op>` | `sandbox/mod.rs` | `POST /api/agent` 能力位掩码鉴权放行或拒绝操作并记录不可变审计日志（Boot #2 SDK 联调必检） |
| `[wmos] fs cat <name> ok` | `shell.rs` | `cat` 成功读取 RAMFS 或 FAT32 磁盘文件（UEFI Boot #1 与 Boot #2 必检） |
| `[wmos] fs disk write <norm> ok (<B> B)` | `fs/mod.rs` | `write`/`append`/`touch` 成功写入根目录 `/disk/<8.3>` FAT32 文件并刷盘 |
| `[wmos] fs write blocked (ro)` | `fs/mod.rs` | Kiosk 只读锁（`DISK_READONLY = true`）启用期间拦截 `/disk/` 写/删请求（UEFI Boot #1 必检） |
| `[wmos] pkg ok catalog=<n> installed=<m>` | `pkg/mod.rs` | macOS `.app` 包管理器初始化完成并从 `/disk/apps.cfg` 恢复已安装应用列表（BIOS/UEFI 必检前缀 `[wmos] pkg ok`；Boot #2 必检 `installed=3`） |
| `[wmos] pkg install <id> ok` | `pkg/mod.rs` | 软件包安装并写入 `/Applications/<Name>.app/Info.plist` 与 `/disk/apps.cfg` 成功 |
| `[wmos] pkg remove <id> ok` | `pkg/mod.rs` | 卸载 `.app` 捆绑包并同步更新 `/disk/apps.cfg` 成功 |
| `[wmos] pkg launch <id> ok` | `pkg/mod.rs` | 成功运行 `.app`（内置工具或 Ring-3 ELF64 二进制） |
| `[wmos] trash move <src> -> <dst>` | `fs/mod.rs` | 文件或 `.app` 移入 `.Trash` 废纸篓完成 |
| `[wmos] trash restore <base>` | `fs/mod.rs` | 从 `.Trash` 还原文件至原始位置成功 |
| `[wmos] trash empty count=<n>` | `fs/mod.rs` | 清空 `.Trash` 并释放 `<n>` 条项目 |
| `[wmos] wallpaper ok source=<src> (<w>x<h>)` | `wallpaper.rs` | 预置 `.bmp` 壁纸与 `/disk/wall.cfg` 持久化恢复完成（BIOS/UEFI 必检前缀 `[wmos] wallpaper ok`；Boot #2 必检 `source=home/wmos/Pictures/sequoia.bmp`） |
| `[wmos] wallpaper set <src> (<w>x<h>)` / `gradient` | `wallpaper.rs` | 运行期设置图片壁纸或渐变壁纸并持久化 `/disk/wall.cfg` |
| `[wmos] wallpaper fit=<cover\|stretch\|tile>` | `wallpaper.rs` | 切换壁纸适配缩放模式并持久化 `/disk/wall.cfg` |
| `[wmos] shortcuts ok built_in=4 user=<n>` | `shortcuts.rs` | 桌面图标与 `/disk/desk.cfg` 用户快捷方式恢复完成（BIOS/UEFI 必检前缀 `[wmos] shortcuts ok`；Boot #2 必检 `built_in=4 user=2`） |
| `[wmos] shortcut add <id> -> <label>` / `remove <id>` | `shortcuts.rs` | 创建或移除桌面快捷方式（同步 `/home/wmos/Desktop/<id>.lnk` 与 `/disk/desk.cfg`） |
| `[wmos] desktop show` / `[wmos] desktop restore` | `desktop.rs` | `F4`、顶栏 `[DT]` 或 `desktop show` 最小化窗口显示桌面/恢复窗口 |
| `[wmos] fs disk rm <norm> ok` | `fs/mod.rs` | `rm` 或 `FilesApp` 成功删除根目录 `/disk/<8.3>` FAT32 文件并释放簇链 |
| `[wmos] dhcp ok ip=<ip> gw=<gw>` | `shell.rs` | `dhcp` 成功完成 `DHCPDISCOVER`/`DHCPOFFER`/`DHCPREQUEST`/`DHCPACK` 租约获取 |
| `[wmos] http ok <ip>:<port><path>` | `shell.rs` | `http` 成功经 TCP/IPv4 发送 `HTTP/1.0 GET` 并收到响应 |
| `[wmos] mqtt ok <topic>=<msg>` | `shell.rs` | `mqtt` 成功完成 MQTT 3.1.1 `CONNECT`/`CONNACK`/QoS-0 `PUBLISH`/`DISCONNECT` |
| `[wmos] modbus read ok` | `shell.rs` | `modbus read` 成功完成 FC `0x03` 读保持寄存器（UEFI Boot #1 必检） |
| `[wmos] modbus write ok reg<addr>=<val>` | `shell.rs` | `modbus write` 成功完成 FC `0x06` 写单寄存器与回显校验（UEFI Boot #1 必检） |
| `[wmos] ota verified sha256=<hex> dest=<path> bytes=<n>` | `ota/mod.rs` | OTA 拉取 `<path>` 与 `<path>.sha256` 并通过 64 位 SHA-256 验签落盘（UEFI Boot #1 必检前缀） |
| `[wmos] fleet sync ok` | `iot/fleet.rs` | `fleet sync` 成功经 HTTP 更新 `FleetSignage` 公告内容（UEFI Boot #1 必检） |
| `[wmos] kiosk ro=on` / `[wmos] kiosk ro=off` | `shell.rs` | 终端开启或关闭 FAT32 磁盘只读保护（UEFI Boot #1 必检 `[wmos] kiosk ro=on`） |
| `[wmos] kiosk mode=on` / `[wmos] kiosk mode=off` | `desktop.rs` | 进入或退出全屏 Kiosk 数字标牌看板视图（UEFI Boot #1 必检 `[wmos] kiosk mode=on`） |
| `[wmos] iot toggle <id> ok state=<on\|off>` | `iot/mod.rs` | IoT 设备成功通过对应传输通道切换状态 |
| `[wmos] mcu ok <reply>` | `iot/mod.rs` | COM2 UART MCU 成功返回一行应答 |
| `[wmos] ping <ip> ok rtt=<ms>ms` | `shell.rs` | `ping` 收到首个匹配 ICMP Echo Reply 并输出往返时间 |
| `[wmos] udp sent <ip>:<port>` | `shell.rs` | `udp` 命令成功通过 `net::send_udp` 发送 UDP/IPv4 数据报 |
| `[wmos] user: <line>` | `syscall.rs` | Ring-3 用户程序通过 `SYS_WRITE` 输出的一行标准输出（UEFI Boot #1 必检） |
| `[wmos] user elf exit=<code>` | `elf.rs` | Ring-3 ELF64 进程退出并回收地址空间（UEFI Boot #1 必检经 OTA 下载验证后的 `exec /disk/otaapp.elf` 输出 `[wmos] user elf exit=0`） |
| `[wmos] user fault vec=<v> err=<e> rip=<r>` | `idt.rs` | 捕获 CPL=3 用户态异常并隔离中止进程，不触发内核停机 |
| `[wmos] notepad saved <name> (<n> B)` | `apps.rs` | `Notepad` 保存文件到 RAMFS 或根目录 `/disk/<8.3>` FAT32 磁盘 |
| `[wmos] reboot requested` / `[wmos] poweroff requested` | `shell.rs` / `desktop.rs` | 触发重启或 ACPI 关机 |
| `[wmos] EXCEPTION vec=<v> err=<e> rip=<r> rsp=<s>` | `idt.rs` | 捕获 CPU 异常 `0..=31` 并停机（BIOS/UEFI 严禁出现） |
| `[wmos] PANIC: <info>` | `main.rs` | 内核发生 Rust Panic 并停机（BIOS/UEFI 严禁出现） |

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 5. 核心子系统详细设计

### 5.1 架构层、7 项 GDT 与快速系统调用（`kernel/src/arch/`）

- **COM1/COM2 双串口驱动（[serial.rs](../kernel/src/arch/serial.rs)）**：COM1 (`0x3F8`) 专用于内核启动/诊断串口输出；`com2_init()` 将 COM2 (`0x2F8`) 配置为 `115200 8N1` 与 14 字节 FIFO 并执行环回自检，提供 `com2_write_bytes(data)` 与 `com2_exchange_line(cmd, timeout_ticks)`（排空残留 RX `LSR_RX_READY (0x01)` 后写入换行命令并在 PIT 超时内协作等待最多 128 字节 MCU 响应行）。
- **16/32 位端口 I/O 与关机（[io.rs](../kernel/src/arch/io.rs), [cpu.rs](../kernel/src/arch/cpu.rs)）**：`inw`/`outw`/`inl`/`outl` 供 PCI 与 ACPI 端口访问；`cpu::shutdown()` 关中断后依次向 QEMU/Bochs/VirtualBox ACPI 关机端口写入 `outw(0x604, 0x2000)`、`outw(0xB004, 0x2000)`、`outw(0x4004, 0x3400)`，未立即断电则进入 `halt_loop()`。`sti_and_hlt()` 原子开中断休眠。
- **7 项 GDT/TSS 与用户态异常隔离（[gdt.rs](../kernel/src/arch/gdt.rs), [idt.rs](../kernel/src/arch/idt.rs)）**：
  - `GDT` 扩展至 7 项以契合 x86_64 `STAR`/`SYSRETQ` 选择子顺序：`0x00` Null、`0x08` `KERNEL_CS`、`0x10` `KERNEL_DS`、`0x18` User Data（`USER_DS = 0x1B`）、`0x20` User Code（`USER_CS = 0x23`）、`0x28`/`0x30` 16 字节 TSS；`tss.rsp[0]` 指向 16 KiB `TSS_RSP0_STACK` 栈顶，`tss.ist[0]` 指向 16 KiB `DOUBLE_FAULT_STACK` 栈顶。
  - 256 项 IDT + `global_asm!` 15 寄存器保存桩；`isr_dispatch` 对 `0..=31` 异常检测 `(frame.cs & 3) == 3`，若源于 CPL=3 用户态则打印 `[wmos] user fault vec=<v> err=<e> rip=<r>` 并调用 `syscall::abort_user_from_fault(-1)` 隔离终止用户进程而不触发内核停机；8259 PIC 重映射 `0x20`/`0x28`（掩码 `0xF8`/`0xEF`）、100 Hz PIT（`11931`）、CMOS `0x70`/`0x71` 双读一致性 `RtcDateTime`。
- **Ring-3 `syscall`/`sysret` 与用户态进出蹦床（[syscall.rs](../kernel/src/arch/syscall.rs)）**：
  - `init()` 置位 `IA32_EFER (0xC000_0080)` `SCE`（bit 0），设置 `IA32_STAR (0xC000_0081) = (0x0010 << 48) | (0x0008 << 32)`、`IA32_LSTAR (0xC000_0082) = syscall_entry` 与 `IA32_FMASK (0xC000_0084) = 0x200`（进入内核时屏蔽 `IF`）。
  - 维护独立 16 KiB `SYSCALL_STACK`；`global_asm!` 中的 `syscall_entry` 保存用户 `rsp` 至 `USER_RSP_SCRATCH` 并切至 `SYSCALL_STACK_TOP`，重排 System V 参数 `(rax, rdi, rsi, rdx)` 调用 `syscall_dispatch(num, a1, a2, a3)` 后执行 `sysretq` 返回。
  - **沙箱系统调用配额（`SandboxPolicy`）**：`syscall_dispatch` 读取 `ACTIVE_POLICY` 与原子计数 `SYSCALL_COUNT`，当总次数超出 `policy.max_syscalls` 或 `num == SYS_WRITE && !policy.allow_write` 时，打印 `[wmos] sandbox quota exceeded` 并通过 `syscall_return_to_kernel(-2)` 立即终止当前 Ring-3 进程。
  - 支持 4 个系统调用：`SYS_WRITE (1)`（`verify_user_readable` 检查 `< USER_ADDR_LIMIT = 0x0000_7FFF_FFFF_0000`、`len <= 4096` 与 `vmm::translate`，采集标准输出并逐行输出 `[wmos] user: <line>`）、`SYS_GETPID (20)`、`SYS_UPTIME (96)`、`SYS_EXIT (60)`（通过 `syscall_return_to_kernel` 切回 `KERNEL_CR3_VAL` 与 `KERNEL_SAVE_RSP`）。
  - `enter_user_mode` 与 `enter_user_mode_with_policy(entry_rip, user_rsp, user_cr3, policy)` 经 `enter_user_trampoline` 切换至 `user_cr3` 并 `iretq` 进入 CPL=3，退出或配额中止后返回 `(exit_code, stdout)`。

### 5.2 内存管理与独立用户地址空间（`kernel/src/mem/`）

- **PMM（[pmm.rs](../kernel/src/mem/pmm.rs)）**：`IrqGuard` + `[u64; 16384]` 4 KiB 位图（`[0x10_0000, 4 GiB)`）。
- **VMM 与 `UserAddressSpace`（[vmm.rs](../kernel/src/mem/vmm.rs)）**：
  - 支持 `USER_ACCESSIBLE = 1 << 2`、`WRITE_THROUGH = 1 << 3` 与 `CACHE_DISABLE = 1 << 4`；导出 `hhdm_offset()`、`kernel_cr3()` 与 `write_cr3()`。
  - `UserAddressSpace` 通过 `create_user_space()` 分配独立 PML4，清零低半部 `0..256` 并复制内核高半部 `256..512`；`map_user_page` / `ensure_user_page` 按需分配并跟踪全部页表帧与用户数据帧至 `owned_frames`，`Drop` 时自动归还所有物理帧至 PMM。
- **Heap（[heap.rs](../kernel/src/mem/heap.rs)）**：映射 `2 MiB .. 16 MiB` 于 `HEAP_START = 0xFFFF_A000_0000_0000`，`AllocHeader` 支持任意对齐无泄漏合并释放。

### 5.3 PCI 枚举、AHCI SATA DMA 与 Intel e1000 网卡驱动（`kernel/src/drivers/`）

- **PCI 配置空间枚举（[pci.rs](../kernel/src/drivers/pci.rs)）**：
  - 使用标准 Type 1 配置机制端口 `PCI_CONFIG_ADDR (0xCF8)` 与 `PCI_CONFIG_DATA (0xCFC)`（使能位 `0x8000_0000`）。
  - `init()` 扫描总线 `0..=7`、设备 `0..32`；读取 `vendor_id` (`0x00`)，非 `0xFFFF` 时读取 `class_code`/`subclass`/`prog_if` (`0x08`)、`header_type` (`0x0C`)、`bar0` (`0x10`)、`bar5` (`0x24`) 及 `irq_line` (`0x3C`)；若 `header_type & 0x80 != 0` 则继续扫描多功能 `1..8`。
  - 提供 `class_name` 与 `vendor_name`（涵盖 `0x8086` Intel、`0x1234` QEMU、`0x1AF4` RedHat/VirtIO、`0x1B36` QEMU/RedHat、`0x15AD` VMware、`0x80EE` VirtualBox 等）。
- **AHCI SATA 控制器与 DMA 读写（[ahci.rs](../kernel/src/drivers/ahci.rs)）**：
  - 检索 PCI 类码 `class_code == 0x01 && subclass == 0x06 && prog_if == 0x01`（SATA AHCI）设备，读取 `bar5 & !0xF`，写 PCI Command (`0x04`) 置位 `0x06`（Memory Space + Bus Master DMA）。
  - 将 `bar5_phys` 起 `2` 页（`8 KiB`）以 `PRESENT | WRITABLE | WRITE_THROUGH | CACHE_DISABLE` 映射至 `AHCI_MMIO_VIRT (0xFFFF_B000_0000_0000)`。
  - 置位 `HBA_GHC` (`0x04`) bit 31（AHCI Enable），遍历 `HBA_PI` (`0x0C`) 32 个端口位，定位首个满足 `det == 3`、`ipm == 1` 且 `PX_SIG == 0x0000_0101` (`SATA_SIG_ATA`) 的活动 SATA 盘。
  - 执行 `stop_port`（清 `ST`/`FRE` 并等待 `CR`/`FR` 停止），分配 2 个 4 KiB PMM 物理帧：
    - `ctrl_phys`：Offset `0x000` 放 `HbaCmdHeader` (`CLB`)，Offset `0x400` 放接收 FIS (`FB`)，Offset `0x800` 放命令表 + Host-to-Device FIS (`0x27`) + PRDT (`CTBA`)；
    - `dma_phys`：4 KiB 物理 DMA 中转缓冲区（通过 `dma_phys + hhdm_offset()` 读写）。
  - 执行 `start_port` 后下发 `ATA_CMD_IDENTIFY (0xEC)` 解析 LBA48/LBA28 总扇区数与字节交换后的 40 字节型号字符串 `DiskInfo`。
  - `issue_dma_cmd(port_base, ctrl_phys, dma_phys, ata_cmd, lba, sectors, is_write)`（内部 `is_flush = (ata_cmd == ATA_CMD_FLUSH_CACHE_EXT)`）按传输方向设置命令头标志：写数据（`is_write && !is_flush`）时 `flags = 5 | (1 << 6)`（H2D Write），其余为 `flags = 5`；刷盘命令（`is_flush`）设置 `prdtl = 0`。
  - `read_sectors(lba, count, buf)` 以每次最多 `8` 扇区（`4 KiB`）分片下发 `ATA_CMD_READ_DMA_EXT (0x25)`，完成后从 HHDM 拷贝至目标切片（全过程由 `IrqGuard` 保护）。
  - `write_sectors(lba, count, buf)` 以每次最多 `8` 扇区（`4 KiB`）分片将 `buf` 拷贝至 `(state.dma_phys + hhdm)` 并下发 `ATA_CMD_WRITE_DMA_EXT (0x35)`；全部扇区写入完成后追加下发 `ATA_CMD_FLUSH_CACHE_EXT (0xEA)` 强制磁盘控制器将缓存刷入介质。
- **Intel e1000/e1000e NIC DMA 驱动（[e1000.rs](../kernel/src/drivers/e1000.rs)）**：
  - 检索 PCI 厂商与设备号 `vendor_id == 0x8086 && matches!(device_id, 0x100E | 0x10D3 | 0x100F | 0x1004)`，读取 `bar0 & !0xF` 并写 PCI `0x04` 置位 `0x06`（Memory Space + Bus Master DMA）。
  - 将 `bar0 & !0xFFF` 起 `E1000_MMIO_PAGES = 32` 页（`128 KiB`）以非缓存属性映射至 `E1000_MMIO_VIRT (0xFFFF_B001_0000_0000)`。
  - 向 `REG_IMC (0x00D8)` 写 `0xFFFF_FFFF` 屏蔽中断，置位 `REG_CTRL (0x0000)` `SLU`（bit 6）并清零 `REG_MTA_BASE (0x5200)` 多播过滤表；优先从 `REG_RAL0`/`REG_RAH0` 读取 MAC 地址（全 `0x00` 或全 `0xFF` 时回退读取 `REG_EERD (0x0014)` EEPROM 0..3 字）。
  - 通过 `pmm::alloc_frame()` 与 `vmm::hhdm_offset()` 分配 18 个物理页帧：`1` 帧 16 项 `RxDesc` 环（`256 B`）、`1` 帧 16 项 `TxDesc` 环（初始 `status = 1`）、`8` 帧 RX 缓冲与 `8` 帧 TX 缓冲（每帧容纳 `2 x 2048 B` 槽位，共 `RING_LEN = 16`）。
  - 配置 `RCTL = (1 << 1) | (1 << 15) | (1 << 26)`（`EN | BAM | SECRC`，2048 B 缓冲）、`TCTL = (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12)` 与 `TIPG = 10 | (8 << 10) | (6 << 20)`；导出 `init()`、`info()`、`send_frame(frame)`（支持 `14..=1514 B`，置位 `EOP | IFCS | RS`）、`poll_recv(buf)` 与原子收发包计数 `stats()`。
- **PS/2 键鼠驱动（[ps2.rs](../kernel/src/drivers/ps2.rs), [keyboard.rs](../kernel/src/drivers/keyboard.rs), [mouse.rs](../kernel/src/drivers/mouse.rs)）**：保持 `ps2::init()` 先屏蔽 IRQ1/IRQ12 发 `0xF6`/`0xF4` 与 `flush()` 再开启 `0x03`，`keyboard` 校验 `(status & 0x21) == 0x01`，`mouse` 校验 `(status & 0x21) == 0x21` 且 `cycle == 0` 校验 `(byte & 0xC8) == 0x08`。

### 5.4 统一文件系统与可读写 FAT32 `/disk/`（`kernel/src/fs/`）

- **GPT 与 FAT32 读写驱动（[fat32.rs](../kernel/src/fs/fat32.rs)）**：
  - 从 `LBA 1` 查找 GPT `"EFI PART"` 签名并匹配 EFI System Partition GUID `28 73 2A C1 1F F8 D2 11 BA 4B 00 A0 C9 3E C9 3B`（回退检查 `LBA 0` FAT32 BPB）。
  - 解析 BPB（要求 `512 B/sector`、`sectors_per_cluster > 0`、`num_fats > 0`、`sectors_per_fat > 0`、`root_cluster >= 2`），记录 `Fat32Volume` 中的 `fat_start_lba`、`data_start_lba`、`num_fats`、`sectors_per_fat`、`root_cluster` 与 `total_clusters`（取 BPB 数据区可容纳簇数与 FAT 表总表项容量之最小值）。
  - `walk_dir` 递归遍历目录（最大深度 `MAX_DIR_DEPTH = 4`、上限 `MAX_FAT_FILES = 256`、`MAX_CLUSTER_HOPS = 8192`、`MAX_READ_BYTES = 4 MiB`），同时支持 `0x0F` LFN UTF-16LE 长文件名与 8.3 短文件名解码，索引路径统一冠以 `disk/` 前缀并排序；读取时若精确大小写未命中则提供 `eq_ignore_ascii_case` 大小写不敏感匹配兜底。
  - **根目录 8.3 写入与删除**：
    - `encode_short_name(name)` 校验 ASCII 字符集（字母/数字/`_`/`-`）、8.3 长度限制与单段大小写一致性并生成 `nt_flags`；
    - `set_fat_entry` 保留高 4 位并将簇链值同步更新至全部 `num_fats` 份 FAT 表；
    - `alloc_chain` 扫描空闲簇（表项值为 `0`）并依次写入链接及末尾 `FAT_EOC (0x0FFF_FFFF)`（写入失败时回滚已分配簇）；`free_chain` 遍历旧簇链逐一清零；
    - `write_root_file(vol, name, data)` 通过 `scan_root_dir` 查找既有条目或首个 `0x00`/`0xE5` 空目录槽（若根目录当前簇已满则分配并清零新簇链至目录末尾），写入新数据簇链后更新 32 字节短目录项（属性 `0x20`、`nt_flags`、首簇高低 16 位及文件长度），随后释放旧簇链并执行 `refresh_index`；
    - `delete_root_file(vol, name)` 校验目标非目录后将 32 字节目录项首字节写入 `0xE5` 释放、调用 `free_chain` 回收簇链并刷新索引。
- **RAMFS + `/disk/` 透明整合、子目录保护与 Kiosk 只读锁（[mod.rs](../kernel/src/fs/mod.rs)）**：
  - `mount_fat32_disk()` 扫描并缓存 `Fat32Volume` 到 `DISKFS`；`list_disk()` 返回全部 `disk/<path>` 文件条目；开机预置目录包含 `home/wmos`、`home/wmos/Desktop`、`home/wmos/Documents`、`home/wmos/Downloads`、`Applications`、`.Trash`、`tmp`、`etc`、`bin` 及 `readme.txt`、`motd.txt`、`notes.txt`。
  - 新增可视化文件操作底层原语：`remove_tree(path)` 支持递归清理目录及 `.app` 捆绑包；`move_to_trash(path)` 将文件移动至 `.Trash/<basename>`（记录源路径至 `.Trash/<basename>.orig` 并打印 `[wmos] trash move <src> -> <dst>`）；`restore_from_trash(base)` 读取 `.orig` 还原原路径并打印 `[wmos] trash restore <base>`；`empty_trash()` 清空废纸篓并返回清除数量（`[wmos] trash empty count=<n>`）；`list_trash()` 供 Finder 废纸篓视图与 `trash list` 列出条目。
  - `read` / `read_to_string` 识别 `disk/` 前缀后自动经 `fat32::read_file` + `ahci::read_sectors` 读取真实扇区数据。
  - `split_disk_root(path)` 严格限定仅根目录 `/disk/<8.3>` 文件可写可删；对 `"disk"` 本身或含子目录 `/` 的路径（如 `/disk/boot/`、`/disk/EFI/` 引导文件）统一拒绝并返回 `Err("Protected disk subdirectory (root /disk/<8.3> only)")`。
  - **Kiosk 只读锁**：维护原子标志 `DISK_READONLY: AtomicBool` 与 `set_disk_readonly(ro)` / `is_disk_readonly()`；当处于只读状态时，`write`、`append`、`touch` 与 `remove` 对 `/disk/` 的任何写入/删除请求均立即打印 `[wmos] fs write blocked (ro)` 并返回 `Err("Read-only kiosk mode")`。
  - **RAMFS 毫秒级快照钩子**：提供 `export_ramfs_snapshot() -> BTreeMap<String, Vec<u8>>` 与 `restore_ramfs_snapshot(snap)`，供 AI 沙箱引擎通过 `IrqGuard` 无竞态捕获和回滚内存文件树。
  - 正常读写状态下，根目录 `/disk/<8.3>` 持久化成功后分别输出 `[wmos] fs disk write <norm> ok (<B> B)` 与 `[wmos] fs disk rm <norm> ok`。

### 5.5 RTOS 任务优先级调度与软件看门狗（[kernel/src/task/mod.rs](../kernel/src/task/mod.rs)）

- **优先级模型与汇编上下文切换**：
  - 定义 `TaskPriority::{Critical, Normal, Idle}`，维护 `3` 个内核任务：`id=0 "desktop-ui"`（`Critical`，主事件循环）、`id=1 "sys-monitor"`（`Normal`）、`id=2 "idle-worker"`（`Idle`）；后两者分别在堆上分配 `TASK_STACK_SIZE = 16 * 1024` 字节对齐栈，并在栈顶预埋 `task_trampoline` 返回地址与初始 `r12 = entry` 指针。
  - `global_asm!` 中的 `switch_context(old_rsp: *mut u64, new_rsp: u64)` 按 System V AMD64 ABI 保存/恢复被调用者保存寄存器（`rbp`, `rbx`, `r12`, `r13`, `r14`, `r15`），更新 `old_rsp` 并切至 `new_rsp` 后 `ret` 恢复执行流。
  - **软件看门狗（Watchdog）**：提供 `WdtStats { kicks, last_tick, healthy }`、`wdt_kick()` 与 `wdt_stats()`；当 `kicks > 0 && pit::ticks().wrapping_sub(last_tick) < 500`（5 秒内有过喂狗）时判定 `healthy = true`。`kmain` 在 `sti()` 前及主循环每次 UI tick（`>= 20` PIT ticks）调用 `task::wdt_kick()`，并可通过 `ps`、`wdt`、`System Info` 与 Kiosk 底部状态栏监控。

### 5.6 网络协议栈：ARP / DHCP / ICMP / UDP / TCP / HTTP / MQTT / Modbus-TCP（[kernel/src/net/mod.rs](../kernel/src/net/mod.rs) & [tcp.rs](../kernel/src/net/tcp.rs)）

- **IPv4 基础、DHCPv4 与 UDP 交换（[net/mod.rs](../kernel/src/net/mod.rs)）**：
  - 默认 `NetConfig` 为 `10.0.2.15/24`、网关 `10.0.2.2`；`set_config(ip, netmask, gateway)` 动态更新配置并清空 `ARP_CACHE_SIZE = 16` 缓存；`poll()` 每轮排空最多 `16` 个以太网帧并自动响应入站 ARP/ICMP Echo。
  - `dhcp_acquire()` 经 UDP `68 -> 67` 广播（`0.0.0.0 -> 255.255.255.255`，`DHCP_XID = 0x574D_5635`，BOOTP Cookie `[99, 130, 83, 99]`）发送 `DHCPDISCOVER`（Option 53=`1`、Option 55=`[1, 3, 6]`），在 `200` PIT ticks 内接收 `DHCPOFFER`（解析 `yiaddr` 及 Option `1`/`3`/`54`），再发送 `DHCPREQUEST` 并等待 `DHCPACK`（Option 53=`5`）后自动应用 `set_config`；支持通配接收发往端口 `68` 的 UDP 广播/单播响应。
  - `ping(target_ip, seq)` 构造 `ICMP_ECHO_ID = 0x574D` 请求并返回 RTT（毫秒）；`send_udp` 与 `udp_exchange(dst_ip, dst_port, payload, timeout_ticks)` 支持单向发送以及基于 `40000..=49999` 临时端口的请求-应答交换。
- **同步 TCP 状态机、HTTP/1.0、MQTT 3.1.1 与 Modbus/TCP（[net/tcp.rs](../kernel/src/net/tcp.rs)）**：
  - `TcpStream` 基于 `pseudo_header_checksum` 与 `send_ipv4_packet` 实现 `connect()`（`SYN` -> `SYN|ACK` -> `ACK`）、`send_all()`（`PSH|ACK` 分片与 `ACK` 确认）、`recv_until_close()` / `recv_some()` 与 `close()`（`FIN|ACK`），在等待报文期间转发非 TCP 帧至 `handle_non_tcp_frame` 以保持 ARP/ICMP 响应。
  - `http_get(dst_ip, port, path)` 与 `http_get_body(dst_ip, port, path)` 均发送 `HTTP/1.0 GET`（`Connection: close`），`MAX_HTTP_BYTES = 128 * 1024`（`128 KiB`，支持拉取 OTA ELF64 二进制载荷）；其中 `http_get_body` 额外校验 `HTTP/1.x 200` 状态行并返回原始 `Vec<u8>` 正文。
  - `mqtt_publish(broker_ip, port, topic, payload)` 构造 MQTT 3.1.1 `CONNECT`（`0x10`、协议级别 `4`、Clean Session `0x02`、保活 `60`、`clientId = "wmos-v6"`），校验 `CONNACK`（`0x20` 返回码 `0x00`），随后发送 QoS-0 `PUBLISH`（`0x30` + varint 剩余长度）及 `DISCONNECT`（`0xE0 0x00`）。
  - **工业 Modbus/TCP 客户端**：使用 `MODBUS_TX_ID` 自增 16 位事务号、MBAP Protocol ID `0x0000` 与 6 字节 PDU 长度封装标准帧：`modbus_read_holding(dst_ip, port, unit, start_addr, count)` 支持 `1..=32` 路功能码 `0x03`（读保持寄存器）并校验事务号/功能码/字节数后返回 `Vec<u16>`；`modbus_write_single(dst_ip, port, unit, reg_addr, value)` 发送功能码 `0x06`（写单保持寄存器）并严格校验 12 字节回显。
- **嵌入式 HTTP/1.1 `:8080` 按需服务（[net/httpd.rs](../kernel/src/net/httpd.rs)）**：
  - `httpd::init()` 将原子开关 `ENABLED` 设为 `false`，开机不占用 `:8080`（个人桌面待机）；用户通过 `httpd start` 或 `System Settings` 调用 `set_enabled(true)` 后，`net::poll()` 收到 IPv4 `proto == 6 && dst_port == HTTP_PORT (8080)` 方分发至 `httpd::on_tcp_packet`。
  - 维护 `MAX_CONNS = 8` 并发连接表与原子计数器 `REQUEST_COUNT`，提取请求后先释放 `HTTPD` `IrqGuard` 再调用 `sandbox::handle_agent_json`，避免与 Ring-3 `exec` 死锁；提供 `GET /`、`/api/status`、`/api/files`、`/api/audit` 与 `POST /api/agent`。

### 5.7 Ring-3 ELF64 加载器与用户态示例（[kernel/src/user/elf.rs](../kernel/src/user/elf.rs) & [user/hello.S](../user/hello.S)）

- **ELF64 校验与隔离加载（`elf.rs`）**：
  - `run_elf_sandboxed(bytes, policy: SandboxPolicy)` 与 `run_elf(bytes)`（默认 `SandboxPolicy::default_unrestricted()`）校验 `ELF64 LSB`、`e_type == 2` (`ET_EXEC`)、`e_machine == 62` (`EM_X86_64`) 与入口地址 `< USER_ADDR_CEIL (0x0000_7000_0000_0000)`。
  - 遍历所有 `PT_LOAD` 程序头，校验 `p_memsz >= p_filesz` 与边界不越界，调用 `UserAddressSpace::ensure_user_page` 分配并清零物理帧后通过 HHDM 拷贝 `p_filesz` 字节；随后映射 `USER_STACK_PAGES = 4` 页（`16 KiB`）可写用户栈于 `0x0000_7FFF_F000_0000..0x0000_7FFF_F000_4000`（`USER_RSP_INIT = 0x0000_7FFF_F000_3FF0`）。
  - 同步调用 `syscall::enter_user_mode_with_policy`，执行或被配额中止结束后释放 `user_space`、打印 `[wmos] user elf exit=<code>` 并返回 `ExecOutput { exit_code, stdout }`。
- **用户态汇编示例（[user/hello.S](../user/hello.S)）**：使用 freestanding x86_64 AT&T 汇编依次发起 `SYS_WRITE (1)`、`SYS_GETPID (20)`、`SYS_UPTIME (96)`、`SYS_WRITE (1)` 与 `SYS_EXIT (60)`，经 `gcc -nostdlib -static -no-pie -Wl,-Ttext=0x400000 -Wl,--build-id=none` 链接为 `dist/hello.elf` 并预装至光盘与 FAT32 磁盘 `/bin/hello.elf`。

### 5.8 SHA-256 密码校验、OTA 引擎、IoT 总线与 Fleet 标牌（`crypto/`, `ota/`, `iot/`）

- **纯 Rust FIPS 180-4 SHA-256（[crypto/sha256.rs](../kernel/src/crypto/sha256.rs)）**：无堆依赖核心状态机 `Sha256::new()` / `update(&[u8])` / `finalize() -> [u8; 32]`，同时导出便捷函数 `digest`、`hex` 与 `self_test()`（核对 `"abc"` 标准摘要 `"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"`，在 `kmain` 打印 `[wmos] sha256 self-test ok`）。
- **自验签 HTTP OTA 引擎（[ota/mod.rs](../kernel/src/ota/mod.rs)）**：`pull_verified(ip, port, path, dest_name)` 先通过 `tcp::http_get_body` 下载二进制载荷（如 `/ota/app.elf`），再下载 `<path>.sha256` 校验文件提取 64 位小写十六进制预期摘要并与 `crypto::sha256::hex(&payload)` 逐字符比对；校验一致后写入 `/disk/<dest_name>`（若未挂载 FAT32 则自动回退至 RAMFS）并打印 `[wmos] ota verified sha256=<hex> dest=<path> bytes=<n>`，返回 `OtaResult`。
- **IoT 智能家居设备中心（[iot/mod.rs](../kernel/src/iot/mod.rs)）**：`DeviceKind::{WifiHttp, WifiMqtt, WifiUdp, UartMcu}` 注册 `4` 台默认设备（`lamp` -> `10.0.2.2:18080` `/iot/lamp`、`ac` -> `10.0.2.2:11883` `home/ac/power`、`plug` -> `10.0.2.2:18888` `TOGGLE`、`mcu` -> `0x2F8` `LED`），提供 `list()`、`set_endpoint`、`toggle(id)`（打印 `[wmos] iot toggle <id> ok state=<on|off>`）与 `mcu_send(cmd)`（打印 `[wmos] mcu ok <reply>`）。
- **Fleet 数字标牌远程同步（[iot/fleet.rs](../kernel/src/iot/fleet.rs)）**：`FleetSignage { title, body, sync_count, last_sync_secs }` 启动时由 `fleet::init()` 设为默认看板提示；`fleet::sync(ip, port, path)` 通过 `tcp::http_get_body` 获取文本（首行作为 `title`，后续正文作为 `body`），递增 `sync_count` 并更新同步时间戳 `last_sync_secs`，打印 `[wmos] fleet sync ok`。

### 5.9 可插拔 macOS Sequoia 桌面、9 大应用与 Mac/Linux POSIX 终端（`kernel/src/gfx/` & `kernel/src/shell.rs`）

- **4 套主题与纯整数圆角图形（[color.rs](../kernel/src/gfx/color.rs), [fb.rs](../kernel/src/gfx/fb.rs), [ui.rs](../kernel/src/gfx/ui.rs)）**：定义 `Theme::{Dark, Light, Ocean, Amber}` 与全量 `ThemePalette`；`fb.rs` 新增纯整数四分之一圆遮罩算法 `fill_rounded_rect` / `draw_rounded_rect_outline`；`Window::draw_themed` 在 macOS 模式下绘制 7px 圆角阴影/窗口、居中标题及红黄绿交通灯按钮（`Close` / `Minimize` / `Zoom` 最大化切换）。
- **可插拔 UI 外壳与 9 窗口布局（[plugin.rs](../kernel/src/gfx/plugin.rs), [desktop.rs](../kernel/src/gfx/desktop.rs), [apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `UiShellPlugin` trait 统一规范 `work_area`、`draw_background`、`draw_chrome` 与 `hit_test_chrome`，内置 `MacOsPlugin`（24px 顶栏 + 下拉菜单 + `[DT]` 显示桌面按钮 + `[Find]` + 底部居中 `APP_COUNT = 9` 图标悬浮 Dock）、`ClassicPlugin`（36px 底部任务栏 + `CLASSIC_ITEM_COUNT = 13` Start 菜单）、`TerminalPlugin`（全屏 POSIX TTY + 底部快捷切换条）与 `KioskPlugin`（[kiosk.rs](../kernel/src/gfx/kiosk.rs)，`v10.0.0` 全屏看板）。
  - 集成 `WIN_COUNT = 9` 个个人桌面应用：`0 Monitor`、`1 Terminal`、`2 Finder`（`540x360`）、`3 TextEdit`、`4 Calculator`、`5 Paint`（新增 `Save` 与 `SetBG` 导出 BMP 并设为壁纸）、`6 App Store`（`500x360`，新增 `[AutoDT]` 与 `[+DT]`/`[ON DT]` 快捷方式开关）、`7 Settings`（`460x330`，集成 5 项壁纸与 `Fit` 选择器）与 `8 IoT Hub`；支持 `F1` Spotlight 搜索（含 `SpotlightTarget::Wallpaper`）、`F2` 热切 UI、`F3` 热切主题、`F4` 显示桌面。
- **macOS Sequoia 视觉 Finder 与废纸篓交互（[apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `FilesApp` 左侧集成 9 项 `FINDER_SIDEBAR_ITEMS`（`All Root` / `Desktop` / `Home` / `Documents` / `Pictures` / `Downloads` / `Apps` / `Disk` / `Trash`），顶部提供 `<` 返回、面包屑路径栏与 `Open`、`+Dir`、`+New`、`Copy`、`Paste|Empty`、`Ren`、`Trash|Rest`、`Grid|List` 操作按钮；底部内置 Quick Look 实时预览条（选中 `.bmp`/`.ppm` 显示 `40x28` 缩略图与 `[Set BG]` 按钮，其它文件/目录/应用提供 `[+DT]` 固定到桌面）。
  - 点击 `Ren` 进入行内重命名模式（`is_renaming() == true` 时桌面键盘焦点短暂路由至 Finder 处理字符/退格/`Enter` 提交/`Esc` 取消）；双击或在 `/Applications/` 下点击 `Open` 可直接触发 `FilesAction::LaunchPkg` 启动 `.app` 应用，打开 `.lnk` 触发 `FilesAction::OpenShortcut`。
- **Mac & Linux POSIX 兼容终端（[shell.rs](../kernel/src/shell.rs) & [fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - `fs/mod.rs` 维护 `RAMDIRS` 与目录/废纸篓操作，开机预置 `/home/wmos`（`~`）、`Desktop`、`Documents`、`Downloads`、`Pictures`、`Applications`、`.Trash`、`/tmp`、`/etc/{hostname,os-release}`、`/bin`。
  - `shell.rs` 支持 `COMMANDS` 全部 `94` 条指令（含 `;` / `&&`、`|` 管道、`>` / `>>` 重定向、`$VAR`/`$?`/`~`、`alias`、`pbcopy`/`pbpaste`），兼容 Mac（`sw_vers` `10.0.0`/`26M1000`、`open`、`.app` 启动、`defaults`、`spotlight`、`ui`、`brew [--desktop]`、`pkg`、`installer`、`trash`、`wallpaper`、`shortcut`、`desktop`）与 Linux/POSIX 命令集及全部既有 IoT/沙箱命令。

### 5.10 硬件绑定授权、垂直设备模式与 AI Agent 安全沙箱（`license/`, `sandbox/`, `tools/wmos_agent_sdk.py`）

- **离线硬件绑定 SHA-256 授权引擎（[license/mod.rs](../kernel/src/license/mod.rs)）**：
  - `derive_hw_id()` 采集 `cpuid(0)`/`cpuid(1)` 与 e1000 MAC 地址后计算 SHA-256 前 12 位大写十六进制指纹 `hw_id`。
  - `sign_key(hw_id, tier)` 计算 `sha256::hex("WMOS-V7-LIC|<hw_id>|<COM|PRO|ENT>")` 生成 `WMOS-<COM|PRO|ENT>-<12HEX>` 密钥；`activate(key)` 支持大小写不敏感比对并在磁盘可写时持久化至 `/disk/license.key`，开机 `license::init()` 自动加载恢复并打印 `[wmos] license ok hw=<12HEX> tier=<COM|PRO|ENT>`；`self_test()` 校验小写密钥激活与伪造密钥拒绝。
  - `set_mode(mode: ApplianceMode)` 切换 `Desktop`/`Nas`/`Router`/`ThinClient`/`Sandbox` 五种设备人格并打印 `[wmos] appliance mode=<mode>`。
- **AI Agent 安全沙箱与不可变审计日志（[sandbox/mod.rs](../kernel/src/sandbox/mod.rs)）**：
  - 定义 5 项能力位掩码：`CAP_FS_READ = 1 << 0`、`CAP_FS_WRITE = 1 << 1`、`CAP_NET = 1 << 2`、`CAP_EXEC = 1 << 3`、`CAP_SNAP = 1 << 4` 与 `CAP_ALL = 0x1F`，`parse_caps` 支持逗号分隔常量名或十六进制/十进制掩码。
  - 快照管理器支持最多 `MAX_SNAPS = 16` 份 RAMFS 快照（`init()` 默认创建 `"base"`），提供 `snap_create`、`snap_list`、`snap_restore`、`snap_diff`（支持 `"live"` 实时差异对比）与 `snap_remove`（禁止删除 `"base"`）。
  - 环形审计缓冲区记录最多 `MAX_AUDIT = 64` 条 `AuditEntry { seq, uptime_secs, caps, op, allowed, detail }`；`handle_agent_json(caps, body)` 调度 `status`、`fs_list`、`fs_read`、`fs_write`、`fs_rm`、`snap_create`、`snap_list`、`snap_restore`、`exec`（经 `run_elf_sandboxed` 施加 `SandboxPolicy`）与 `audit`，并输出 `[wmos] agent allow <op>` 或 `[wmos] agent deny <op>`。
- **Python 3 标准库 Agent SDK（[tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py)）**：
  - 零第三方依赖提供 `WmosSandboxClient`（`status`、`files`、`fs_list`/`fs_read`/`fs_write`/`fs_rm`、`snap_create`/`snap_list`/`snap_restore`、`exec(program, max_syscalls)`、`audit`、`with_caps` 与异常自动回滚上下文管理器 `rollback_guard`）及 `--url`/`--smoke-test` 端到端冒烟验证入口。

### 5.11 可视化软件商店与 macOS `.app` 包管理系统（`kernel/src/pkg/mod.rs` & `AppStoreApp`）

- **内置软件目录与 `.app` 捆绑包结构**：
  - `CATALOG` 预置 `6` 款开箱即用软件包：`hello-cli`（`HelloApp.app`，映射 `/bin/hello.elf` Ring-3 ELF64 示例）、`sysbench`（`SysBench.app`，内核 PMM/Heap/Scheduler 基准测试）、`worldclock`（`WorldClock.app`，CMOS RTC 时区对照输出）、`marknote`（`MarkNote.app`，Markdown 笔记本向导）、`devtools`（`DevTools.app`，POSIX 工具自检）与 `homedash`（`HomeDash.app`，IoT 设备汇总视图）。
  - 安装 `pkg::install(id)`（或经 `install_from_file` / `install_from_http`）后，系统自动在 `/Applications/<BundleName>/` 生成标准 `Info.plist` 元数据与入口标记，并将当前已安装集合（如 `hello-cli|sysbench|worldclock`）写入 `/disk/apps.cfg`。
  - 下次冷启动 `kmain` 调用 `pkg::init()` 自动解析 `/disk/apps.cfg` 重建 `/Applications/<Name>.app/Info.plist` 并输出 `[wmos] pkg ok catalog=6 installed=<n>`。
- **图形商店与命令行双入口**：
  - 桌面 `AppStoreApp`（`apps.rs`）提供 `Discover`（浏览 6 款软件、`[GET]` 安装、`[OPEN]` 启动、`[DEL]` 卸载）与 `Installed` 标签页及底部实时运行输出栏；
  - 终端支持 `brew` / `pkg`（`list`/`search`/`install`/`install-url`/`remove`/`uninstall`/`info`/`run`/`launch`）、`installer -pkg <file>` 与 `open <Name>.app` 直接启动。

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 6. 构建、多格式镜像与云端 QEMU 校验体系

- **CI 与自动发布工作流（[.github/workflows/build.yml](../.github/workflows/build.yml)）**：
  - 触发器涵盖 `push`（`branches: ["**"]` 与 `tags: ["v*"]`）、`pull_request` 及 `workflow_dispatch`，作业 `build-and-verify` 运行于 `ubuntu-latest` 并声明 `permissions: contents: write`。
  - 在编译内核、打包镜像前增加 `python3 --version` 与 `python3 -m py_compile tools/wmos_agent_sdk.py` 检查，完整通过 `./scripts/verify-qemu.sh` 后上传 `wmos-images` 与 `wmos-ci-logs-and-preview`（含 `qemu-bios.log`、`qemu-uefi.log`、`boot-preview.png`、`kiosk-preview.png`）；当触发源为 `v*` 标签（`startsWith(github.ref, 'refs/tags/v')`）时，自动执行 `Publish GitHub Release`（`softprops/action-gh-release@v2`，启用 `generate_release_notes: true` 与 `fail_on_unmatched_files: true`），向 `WMOS ${{ github.ref_name }}` 发布全部 `8` 项 Release 资产。
- **镜像打包（[scripts/build-images.sh](../scripts/build-images.sh)）**：先将 `user/hello.S` 静态汇编链接为 `dist/hello.elf` 并拷贝至 `iso_root/bin/hello.elf` 与 `::/bin/hello.elf`，随后生成 Hybrid BIOS+UEFI `dist/wmos.iso`、64 MiB GPT（`ef02` 分区 1 `2048:4095` + `ef00` FAT32 分区 2 `4096:+60M`）`dist/wmos.img`、`wmos.qcow2`、`wmos.vmdk`、`wmos.vhd` 与 `SHA256SUMS.txt`。
- **QEMU 双模式、Mock Hub、授权/沙箱交互与 `hostfwd` Python SDK 闭环（[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - **`[1/3]` Legacy BIOS**：`dist/wmos.iso` 校验全部 `28` 项基础启动/初始化标记（包含 `[wmos] pkg ok`、`[wmos] wallpaper ok`、`[wmos] shortcuts ok`、`[wmos] httpd standby (personal mode)` 与 `[wmos] ui plugin=macos`）且无 `PANIC`/`EXCEPTION`。
  - **`[2/3]` UEFI (OVMF) Boot #1 + Mock Hub + POSIX/macOS Shell + Pluggable UI + Wallpaper/Shortcuts/Finder/AppStore + Kiosk**：保留全部网络/IoT/Modbus/OTA/Fleet/FAT32/License/Sandbox 验证，检验 `uname -a`、`sw_vers`、`pwd`、`mkdir -p /tmp/work`、`echo hello-posix > greet.txt`、`cat greet.txt | grep posix | wc -l`、`cp`、`neofetch`、`ui list`、`ui use classic|terminal|macos`、`defaults write theme light|dark`、`brew search`、`brew install sysbench`、`brew install worldclock --desktop`、`brew install hello-cli`、`pkg run ...`、`brew list`、`wallpaper list`、`wallpaper set aurora|sequoia`、`shortcut add sysbench`、`shortcut list`、`desktop icons`、`trash put|list|restore demo.txt`、`open finder|store|calc|settings|iot` 并导出 `dist/boot-preview.png`（macOS 桌面截图），再执行 `kiosk` 只读与标牌验证导出 `dist/kiosk-preview.png`。
  - **`[3/3]` UEFI (OVMF) Boot #2 冷重启持久化 + `/disk/{apps,wall,desk}.cfg` 恢复 + 按需 `httpd start` + `hostfwd` + Python SDK 冒烟**：验证冷重启自动恢复 `[wmos] pkg ok catalog=6 installed=3`、`[wmos] wallpaper ok source=home/wmos/Pictures/sequoia.bmp`、`[wmos] shortcuts ok built_in=4 user=2` 与默认 `[wmos] httpd standby (personal mode)`，通过串口/键盘注入 `cat /disk/persist.txt` 与 `httpd start`（确认 `[wmos] httpd started port=8080`），随后执行 `python3 tools/wmos_agent_sdk.py --url http://127.0.0.1:18080 --smoke-test` 联调实机 `:8080` 端点并清理临时磁盘。

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 7. 已知边界与后续演进路线

### 当前已知边界（`v10.0.0`）

- **HTTP API 与传输安全边界**：嵌入式 `httpd`（端口 `8080`）提供明文 `HTTP/1.1`（`MAX_CONNS = 8`，请求缓冲上限 `8192 B`）与静态能力头鉴权，尚未内置 TLS 或非对称令牌；物联网主动出站客户端仍保持同步单连接停等状态机且 COM2 采用 PIT 轮询。
- **沙箱隔离与快照介质边界**：`snap_*` 快照针对 RAMFS 内存文件树（最多 `16` 份，审计日志最多 `64` 条），不自动快照物理 FAT32 `/disk/` 扇区；Ring-3 系统调用继续保持同步执行与 `4` 个基础调用（`SYS_WRITE`/`SYS_GETPID`/`SYS_UPTIME`/`SYS_EXIT`），`SandboxPolicy` 目前限定总系统调用配额与写权限。
- **硬件授权与调度边界**：硬件绑定指纹与授权签名依赖对称 SHA-256（无外部 PKI 公钥验证，适用于离线边缘固件保护）；内核仍运行于 BSP 单核协作式优先级轮转调度（`yield_now()`）与 `4 GiB` PMM 位图范围。

### 后续演进路线

- **第 1 梯队（抢占调度与多核 SMP）**：接入 Local APIC / IOAPIC 与 ACPI MADT 解析，基于既有 `TaskPriority` 开启 AP 多核及硬件定时器抢占式调度，并支持看门狗超时自动恢复与隔离沙箱异步进程池。
- **第 2 梯队（扩展 POSIX ABI 与磁盘 COW 沙箱）**：增加 `read` / `open` / `close` / `socket` / `connect` / `spawn` / `waitpid` 系统调用及基于 FAT32 写时复制（Copy-on-Write）层的持久化沙箱工作区。
- **第 3 梯队（mTLS/Ed25519 签名与多节点编排）**：为 `:8080` 控制面与 OTA 升级引入 Ed25519 非对称签验与轻量 TLS，对接集群化 Fleet 标牌与多 Agent 并发工作台。

### 5.12 图片壁纸引擎、可交互桌面图标与软件快捷方式（`wallpaper.rs`, `shortcuts.rs`, `fb.rs`）

- **纯整数图片壁纸管线（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs) & [fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 内置无浮点 `decode_bmp`（支持未压缩 `24/32-bit` 正反向扫描行 BMP，超限自动整数降采样至 `<= 512x384`）、`decode_ppm`（二进制 `P6`）及 `encode_bmp_24`（支持 `PaintApp` 直接保存创作并一键 `[SetBG]`）。
  - `wallpaper::init()` 在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格渐变山脊/极光 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），读取 `/disk/wall.cfg` 恢复壁纸源与 `WallpaperFit::{Cover, Stretch, Tile}` 缩放模式并输出 `[wmos] wallpaper ok`。
  - `fb::blit_rgb_image` 通过 `u64` 整数居中裁剪、X 查找表与行级预打包仅在 `sy` 变化时执行色彩掩码转换，支持全屏无浮空壁纸绘制与 `40x28` Quick Look 缩略图。
- **桌面图标网格、右键菜单与软件快捷方式（[shortcuts.rs](../kernel/src/gfx/shortcuts.rs) & [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 启动默认挂载 4 个内置系统桌面图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`）；首屏布局保留左侧图标栏，开机即可直观点击或预览壁纸。
  - 安装 `.app` 后可通过 `App Store` 的 `[+DT]`/`[AutoDT]`、`Finder` 预览栏 `[+DT]` 或终端 `brew install <id> --desktop` / `shortcut add <target>` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 持久化；在 `pkg::remove` 卸载软件时自动移除对应桌面快捷方式，防止孤立图标。
  - 桌面交互支持：单击选中、500ms 内双击启动、左键拖拽落入新网格格点、`topmost_open_hit == None` 处右键打开上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理图标、移除快捷方式），以及 `F4` / 顶栏 `[DT]` 一键切换显示桌面。

---

## 8. 文档同步维护规范

本仓库实行**代码与文档强一致**规范（详见 [AGENTS.md](../AGENTS.md)）：凡修改任何源码、链接脚本、引导配置、打包/校验脚本或 CI 工作流，**必须在同一提交中**同步更新 [docs/DESIGN.md](DESIGN.md)、[docs/CHANGELOG.md](CHANGELOG.md)（以及受影响时的 [README.md](../README.md)）。
