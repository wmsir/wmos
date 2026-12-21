# WMOS Linux Chrome MicroVM 技术架构与离线使用指南 / Architecture & Offline User Guide

> **适用组件 / Components**: `kernel/src/arch/vmx_hw.rs`, `kernel/src/arch/microvm_io.rs`, `kernel/src/arch/linux_boot.rs`, `kernel/src/arch/microvm_dev.rs`, `kernel/src/arch/chrome_microvm.rs`, `tools/wmos_chrome_microvm_guest.c`, `tools/wmos_build_linux_chrome_disk.sh`  
> **版本 / Release**: `v62.0.0`（支持双向 `WMIN v2` UTF-8 IME/剪贴板/右键/音频、IEEE CRC32 校验、Linux 6.12 PID 1 实时 `WMFB` 双帧 Chrome 视口渲染与 `iomem=relaxed`）  
> **运行模式 / Mode**: 100% 离线双内核硬件虚拟化（Intel VT-x / AMD-V MicroVM） / 100% Offline Dual-Kernel Hardware Virtualization

---

## 目录 / Table of Contents

1. [双内核 MicroVM 架构原理（对比 WSLg 与 ChromeOS Crostini） / Dual-Kernel MicroVM Architecture](#1-双内核-microvm-架构原理对比-wslg-与-chromeos-crostini--dual-kernel-microvm-architecture)
2. [MicroVM 物理内存布局与设备映射 / Physical Memory Map & Device Layout](#2-microvm-物理内存布局与设备映射--physical-memory-map--device-layout)
3. [共享内存显示与输入协议规范 / Shared-Memory Display & Input Protocol](#3-共享内存显示与输入协议规范--shared-memory-display--input-protocol)
4. [VMware Workstation 嵌套 VT-x / AMD-V 配置 / VMware Workstation Nested VT-x Setup](#4-vmware-workstation-嵌套-vt-x--amd-v-配置--vmware-workstation-nested-vt-x-setup)
5. [实体机 BIOS VT-x / AMD-V (SVM) 开启指南 / Bare-Metal PC BIOS VT-x & SVM Setup](#5-实体机-bios-vt-x--amd-v-svm-开启指南--bare-metal-pc-bios-vt-x--svm-setup)
6. [离线构建 Linux Chrome 磁盘镜像与部署到 `/disk/linux/` 或 `/usb/linux/` / Offline Disk Build & Deployment](#6-离线构建-linux-chrome-磁盘镜像与部署到-disklinux-或-usblinux--offline-disk-build--deployment)
7. [在 WMOS 桌面切换为 Linux Chrome (MicroVM) 模式 / Switching WMOS Chrome to MicroVM Mode](#7-在-wmos-桌面切换为-linux-chrome-microvm-模式--switching-wmos-chrome-to-microvm-mode)
8. [离线自检与故障排查 / Self-Test & Troubleshooting](#8-离线自检与故障排查--self-test--troubleshooting)

---

## 1. 双内核 MicroVM 架构原理（对比 WSLg 与 ChromeOS Crostini） / Dual-Kernel MicroVM Architecture

### 中文说明

为了让裸机启动的 WMOS PC 无需依赖宿主网络或外部云桌面、**100% 离线运行未修改的原生 Linux Google Chrome / Chromium（完整 Blink + V8 + WebAssembly + CJK 字体 + 现代 CSS/JS）**，WMOS 采用**双内核 Type-2 硬件 MicroVM** 架构：

1. **WMOS 主内核（Host Kernel，Ring-0 Type-2 Hypervisor）**：由 `kernel/src/arch/vmx_hw.rs`、`kernel/src/arch/linux_boot.rs`、`kernel/src/arch/microvm_dev.rs` 与 `kernel/src/arch/chrome_microvm.rs` 驱动，利用 Intel VT-x (`VMX` + 4 级 EPT) 或 AMD-V (`SVM` + NPT) 为 Linux Guest 分配隔离物理内存、模拟 `COM1` 串口（`0x3F8`）、VirtIO-Blk/Net MMIO 设备与共享帧缓冲/输入环形缓冲区。
2. **轻量级 Linux Guest 内核 + Chrome 运行时**：从本地硬盘 `/disk/linux/` 或 U 盘 `/usb/linux/` 加载标准 `x86_64` `bzImage` (`vmlinuz`)、`initramfs.cpio.gz`（含 `wmos-chrome-init`）及只读/可读写 `chrome-rootfs.ext4`（含 `Xvfb`、`xdotool`、`font-noto-cjk`、真实 `chromium` / `google-chrome-stable` 与 `/usr/bin/wmos-chrome-guest`）。
3. **零拷贝感共享显存桥接**：`wmos-chrome-guest` 在 Guest 内通过 `Xvfb :99 -fbdir /tmp/wmos-xvfb` 采集 Chromium 像素并计算增量脏矩形（Dirty Rect），写入共享物理页 `0xE000_0000`；WMOS 桌面 Chrome 窗口直接把该共享缓冲合成到窗口画布，并将鼠标/滚轮/键盘/地址栏 URL 事件经 `0xE100_0000` 的 SPSC 环形队列投递给 Guest。

| 方案对比 | Windows WSLg | ChromeOS Crostini | WMOS Linux Chrome MicroVM |
| :--- | :--- | :--- | :--- |
| **隔离层** | Hyper-V 轻量级 VM (`WSL2`) | `crosvm` (KVM MicroVM + Termina) | WMOS 内核自带 VT-x / AMD-V (`vmx_hw.rs`) |
| **Guest 内核** | Microsoft Linux Kernel | ChromiumOS Linux Kernel | 标准 `x86_64` `linux-virt` / Debian `bzImage` |
| **图形桥接** | Weston Wayland + RDP/vGPU | `sommelier` (Wayland + virtio-gpu) | `Xvfb` + 共享物理页 `0xE000_0000` (`WMFB`) |
| **输入注入** | Wayland 协议通道 | virtio-input / Wayland | 无锁 SPSC 环 `0xE100_0000` (`WMIN`) + `xdotool` |
| **离线可用性** | 需安装 Windows + WSL 分发 | 需在线下载 Termina 镜像 | **单份 `/disk/linux/` 镜像完全离线冷启动** |

### English Overview

To run **unmodified Linux Google Chrome / Chromium** (full Blink, V8, WebAssembly, modern CSS/JS, and CJK typography) **100% offline** on a bare-metal WMOS PC, WMOS embeds a **dual-kernel Type-2 hardware MicroVM**:

1. **WMOS Host Kernel (Ring-0 Hypervisor)**: Driven by `kernel/src/arch/vmx_hw.rs`, `kernel/src/arch/linux_boot.rs`, `kernel/src/arch/microvm_dev.rs`, and `kernel/src/arch/chrome_microvm.rs`, it uses Intel VT-x (`VMX` + 4-level EPT) or AMD-V (`SVM`) to isolate Guest Physical Addresses (GPA), emulate COM1 UART (`0x3F8`), expose VirtIO-Blk/Net MMIO, and share two physical memory windows with the Linux guest.
2. **Linux Guest Kernel & Chrome Userspace**: Loads `vmlinuz` (`x86_64` `bzImage`), `initramfs.cpio.gz` (`wmos-chrome-init`), and `chrome-rootfs.ext4` (`Xvfb`, `xdotool`, `Noto CJK`, real `chromium` or `google-chrome-stable`, and `/usr/bin/wmos-chrome-guest`) straight from `/disk/linux/` or `/usb/linux/`.
3. **Shared-Memory Framebuffer & SPSC Input Bridge**: Inside the Linux MicroVM, `wmos-chrome-guest` launches `Xvfb :99 -fbdir /tmp/wmos-xvfb` + Chrome, parses XWD frame updates in pure integer C99, computes bounding dirty rectangles into `0xE000_0000` (`WMFB`), and drains host mouse/keyboard/URL navigation events from the 64-entry SPSC ring at `0xE100_0000` (`WMIN`).

---

## 2. MicroVM 物理内存布局与设备映射 / Physical Memory Map & Device Layout

| Guest 物理地址 (GPA) | 大小 / Size | 用途 / Component | 说明 / Details |
| :--- | :--- | :--- | :--- |
| `0x0000_6100` (`0x6100`) | `104 B` | 64 位 Guest TSS | GDT 选择子 `0x18` 对应的最小任务状态段（`GUEST_TSS_GPA`） |
| `0x0000_7000` (`0x7000`) | `4 KiB` | Linux `boot_params` | x86_64 Linux 零页启动参数（e820 内存图、命令行指针、initrd 基址/长度） |
| `0x0100_0000` (`16 MiB`) | 可变 / Variable | Linux `bzImage` (`vmlinuz`) | 优先按 `pref_address` 零重定位加载（不足时回落 `0x0020_0000` / `0x0010_0000`） |
| `0xD000_0000` | `4 KiB` | **VirtIO-Blk MMIO** | 挂载离线磁盘镜像 `chrome-rootfs.ext4` 为 Guest `/dev/vda` |
| `0xD000_1000` | `4 KiB` | **VirtIO-Net MMIO** | Guest 网络设备（支持离线回环及可选 WMOS 主机 NAT 桥接） |
| `0xE000_0000` | `64 B + W*H*4` | **Shared Framebuffer (`WMFB`)** | PMM 零拷贝外部帧映射：`SharedFbHeader` (64 字节) + BGRA (`0x00RRGGBB`) 像素 |
| `0xE100_0000` | `4 KiB` | **Shared Input Ring (`WMIN`)** | PMM 零拷贝外部帧映射：`SharedInputRing`（SPSC 环 + URL 邮箱） |
| `0xFEE0_0000` | `4 KiB` | **Virtual LAPIC MMIO** | `microvm_io::VirtualLapic` 寄存器仿真窗口 |

**标准内核启动命令行 / Standard Kernel Command Line**:

```text
console=ttyS0,115200 root=/dev/vda rw quiet iomem=relaxed wmos_fb=0xe0000000 wmos_in=0xe1000000
```

---

## 3. 共享内存显示与输入协议规范 / Shared-Memory Display & Input Protocol

### 3.1 `SharedFbHeader` (`0xE000_0000`, 64 bytes)

所有多字节整数字段均采用小端序（Little-Endian `uint32_t`）：

| Offset | Field | Value / Semantics |
| :--- | :--- | :--- |
| `0x00` | `magic` | `0x574D4642` (`"WMFB"`) |
| `0x04` | `version` | `1` |
| `0x08` | `width` | 画面宽度（默认 `1024`） / Framebuffer width in pixels |
| `0x0C` | `height` | 画面高度（默认 `768`） / Framebuffer height in pixels |
| `0x10` | `stride` | 每行像素数（`width`，与 Guest C99 `SharedFbHeader` 严格一致） / Scanline stride in pixels |
| `0x14` | `frame_seq` | 单调递增帧序号（每次脏矩形更新后 `+1`） / Monotonic sequence counter |
| `0x18` | `dirty_x` | 本帧脏矩形左上角 X / Dirty bounding box X |
| `0x1C` | `dirty_y` | 本帧脏矩形左上角 Y / Dirty bounding box Y |
| `0x20` | `dirty_w` | 本帧脏矩形宽度 / Dirty bounding box width |
| `0x24` | `dirty_h` | 本帧脏矩形高度 / Dirty bounding box height |
| `0x28` | `chrome_state` | `0=booting`, `1=ready`, `2=navigating`, `3=crashed` |
| `0x2C..0x3C` | `reserved[5]` | `reserved[0]` 存放帧像素 IEEE 802.3 CRC32 校验值（其余保留置 `0`） / `reserved[0]` holds IEEE CRC32 |
| `0x40..` | `pixels[]` | `width * height` 个 `uint32_t` BGRA (`0x00RRGGBB`) 像素 |

### 3.2 `SharedInputRing` (`0xE100_0000`, exact `4096` bytes `WMIN v2`)

- **Header (32 bytes)**: `magic = 0x574D494E` (`"WMIN"`), `version = 2`（向后兼容 `v1`）, `head`（Host 写入单调索引）, `tail`（Guest 读取单调索引）, `reserved[4]`.
- **Events (`events[64]`, 64 × 16 bytes)**: 每条 `SharedInputEvent` 包含 `{ uint32_t type, uint32_t a, uint32_t b, uint32_t c }`：

| `type` | Name | `a` | `b` | `c` | Guest 行为 / Guest Action |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `1` | `MouseMove` | `x` | `y` | `0` | `xdotool mousemove --sync x y` |
| `2` | `MouseDown` | `btn` (`1..3`) | `x` | `y` | `xdotool mousemove --sync x y mousedown btn` |
| `3` | `MouseUp` | `btn` (`1..3`) | `x` | `y` | `xdotool mousemove --sync x y mouseup btn` |
| `4` | `MouseWheel` | `delta` (`int32_t`) | `x` | `y` | `delta >= 0` 发送滚轮上 (`click 4`)，否则下 (`click 5`) |
| `5` | `KeyChar` | ASCII `ch` | `0` | `0` | 注入可打印字符 / Return / Tab / BackSpace |
| `6` | `KeySpecial` | `code` | `0` | `0` | 功能键（方向键、F1–F6、Home/End、Ctrl+键） |
| `7` | `NavigateUrl` | `len` (`1..255`) | `0` | `0` | 从 `url_mailbox[0..len]` 读取 URL，`Ctrl+L` 输入并回车 |
| `8` | `ImeUtf8` | `len` | `0` | `0` | 从 `ime_mailbox` 读取 UTF-8 文本注入 Guest |
| `9` | `ClipboardSync` | `dir` | `len` | `0` | 双向同步 `clipboard_host` / `clipboard_guest`（`xclip` 或 PID 1 ACK） |
| `10` | `MouseRight` | `x` | `y` | `0` | 右键菜单点击（`xdotool click 3`） |
| `11` | `AudioCtl` | `cmd` | `val` | `0` | Guest 音频静音/音量控制 |

- **Mailboxes**: 包含 `url_mailbox[256]` 与 `v2` 新增的 `clipboard_host`、`clipboard_guest` 与 `ime_mailbox` 双向邮箱缓冲区，整体精确占满 `4096` 字节物理页。

---

## 4. VMware Workstation 嵌套 VT-x / AMD-V 配置 / VMware Workstation Nested VT-x Setup

在 VMware Workstation / VMware Fusion 中运行 WMOS 并启动 Linux Chrome MicroVM 时，必须开启嵌套硬件虚拟化：

1. 关闭 WMOS 虚拟机（Power Off，不能处于挂起状态）。
2. 打开虚拟机设置 **VM Settings -> Hardware -> Processors**。
3. 勾选 **Virtualize Intel VT-x/EPT or AMD-V/RVI**（中文界面：**虚拟化 Intel VT-x/EPT 或 AMD-V/RVI**）。
4. 建议分配 **至少 2 vCPU** 与 **2048 MiB 以上内存**（1 GiB 给 WMOS，512 MiB–1024 MiB 给 Linux Chrome MicroVM）。
5. 可选：在虚拟机 `.vmx` 配置文件中确认包含：
   ```ini
   vhv.enable = "TRUE"
   ```
6. 启动 WMOS 后，串口或内核启动日志应显示 `intel-vmx` 或 `amd-svm` 就绪，而非 `software-fallback`。

---

## 5. 实体机 BIOS VT-x / AMD-V (SVM) 开启指南 / Bare-Metal PC BIOS VT-x & SVM Setup

在真实物理 PC 上裸机运行 WMOS 时，请在 UEFI/BIOS 中开启硬件虚拟化：

- **Intel 平台（Core / Xeon）**：
  - 进入 BIOS (`F2` / `Del` / `F10`) -> **Advanced / CPU Configuration**。
  - 开启 **Intel Virtualization Technology (VT-x)**（部分主板称为 `VMX`）。
  - 如存在 **Intel VT-d** 或 **EPT** 选项，建议一并开启；确保 `IA32_FEATURE_CONTROL` 未锁定为禁用状态。
- **AMD 平台（Ryzen / EPYC）**：
  - 进入 BIOS -> **Advanced -> CPU Configuration**。
  - 开启 **SVM Mode**（Secure Virtual Machine / AMD-V）。
- **通用注意事项**：
  - 若从 Windows 双系统重启进入 WMOS，建议关闭 Windows 快速启动；如需写入 `/disk/linux/`，请使用可写 FAT32/EXT 分区或外接 USB FAT32 分区（`/usb/linux/`）。

---

## 6. 离线构建 Linux Chrome 磁盘镜像与部署到 `/disk/linux/` 或 `/usb/linux/` / Offline Disk Build & Deployment

在任意联网的 Linux 主机（Ubuntu / Debian / Alpine，含 `gcc`、`e2fsprogs`、`curl`、`tar`、`gzip`、`cpio`）上执行构建脚本，生成**可 100% 离线携带**的三件套镜像：

### 6.1 方案 A：Alpine + Chromium 轻量离线镜像（约 260 MB，推荐）

```bash
bash tools/wmos_build_linux_chrome_disk.sh --mode alpine-chromium --out-dir dist/wmos-linux-chrome
```

### 6.2 方案 B：Debian Bookworm + 官方 `google-chrome-stable`（约 380 MB）

```bash
sudo bash tools/wmos_build_linux_chrome_disk.sh --mode debian-chrome --out-dir dist/wmos-linux-chrome
```

### 6.3 仅演练与构建最小验证 initramfs / Dry-Run & Mini-Initramfs Verification

```bash
# 仅检查脚本语法、宿主机工具、内存布局与目标路径（不下载大文件）
bash tools/wmos_build_linux_chrome_disk.sh --mode dry-run

# 编译 wmos-chrome-guest 并生成最小验证 initramfs.cpio.gz
bash tools/wmos_build_linux_chrome_disk.sh --build-mini-initramfs /tmp/wmos-mini-initramfs
```

### 6.4 复制到 WMOS 离线存储路径 / Copy to WMOS Storage

将 `dist/wmos-linux-chrome/` 下的 3 个产物文件复制到 WMOS 本地硬盘或启动 U 盘：

- **本地硬盘目录**：
  - `/disk/linux/vmlinuz`
  - `/disk/linux/initramfs.cpio.gz`
  - `/disk/linux/chrome-rootfs.ext4`
- **或外接 U 盘目录**：
  - `/usb/linux/vmlinuz`
  - `/usb/linux/initramfs.cpio.gz`
  - `/usb/linux/chrome-rootfs.ext4`

部署完成后，WMOS 在**完全断网的实体机或离线 VMware 环境**中即可直接冷启动 Linux Chrome MicroVM。

---

## 7. 在 WMOS 桌面切换为 Linux Chrome (MicroVM) 模式 / Switching WMOS Chrome to MicroVM Mode

1. 确保硬件虚拟化已就绪（VMware 开启嵌套 VT-x/AMD-V，或实体机 BIOS 开启 VT-x/SVM），且 `/disk/linux/` 或 `/usb/linux/` 中已存放 `vmlinuz`、`initramfs.cpio.gz` 与 `chrome-rootfs.ext4`。
2. 在 WMOS 桌面 Dock 栏点击打开 **Chrome** 浏览器窗口。
3. 在浏览器顶栏菜单或版本切换入口选择 **Linux Chrome (MicroVM)** 模式（或在地址栏/WMOS Shell 启动 MicroVM 后端）。
4. MicroVM 启动期间，`SharedFbHeader.chrome_state` 为 `0` (`booting`)；约 2–5 秒后 Linux `wmos-chrome-init` 挂载 `/dev/vda` 并拉起 `Xvfb :99` + `chromium`/`google-chrome-stable`，状态切换为 `1` (`ready`)。
5. 此后你在 WMOS Chrome 地址栏输入 URL、滚动页面、点击网页表单或输入文字，都会通过 `0xE100_0000` (`WMIN`) 实时转发给真正的 Linux Chrome，画面经 `0xE000_0000` (`WMFB`) 增量同步回 WMOS 桌面窗口。

---

## 8. 离线自检与故障排查 / Self-Test & Troubleshooting

### 8.1 编译并运行 Guest 守护进程自检（支持 Windows & Linux）

```bash
gcc -std=c99 -O2 -Wall -Wextra -Werror tools/wmos_chrome_microvm_guest.c -o /tmp/wmos_chrome_guest_test
/tmp/wmos_chrome_guest_test --self-test
```

预期输出 / Expected output：

```text
WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB in_ver=2 seq=2 crc32=0x72ba73f3 events=11 url=https://qq.com/
```

### 8.2 常见问题排查 / Troubleshooting

| 现象 / Symptom | 原因 / Cause | 解决方法 / Resolution |
| :--- | :--- | :--- |
| 启动提示 `VirtBackend::SoftwareFallback` | VMware 未勾选嵌套 VT-x 或 BIOS 未开启 VT-x/SVM | 按第 4、5 节启用硬件虚拟化后冷重启 |
| `chrome_state` 长期停留在 `0 (booting)` | `/disk/linux/vmlinuz` 或 `chrome-rootfs.ext4` 缺失/损坏 | 核对 `dist/wmos-linux-chrome/SHA256SUMS` 并重新拷贝 3 个文件 |
| 网页中文显示为方框（豆腐块） | rootfs 缺少 CJK 字体 | 使用 `wmos_build_linux_chrome_disk.sh` 默认构建（已内置 `font-noto-cjk`） |
| 鼠标点击坐标偏移 | MicroVM 启动 `--width/--height` 与 WMOS 窗口画布不一致 | 保持 `wmos-chrome-guest --width 1024 --height 768` 与宿主窗口尺寸一致 |
