# WMOS 双语用户手册、开发者指南与商业 SLA 手册 / WMOS Bilingual End-User Manual, Developer Onboarding Guide & Commercial SLA Handbook

> **适用版本 / Target Release**: WMOS `v46.0.0` (Commercial 2.0 + Universal Consumer OS 1.0, `x86_64` & `aarch64`)
> **配套文档 / Companion Docs**: [docs/DESIGN.md](DESIGN.md) | [docs/PC_INSTALL_GUIDE.md](PC_INSTALL_GUIDE.md) | [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md) | [docs/COMMERCIAL_RELEASE_GA.md](COMMERCIAL_RELEASE_GA.md) | [docs/HCL.md](HCL.md) | [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md)
> **集成说明 / Traceability Note**: 文中标注 `(Phase-V Companion Tool / Suite)` 的扩展工具与原生套件组件（如 USB Flasher GUI、`wmos_dap_bridge.py`、`wmos_ui_designer.py` 及 24 应用完整扩展套件）与本仓库内核底座（`kernel/src/installer.rs`、`kernel/src/arch/gdbstub.rs`、`user/sdk/include/wmos_ui.h`、`kernel/src/pkg/mod.rs`）协同交付。

---

## 目录 / Table of Contents

1. [快速安装与部署 / Quick Installation](#1-快速安装与部署--quick-installation)
2. [多形态操作快捷键与 24 款原生应用套件 / Desktop, iPadOS, iOS & Kiosk Shortcuts and 24-App Native Suite](#2-多形态操作快捷键与-24-款原生应用套件--desktop-ipados-ios--kiosk-shortcuts-and-24-app-native-suite)
3. [核心终端命令与关键子系统指南 / Essential Terminal Commands & Core Subsystems](#3-核心终端命令与关键子系统指南--essential-terminal-commands--core-subsystems)
4. [开发者快速上手 / Developer Quickstart](#4-开发者快速上手--developer-quickstart)
5. [OEM 工厂批量产线预置 / OEM Factory Mass-Production Provisioning](#5-oem-工厂批量产线预置--oem-factory-mass-production-provisioning)
6. [商业技术支持、硬件换新与安全补丁 SLA 手册 / Commercial Support, Hardware Replacement & Security Patch SLA Handbook](#6-商业技术支持硬件换新与安全补丁-sla-手册--commercial-support-hardware-replacement--security-patch-sla-handbook)

---

## 1. 快速安装与部署 / Quick Installation

### 1.1 启动 U 盘制作（图形写盘器 GUI 与安全命令行）/ Bootable USB Creation (USB Flasher GUI & Safe CLI)

准备容量不小于 `128 MiB`（推荐 `4 GiB` 至 `64 GiB`）的空 U 盘，并提前备份 U 盘内原有数据。从发布页下载 `wmos.img` 与 `SHA256SUMS.txt`。

Prepare an empty USB flash drive with at least `128 MiB` capacity (`4 GiB` to `64 GiB` recommended) and back up existing data before writing. Download `wmos.img` and `SHA256SUMS.txt` from the release artifacts.

#### 方式 A：WMOS USB Flasher GUI `(Phase-V Companion Tool)` / Option A: WMOS USB Flasher GUI

1. 启动 WMOS USB Flasher GUI，点击 **Select Image / 选择镜像** 并加载本地 `wmos.img`（同目录存在 `SHA256SUMS.txt` 时自动执行 SHA-256 校验）。
2. 在 **Target Drive / 目标 U 盘** 下拉列表中选择可移动 USB 设备（写盘器仅枚举 `BusType=USB` 且非系统启动盘的设备，自动屏蔽主机系统盘）。
3. 核对盘符、厂商名称与容量后点击 **Verify & Flash / 校验并写入**，等待镜像写入与回读校验进度达到 `100%` 后安全弹出。

1. Launch WMOS USB Flasher GUI, click **Select Image**, and select `wmos.img` (SHA-256 verification runs automatically when `SHA256SUMS.txt` sits beside the image).
2. Choose the target removable drive in **Target Drive** (only removable `BusType=USB` non-system drives appear; internal OS disks are excluded).
3. Confirm the drive model and capacity, click **Verify & Flash**, and wait until write and read-back verification reach `100%` before ejecting.

#### 方式 B：Windows 安全 PowerShell 写盘脚本（仓库内置）/ Option B: Built-In Safe PowerShell Script (`tools/wmos_flash_usb.ps1`)

先在普通 PowerShell 中列出可安全写入的 USB 设备编号，再以管理员权限执行写入与回读校验：

List removable USB disk numbers in PowerShell first, then run the write command in an Administrator PowerShell window:

```powershell
# 1. List removable USB disks only (read-only, no admin required)
powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ListOnly

# 2. Flash wmos.img with SHA-256 check, GPT check, YES confirmation, and read-back verify
powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ImagePath .\wmos.img
```

跨平台第三方图形写盘备选：可使用 **balenaEtcher**（直接选择 `wmos.img` 并点击 **Flash!**）或 **Rufus**（弹窗提示写入模式时务必选择 **DD Image mode / DD 镜像模式**）。

Cross-platform graphical alternatives: use **balenaEtcher** (select `wmos.img` and click **Flash!**) or **Rufus** (select **DD Image mode** when prompted).

#### BIOS / UEFI 实机引导前置检查 / BIOS & UEFI Pre-Boot Checklist

| 固件选项 / Firmware Setting | 推荐配置 / Required Setting | 原因 / Rationale |
| :--- | :--- | :--- |
| **Storage Mode / 硬盘模式** | `AHCI`（关闭 `Intel RST / RAID / VMD`） | 确保内置 SATA/NVMe 控制器以标准 PCIe `01:08:02` / AHCI 暴露给 WMOS 内核 / Exposes NVMe and SATA controllers natively to kernel drivers |
| **Secure Boot / 安全启动** | 关闭 `Disabled`，或导入自签 MOK 证书 | 零售主板默认仅信任微软 UEFI CA；企业部署可通过 `tools/wmos_secureboot_sign.py` 签发并注册自有 MOK 证书 / Retail boards trust Microsoft CA by default; enroll your MOK certificate signed with `tools/wmos_secureboot_sign.py` or disable Secure Boot |
| **Boot Device / 启动项** | 优先选择 `UEFI: <USB Name>` | 启用原生 UEFI GOP 线性帧缓冲（支持最高 4K UHD）；老式主板可回退 Legacy BIOS `USB-HDD` / Enables native UEFI GOP linear framebuffer up to 4K UHD; older boards fall back to Legacy BIOS |

---

### 1.2 无损双系统安装与备份还原 / Safe Dual-Boot Installation, Backup & Restore

在修改本机硬盘前，始终先从 U 盘进入 WMOS 桌面，打开终端执行硬件体检与无损 GPT 双系统规划检查。

Before touching an internal disk, boot WMOS from USB, open Terminal, and audit hardware readiness and GPT layout.

#### 步骤 1：体检与无损双系统评估 / Step 1: Audit Hardware & Plan Non-Destructive Dual-Boot

```text
hwcheck
install list
dualboot
```

- `hwcheck` 检测 CPU/SMP、内存、GOP 显示、SATA/NVMe 硬盘、xHCI USB HID 键鼠、Intel/Realtek 有线网卡与 Intel HDA/AC97 声卡。
- `dualboot` 调用 [kernel/src/installer.rs](../kernel/src/installer.rs) 中的 `parse_gpt_partitions` 与 `plan_dual_boot`，扫描现有 GPT 分区表，识别并保护已安装的 Windows/Linux 系统分区，规划复用现有 EFI System Partition (ESP) 并在未分配空闲区间部署 WMOS。
- `hwcheck` inspects CPU/SMP, RAM, GOP display, SATA/NVMe controllers, xHCI USB HID input, Intel/Realtek wired NICs, and Intel HDA/AC97 audio.
- `dualboot` runs `parse_gpt_partitions` and `plan_dual_boot` in [kernel/src/installer.rs](../kernel/src/installer.rs) to detect existing Windows or Linux partitions, reuse the EFI System Partition (ESP), and reserve free GPT space without overwriting existing OS partitions.

#### 步骤 2：安装前备份与故障还原 / Step 2: Pre-Install Backup & Restore

WMOS 提供两层保护机制：面向配置文件、提醒清单与企业根证书的可迁移 U 盘备份（`backup`），以及面向 `/disk/` 的 4 KiB 内容寻址去重快照（`timemachine`）。

WMOS provides two recovery layers: portable USB backup for OS configuration, reminders, and custom Root CAs (`backup`), and content-addressed 4 KiB deduplicated snapshots (`timemachine`).

```text
# Save system configuration, reminders, and custom Root CAs to mounted FAT32 USB drive
backup save /usb/wmos-backup.cfg

# Verify content-addressed 4 KiB Time Machine snapshot engine
timemachine

# Safely unmount USB drive before unplugging
usb eject

# Restore configuration on a fresh install or recovery boot
usb mount
backup restore /usb/wmos-backup.cfg
```

> **数据警告 / Data Warning**: 整盘覆盖命令 `install nvme --yes` 或 `install ahci --yes` 会重建目标硬盘的 Protective MBR、主/备 GPT（带 IEEE CRC32 校验）及 FAT32 EFI 分区，清空目标盘原有全部数据。仅在专用实验盘或已完成完整备份后执行整盘安装；需要与 Windows/Linux 共存时请使用无损双系统规划器（`dualboot`）及安全分区备份还原流程。
>
> **Data Warning**: Dedicated whole-disk installation (`install nvme --yes` or `install ahci --yes`) rewrites the Protective MBR, primary and backup GPT tables, and FAT32 EFI partition, erasing all existing data on the target disk. Run `install <bus> --yes` only on a dedicated disk or after taking a full backup; use the `dualboot` planner and partition backup/restore workflow when coexisting with Windows or Linux.

完成安装后拔出 U 盘并执行 `reboot`。冷启动后运行 `cat /disk/wmos-installed.txt` 确认安装回执。首次开机将启动 6 步图形化 OOBE 设置向导（`oobe`，配置持久化至 `/disk/oobe.cfg`）。

After installation completes, remove the USB drive and run `reboot`. Verify `/disk/wmos-installed.txt` on the next cold boot. First boot launches the 6-step graphical OOBE Setup Assistant (`oobe`), persisting selections to `/disk/oobe.cfg`.

---

### 1.3 安卓手机部署（零 Root APK 与原生 ARM64 AVF / pKVM）/ Android Deployment (Zero-Root APK & Native ARM64 AVF)

详见 [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md)。WMOS 支持两种安卓运行形态：

Full details live in [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md). WMOS supports two Android deployment modes:

#### 模式 A：零 Root `WMOS-Launcher.apk`（Android 8 至 15，真实 `x86_64` 内核 + 竖屏 iOS 18）/ Mode A: Zero-Root APK

1. 安装发布产物中的 **`WMOS-Launcher.apk`**，并从 F-Droid 安装 **Termux** 与 **AVNC**（或 **Termux:X11**）。
2. 在 Termux 中执行一次环境初始化并启动竖屏手机配置（`640×960` `bochs-display`，自动识别 `form_factor=phone` 进入 iOS 18 灵动岛桌面）：

```bash
pkg update -y && pkg install -y curl qemu-system-x86-64-headless qemu-utils edk2-ovmf pulseaudio
mkdir -p ~/.wmos
curl -fsSL https://raw.githubusercontent.com/wmsir/wmos/main/tools/android/wmos_android_launcher.sh -o ~/.wmos/wmos_android_launcher.sh
chmod +x ~/.wmos/wmos_android_launcher.sh
bash ~/.wmos/wmos_android_launcher.sh --download --profile phone
```

3. 打开 AVNC 连接 `127.0.0.1:5901`。需要切换平板或桌面比例时，将 `--profile phone` 改为 `--profile tablet` 或 `--profile desktop`；也可在 `WMOS-Launcher.apk` 内一键使用局域网超级终端（UDP `:19996` 发现与 TCP `:19997` 隔空投送）与电脑端 WMOS 互联。

3. Connect AVNC to `127.0.0.1:5901`. Pass `--profile tablet` or `--profile desktop` to adjust display geometry, or use the built-in LAN SuperDevice companion inside `WMOS-Launcher.apk` (UDP `:19996` discovery and TCP `:19997` file drop) to pair with a desktop WMOS host.

#### 模式 B：原生 ARM64 AVF / pKVM（Android 13 至 15，`kernel-aarch64`）/ Mode B: Native ARM64 AVF / pKVM

1. 解压发布产物 **`wmos-aarch64-avf.tar.gz`**，获取 `wmos-aarch64.bin` 与 `wmos-aarch64.elf`（加载地址 `0x40080000`）。
2. 在支持 Android Virtualization Framework (AVF / pKVM) 的设备或 ARM64 QEMU 中直接以原生 EL1 启动（包含 PL011 UART、ARM Generic Timer、VirtIO-MMIO、原生 `640×480` VirtIO-GPU-MMIO 图形壳与 `wsh-arm64` Shell）：

```bash
qemu-system-aarch64 -M virt -cpu cortex-a72 -m 128M -nographic -kernel wmos-aarch64.elf
```

---

## 2. 多形态操作快捷键与 24 款原生应用套件 / Desktop, iPadOS, iOS & Kiosk Shortcuts and 24-App Native Suite

### 2.1 六大热插拔 UI 形态自动适配与切换 / Six Hot-Swappable UI Shells

WMOS 内核（[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)）根据显示分辨率自动选择最佳交互外壳：竖屏或窄屏（`height > width` 或 `width <= 640`）进入 **`ios`**（iOS 18 灵动岛），中等宽度（`width <= 960`）进入 **`ipados`**（iPadOS 18 台前调度），宽屏进入 **`macos`**（macOS Sequoia）。随时可按 `F2` 或执行 `ui use <macos|ipados|ios|classic|terminal|kiosk>` 与 `device <mac|ipad|iphone|auto>` 热切换。

WMOS ([kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)) selects the shell from physical display geometry: portrait or narrow displays (`height > width` or `width <= 640`) boot into **`ios`**, tablet widths (`width <= 960`) boot into **`ipados`**, and widescreens boot into **`macos`**. Press `F2` or run `ui use <macos|ipados|ios|classic|terminal|kiosk>` or `device <mac|ipad|iphone|auto>` to hot-swap shells at runtime.

### 2.2 全局快捷键与形态专属手势速查 / Shortcuts & Form-Factor Controls

所有键盘快捷键与 [kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs) 及 [kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs) 一致。

All shortcuts match [kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs) and [kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs).

| 快捷键 / 手势 / Shortcut or Gesture | 适用形态 / Scope | 中文功能说明 | English Action |
| :--- | :--- | :--- | :--- |
| `F1` | Desktop / iPadOS / iOS | 打开或关闭 Spotlight 全局搜索悬浮框 | Toggle Spotlight Search overlay (`spotlight`) |
| `F2` | 全部非锁定态 / All unlocked | 循环热切换桌面 UI 外壳（macOS / iPadOS / iOS / Classic / Terminal） | Cycle UI shell (`macos`, `ipados`, `ios`, `classic`, `terminal`) |
| `F3` | 全部桌面态 / Desktop shells | 切换浅色 / 深色等系统主题配色 | Cycle system visual theme |
| `F4` | Desktop / iPadOS / iOS | 桌面与平板显示桌面；iOS 18 切换返回主屏幕 | Show Desktop (macOS/iPadOS/Classic) or toggle Home Screen (iOS 18) |
| `F5` | Desktop / iPadOS / iOS | 打开或关闭 Launchpad 应用启动台 | Toggle Launchpad application grid |
| `F6` | macOS / iPadOS / Classic | 打开或关闭调度中心 Mission Control（`space overview`） | Toggle Mission Control virtual desktop overview (`space overview`) |
| `Ctrl+1` .. `Ctrl+4` | macOS / iPadOS / Classic | 切换虚拟桌面 Spaces 1 至 4（`space 1..4`） | Switch to Virtual Desktop Space 1 through 4 (`space 1..4`) |
| `Alt+Tab` | Desktop / iPadOS / iOS | 切换下一个焦点窗口；iOS 18 呼出多任务卡片切换器 | Cycle focused window, or open iOS 18 App Switcher cards |
| `Ctrl+Space` | 全局输入区 / Global input | 开关全局中文拼音输入法（自然码双拼 + 模糊音 + 整句切分，顶栏亮起 `[拼]`） | Toggle system-wide Chinese Pinyin IME (`ime`, Ziranma Shuangpin & fuzzy pinyin) |
| `Esc` | Kiosk / 浮层 / 输入法 | 在 Kiosk 全屏态退出返回桌面；否则依次关闭当前毛玻璃浮层、触控软键盘或拼音选词栏 | Exit Kiosk mode to previous desktop shell, or dismiss glass overlay / virtual keyboard / IME |
| `Space` | 影音播放 `MediaPlayer.app` | 播放 / 暂停当前视频或 MP3/WAV 音频 | Play or pause current video or audio track |
| `Left` / `Right` | 影音播放 `MediaPlayer.app` | 暂停视频时逐帧前后步进；否则切换上一首 / 下一份媒体 | Step frame backward/forward when video is paused; otherwise previous/next item |
| `L` / `R` / `S` / `M` | 影音播放 `MediaPlayer.app` | `L` 循环播放、`R` 照片顺时针旋转 90°、`S` 幻灯片轮播、`M` 静音切换 | `L` loop toggle, `R` rotate photo 90 deg, `S` slideshow toggle, `M` mute toggle |
| **iPadOS 分屏 & 台前调度** | iPadOS 18 | 左侧 `108px` 台前调度卡片栏切换应用；点顶栏 `••• 分屏` 或执行 `device split` 在 50/50 与 65/35 分屏间切换 | Use the `108px` left Stage Manager rail; tap `••• Split` or run `device split` to toggle 50/50 and 65/35 Split View |
| **iOS 18 灵动岛 & 手势** | iOS 18 | 点顶部灵动岛（或 `device island`）展开音乐/番茄钟卡片；左右滑动切第 1/2 页 App 资源库（`device page 1\|2`）；顶边下拉呼出控制中心/通知中心；底边上滑或 `device home` 回主屏；`device kb` 呼出毛玻璃触控软键盘 | Tap Dynamic Island (`device island`) for live media/timer controls; swipe left/right between Home and App Library (`device page 1\|2`); pull top edge for Control/Notification Center; swipe up or run `device home`; toggle virtual keyboard with `device kb` |
| **Kiosk 只读锁定** | Kiosk 标牌终端 | `kiosk ro on` 物理拦截 `/disk/` 写操作；`fleet sync <ip> <port> <path>` 热更新标牌内容；`kiosk start` 进入全屏防误触模式；`Esc` 或 `kiosk stop` 退出 | Lock `/disk/` read-only with `kiosk ro on`, sync signage text with `fleet sync <ip> <port> <path>`, enter signage mode with `kiosk start`, exit via `Esc` or `kiosk stop` |

---

### 2.3 24 款原生应用与系统套件指南 / 24-App Native Suite Guide

WMOS 原生应用生态由 **13 款 Dock 内置核心应用**（[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)）与 **11 款应用商店预装/Phase-V 原生生产力与系统工具应用**（[kernel/src/pkg/mod.rs](../kernel/src/pkg/mod.rs) 及 Phase-V 套件）组成，共 24 款原生零依赖应用。

The WMOS 24-App Native Suite combines the **13 core Dock applications** ([kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)) with **11 App Store and Phase-V system/productivity applications** ([kernel/src/pkg/mod.rs](../kernel/src/pkg/mod.rs)).

#### 核心 13 款 Dock 内置应用 / Core 13 Dock Built-In Applications

| # | 应用名称 / Application | 启动命令 / Launch Command | 核心功能 / Key Capabilities |
| :--- | :--- | :--- | :--- |
| 1 | **活动监视器 / Activity Monitor** | `open monitor` | 实时展示多核 SMP、Local APIC、PMM 页帧、堆内存、USB xHCI、Intel HDA 音频与调度抢占统计 / Live SMP, APIC, PMM, heap, USB xHCI, audio, and scheduler telemetry |
| 2 | **终端 / Terminal** | `open term` | 237 条 POSIX/macOS 命令，支持管道 `\|`、重定向 `>`/`>>`、`&&`、`$VAR`、软换行与多历史回溯 / 237 POSIX/macOS commands with pipes, redirects, variables, and soft wrap |
| 3 | **访达 / Finder** | `open finder` | 图形化浏览 `/disk/`（FAT32 LFN）、`/ext4/`（Linux ext4）、`/usb/`（USB 3.0 优盘）、`/home/wmos/` 与废纸篓 / Visual file manager across FAT32, ext4, USB 3.0 drives, home, and Trash |
| 4 | **便签与文本编辑 / TextEdit & Notes** | `open notes` | 支持 UTF-8/GB2312 中文与拼音 IME 的文本文档与代码编辑 / UTF-8 and CJK document and source code editor with global Pinyin IME |
| 5 | **计算器 / Calculator** | `open calc` | 纯整数高精度桌面计算器 / Pure-integer desktop calculator |
| 6 | **画板 / Paint** | `open paint` | 像素级画布、多色笔刷与图片保存 / Raster drawing canvas with multi-color brush tools |
| 7 | **应用商店 / App Store** | `open store` | 浏览并安装 Ed25519 双级 PKI 签名应用与编解码插件包（`appstore`、`pkg`） / Install Ed25519 two-tier PKI signed apps and codec packs |
| 8 | **系统设置 / System Settings** | `open settings` | 4 分类苹果风格分组设置：外观/壁纸/亮度、语言/输入法、电源/网络、隐私 TCC 与关于本机 / 4-category settings for display, brightness, language, power, network, and TCC privacy |
| 9 | **物联网控制中心 / IoT Hub** | `open iot` | 统一管理 HTTP、MQTT、UDP、COM2 串口与 Modbus/TCP 工业/家居节点 / Unified dashboard for HTTP, MQTT, UDP, COM2 UART, and Modbus/TCP devices |
| 10 | **谷歌浏览器 / Chrome Browser** | `chrome [url]` | 内置 HTML/CSS Flexbox/Grid/`<canvas>` 2D/WebGL 子集、RFC 8446 TLS 1.3 WebPKI、Cookie Jar 与 Ring-3 QuickJS ES2023 `<script>` 执行 / Pure-Rust HTML/CSS/Canvas/WebGL browser with TLS 1.3 WebPKI, cookies, and Ring-3 QuickJS |
| 11 | **企鹅聊 / WMOS QQ Chat** | `qq` | 局域网零配置 UDP `:19999` 群聊私聊 + 广域网 TCP `:19998` 中继 + X25519/ChaCha20-Poly1305 端到端加密（`qq e2ee on`） / LAN UDP `:19999` and WAN TCP `:19998` messenger with X25519 + ChaCha20-Poly1305 E2EE |
| 12 | **影音播放 / Media Player** | `play [path\|gallery]` | 开箱直放 MP3/WAV/GIF/H.264/MJPEG/4K 照片，支持 FFmpeg 7.1 长视频分块流播、3 列相册网格与一键隔空投送 / Native MP3/WAV/GIF/H.264/4K photo playback, FFmpeg streaming, 3-column gallery, and AirDrop |
| 13 | **日历与提醒 / Calendar & Reminders** | `calendar` / `remind` / `timer` | 动态 RTC 月历、持久化 `/disk/reminders.cfg` 提醒清单及联动 iOS 18 灵动岛的番茄专注倒计时 / RTC calendar, persistent `/disk/reminders.cfg` reminders, and Dynamic Island focus timer |

#### 11 款预装商店包与 Phase-V 原生扩展套件应用 / 11 App Store & Phase-V Native Suite Applications

| # | 应用名称 / Application | 包标识或入口 / ID or Command | 核心功能 / Key Capabilities |
| :--- | :--- | :--- | :--- |
| 14 | **Ring-3 示例应用 / Hello Ring-3** | `pkg run hello-cli` (`HelloApp.app`) | Ring-3 ELF64 系统调用与隔离演示包 / Ring-3 ELF64 syscall sandbox demo |
| 15 | **系统性能跑分 / SysBench Pro** | `pkg run sysbench` (`SysBench.app`) | 原生 CPU SHA-256、PMM 与堆分配性能基准 / Native CPU SHA-256, PMM, and heap benchmark |
| 16 | **世界时钟 / World Clock** | `pkg run worldclock` (`WorldClock.app`) | UTC、北京、东京、伦敦、纽约多时区实时时钟 / Live multi-timezone clock (UTC, Beijing, Tokyo, London, New York) |
| 17 | **Markdown 笔记 / MarkNote Studio** | `pkg run marknote` (`MarkNote.app`) | Markdown 待办与日志工作区模板 / Structured Markdown task and journal workspace |
| 18 | **POSIX 开发工具包 / POSIX DevKit** | `pkg run devtools` (`DevTools.app`) | Mac/Linux CLI 速查与本机 TinyCC 工程模板 / Cross-platform CLI cheatsheet and TinyCC C99 templates |
| 19 | **Neovim 编辑器包 / Neovim Editor** | `pkg run neovim` (`Neovim.app`) | 跨平台模态配置与中文编辑模板 / Cross-platform modal editor config (`init.lua`) pack |
| 20 | **天气看板 / Mac Weather** | `pkg run weather` (`Weather.app`) | 北京/上海/东京/库比蒂诺天气与本地 IoT 室温联动 / Multi-city weather plus local IoT room temperature |
| 21 | **FFmpeg 全能解码插件 / FFmpeg Codec Pack** | `codec install ffmpeg-universal` (`FFmpegCodec.plugin`) | Ring-3 FFmpeg 7.1 静态插件，解锁 H.264 High/HEVC/VP9/MKV/WebM/AAC/WebP / Ring-3 FFmpeg 7.1 plugin for HEVC, VP9, MKV, WebM, AAC, and WebP |
| 22 | **超级终端隔空投送雷达 / SuperDevice AirDrop** | `device superdev` / `superdev` / `airdrop` | HarmonyOS 软总线 + UDP `:19996`/TCP `:19997` 局域网剪贴板同步、文件投送与任务流转 / SoftBus and LAN clipboard sync, binary file drop, and Handoff |
| 23 | **时光机备份与系统向导 / Time Machine & Setup** | `timemachine` / `backup` / `oobe` | 内容寻址 4 KiB 去重快照、U 盘配置还原与 6 步图形 OOBE 配置向导 `(Phase-V Suite)` / 4 KiB deduplicated snapshots, USB restore, and 6-step Setup Assistant |
| 24 | **密码钥匙串与企业管控 / Passkeys & Privacy Vault** | `passkey` / `keychain` / `privacy` / `mdm` | FIDO2 Ed25519 无密码 Passkeys、ChaCha20-Poly1305 钥匙串、TCC 应用权限与企业 MDM 状态面板 `(Phase-V Suite)` / FIDO2 Passkeys, encrypted Keychain, TCC permissions, and MDM status |

---

## 3. 核心终端命令与关键子系统指南 / Essential Terminal Commands & Core Subsystems

### 3.1 常用终端命令速查 / Essential Terminal Command Reference

| 分类 / Category | 命令与语法 / Command & Syntax | 说明 / Description |
| :--- | :--- | :--- |
| **系统与硬件 / System & Hardware** | `neofetch`, `sw_vers`, `lscpu`, `hwcheck`, `lspci`, `lsusb`, `power [status\|perf\|balanced\|eco]`, `acpi` | 查看内核版本、多核 SMP、硬件就绪度、PCI/USB 外设、电源档位与 ACPI FADT 电源控制 / Inspect version, SMP topology, hardware readiness, PCI/USB buses, power profiles, and ACPI |
| **文件与磁盘 / Files & Storage** | `ls`, `cat`, `mkdir`, `cp`, `mv`, `rm`, `grep`, `disks`, `lsblk`, `usb [info\|ls\|cat\|eject\|mount]`, `ext4 [info\|ls\|mkdir\|rm\|mv\|journal\|tx]`, `exfat`, `fde [status\|init\|unlock\|lock]` | 操作 FAT32 LFN、Linux ext4 (JBD2)、Microsoft exFAT U 盘与 `WMOSFDE1` 透明扇区加密卷 / Manage FAT32 LFN, Linux ext4 with JBD2, exFAT removable drives, and ChaCha20-Poly1305 FDE volumes |
| **网络与安全 / Network & Security** | `dhcp`, `ifconfig`, `ping <ip>`, `curl [-I] [-o f] <url>`, `https <url>`, `tls [selftest\|inspect\|pin]`, `ca [list\|add\|rm\|verify]`, `quic`, `doh`, `ipv6`, `h2test`, `tpm [status\|quote\|extend]` | 联网、TLS 1.3 WebPKI 证书校验与钉扎、QUIC/HTTP3、DoH、IPv6 与 TPM 2.0 远程证明 / Networking, TLS 1.3 WebPKI verification/pinning, QUIC/H3, DoH, IPv6, and TPM 2.0 attestation |
| **权限与多用户 / Auth & Privacy** | `useradd`, `passwd`, `su`, `sudo`, `lock`, `audit`, `chmod <mode> <path>`, `chown <uid> <gid> <path>`, `keychain [list\|set\|get\|del]`, `privacy [list\|grant\|revoke\|check]` | PBKDF2 多用户认证、锁屏、POSIX `rwx` 权限、加密钥匙串与内核级 TCC `-EACCES` 强拦截 / Multi-user PBKDF2 auth, lock screen, POSIX permissions, Keychain, and Ring-0 TCC enforcement |
| **进程与编程 / Process & Dev** | `ps`, `top`, `spawn <elf> &`, `jobs`, `wait <pid>`, `kill <pid>`, `cc`/`tcc`, `make`, `run <file.c>`, `js`/`qjs`, `wasm`, `wapp`, `ldd`, `gdbtest`, `winpe` | Ring-3 多进程调度、本机 TinyCC C99 编译、QuickJS ES2023、WebAssembly、`.wapp` 签名包、GDB RSP 与 WinPE32+ 兼容层 / Ring-3 jobs, TinyCC C99, QuickJS, WebAssembly, signed `.wapp`, GDB RSP, and PE32+ shim |
| **商业与运维 / Commercial & Fleet** | `license [status\|keygen\|activate <key>]`, `appliance [status\|mode <mode>]`, `mdm [status\|selftest]`, `sysota [status\|stage\|switch\|confirm\|rollback]`, `deltaota`, `kiosk [start\|stop\|ro on\|ro off]`, `httpd [status\|auth on\|token <sec>]`, `crash [status\|show\|clear]` | 硬件授权、设备形态切换、企业 MDM、A/B 与差分 OTA、Kiosk 锁定、零信任 `:8080` 控制面与崩溃黑匣子 / Offline licensing, appliance mode, MDM, A/B & delta OTA, Kiosk guard, HMAC `:8080` API, and crash dump |

---

### 3.2 Time Machine 备份与还原 / Time Machine Content-Addressed Backup

WMOS 在 [kernel/src/fs/snapshot.rs](../kernel/src/fs/snapshot.rs) 中实现 4 KiB 块级内容寻址去重快照引擎（`timemachine`），配合可移动 U 盘配置备份命令（`backup`），覆盖本地秒级回滚与跨设备迁移两个场景：

WMOS implements a 4 KiB content-addressed deduplicating snapshot engine in [kernel/src/fs/snapshot.rs](../kernel/src/fs/snapshot.rs) (`timemachine`), paired with portable USB configuration backups (`backup`) for both fast local recovery and device migration:

```text
# 1. Verify 4 KiB content-addressed deduplication and snapshot integrity
timemachine

# 2. Export OS settings, reminders, and custom Enterprise Root CAs to USB or disk
backup save /usb/wmos-backup.cfg

# 3. Restore configuration snapshot after hardware replacement or OS reinstall
backup restore /usb/wmos-backup.cfg
```

---

### 3.3 FIDO2 / WebAuthn Passkeys 无密码认证 / Passwordless Passkeys

[kernel/src/auth/passkey.rs](../kernel/src/auth/passkey.rs) 实现基于 RFC 8032 Ed25519 的 FIDO2/WebAuthn Passkeys 认证器，内置声明（Attestation）验签与严格单调递增的 `sign_count` 防克隆检测。私钥材料受系统加密钥匙串（`/disk/keychain.enc`）保护，不以明文落盘。

[kernel/src/auth/passkey.rs](../kernel/src/auth/passkey.rs) implements an RFC 8032 Ed25519 FIDO2/WebAuthn Passkey authenticator with attestation verification and monotonic `sign_count` clone detection. Credential secrets stay sealed inside `/disk/keychain.enc` using ChaCha20-Poly1305.

```text
# Run FIDO2/WebAuthn Ed25519 Passkey attestation & sign-count verification
passkey

# Inspect encrypted system keychain entries
keychain list
```

---

### 3.4 WireGuard 内核 VPN 隧道 / Kernel WireGuard VPN (`wg0`)

[kernel/src/net/wireguard.rs](../kernel/src/net/wireguard.rs) 在内核态提供零外部依赖的 WireGuard `wg0` 隧道实现，采用纯 Rust BLAKE2s-256、`Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s` 握手协议及 64 位滑动防重放窗口，适用于工控网关回传与企业远程内网接入。

[kernel/src/net/wireguard.rs](../kernel/src/net/wireguard.rs) implements a pure-Rust kernel WireGuard tunnel (`wg0`) using BLAKE2s-256, `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s`, and a 64-bit sliding anti-replay window for industrial gateways and enterprise VPN access.

```text
# Inspect WireGuard wg0 tunnel state and peer counters
wg status

# Verify BLAKE2s, Noise_IKpsk2 handshake, and 64-bit anti-replay window
wg selftest
```

---

### 3.5 Spotlight 全盘倒排搜索 / Spotlight Full-Text Search (`mdfind` & `F1`)

[kernel/src/fs/spotlight.rs](../kernel/src/fs/spotlight.rs) 维护系统文件与应用的倒排全文索引。桌面环境下按 **`F1`** 即可弹出毛玻璃搜索框实时匹配应用、文档与设置项；终端中可使用 `mdfind` 执行精确关键词检索与索引自检：

[kernel/src/fs/spotlight.rs](../kernel/src/fs/spotlight.rs) maintains an inverted full-text search index over system files and applications. Press **`F1`** in the GUI for instant fuzzy launch and document lookup, or query the index directly from Terminal with `mdfind`:

```text
# Search indexed files and apps for a keyword
mdfind license

# Rebuild index and verify full-text inverted search engine
mdfind --selftest
```

---

### 3.6 CoreLocation 与透明开发者模拟定位 / CoreLocation & Transparent Developer Mock Location

[kernel/src/drivers/location.rs](../kernel/src/drivers/location.rs) 提供 NMEA-0183 定位解析、地理围栏（Geofencing）与面向研发测试的透明位置模拟。每次注入模拟坐标时，内核强制将 `is_mock` 标记置为 `true` 并递增审计计数器 `mock_audit_count`，确保业务侧与审计系统始终可明确区分真实定位与测试模拟坐标（使用微度整数坐标 `lat_e6`、`lon_e6`，零浮点）。

[kernel/src/drivers/location.rs](../kernel/src/drivers/location.rs) provides NMEA-0183 parsing, geofencing, and a transparent developer location simulator using fixed-point micro-degrees (`lat_e6`, `lon_e6`) with zero floating-point operations. Every injected coordinate sets `is_mock=true` and increments `mock_audit_count` so applications and compliance logs always distinguish simulated coordinates from hardware fixes.

```text
# Verify CoreLocation engine and is_mock transparency invariant
location selftest

# Set a transparent developer test coordinate (e.g., Beijing: 39.904200 N, 116.407400 E)
location mock 39904200 116407400

# Clear simulated coordinate and restore real hardware fix
location clear
```

---

## 4. 开发者快速上手 / Developer Quickstart

### 4.1 `tools/wmos_sdk.py`: 跨平台商业应用 SDK / Cross-Platform Commercial App SDK

WMOS 提供零第三方依赖的纯 Python 3 标准库开发工具链 [tools/wmos_sdk.py](../tools/wmos_sdk.py)，支持生成项目骨架（`wmos.toml`、`main.c`、`Makefile`）、编译静态 `x86_64` ELF64 或 WebAssembly 1.0 模块，并打包为与 [kernel/src/pkg/wapp.rs](../kernel/src/pkg/wapp.rs) 字节级一致的 RFC 8032 Ed25519 签名 `.wapp` 包。

[tools/wmos_sdk.py](../tools/wmos_sdk.py) is a stdlib-only Python 3 toolchain that scaffolds WMOS GUI/Wasm apps, builds static `x86_64` ELF64 or WebAssembly 1.0 payloads, and signs `WMOSWAPP` (`WMOS-WAPP1`) packages matching [kernel/src/pkg/wapp.rs](../kernel/src/pkg/wapp.rs).

```bash
# 1. Inspect SDK version, Ed25519 developer public key, and detected compilers
python3 tools/wmos_sdk.py info

# 2. Scaffold a new native Ring-3 GUI app using <wmos_ui.h> (or pass --runtime wasm)
python3 tools/wmos_sdk.py init sensor_dash --runtime elf --out ./sensor_dash

# 3. Build payload (auto-selects x86_64 cross-compiler or runs C99 syntax check)
python3 tools/wmos_sdk.py build ./sensor_dash

# 4. Pack and sign Ed25519 .wapp commercial bundle
python3 tools/wmos_sdk.py pack ./sensor_dash --out ./sensor_dash/dist/sensor_dash.wapp

# 5. Cryptographically verify .wapp header, SHA-256 digest, Ed25519 signature, and payload magic
python3 tools/wmos_sdk.py verify ./sensor_dash/dist/sensor_dash.wapp

# 6. Run built-in SDK end-to-end self-test
python3 tools/wmos_sdk.py --self-test
```

在 WMOS 本机中也可以直接通过内置 TinyCC 编译与安装：

Inside a running WMOS instance, you can also compile and run directly with the built-in TinyCC toolchain:

```text
cc /home/wmos/Code/ui_kit_demo.c -o /disk/bin/ui_kit_demo.elf
/disk/bin/ui_kit_demo.elf
wapp verify /disk/apps/sensor_dash.wapp
wapp install /disk/apps/sensor_dash.wapp
wapp run sensor_dash
```

---

### 4.2 `tools/wmos_dap_bridge.py` `(Phase-V Companion Tool)`: VS Code / IDE 远程调试桥接 / Remote Debugging Bridge (DAP to GDB RSP)

WMOS 内核 [kernel/src/arch/gdbstub.rs](../kernel/src/arch/gdbstub.rs) 实现了标准 GDB Remote Serial Protocol (RSP) 调试桩，覆盖 `$<data>#<cc>` 帧封装、164 字节 `x86_64` 寄存器读写（`g`/`G`）、页表校验内存读写（`m`/`M`）、最多 16 个软件 `INT3` (`0xCC`) 断点（`Z0`/`z0`）及单步/继续控制（`s`/`c`/`k`/`D`），可通过 COM1 (`0x3F8`)、COM2 (`0x2F8`) 或 QEMU TCP 串口连接。

[kernel/src/arch/gdbstub.rs](../kernel/src/arch/gdbstub.rs) implements a kernel GDB RSP stub over COM1 (`0x3F8`) and COM2 (`0x2F8`) supporting `$<data>#<cc>` framing, 164-byte `x86_64` register state (`g`/`G`), page-table-checked memory access (`m`/`M`), up to 16 `INT3` software breakpoints (`Z0`/`z0`), and step/continue execution (`s`/`c`/`k`/`D`).

`tools/wmos_dap_bridge.py` 将 IDE 的 Debug Adapter Protocol (DAP) 会话实时翻译为 WMOS GDB RSP 数据包，使 VS Code 等 IDE 可直接单步调试内核与 Ring-3 ELF64 应用：

`tools/wmos_dap_bridge.py` bridges IDE Debug Adapter Protocol (DAP) sessions to the WMOS GDB RSP endpoint so VS Code can set breakpoints, inspect registers, and single-step kernel or Ring-3 code:

```bash
# 1. Start QEMU exposing GDB RSP on TCP port 1234 (or serial bridge)
qemu-system-x86_64 -M q35 -smp 2 -m 512M -s -serial stdio -hda dist/wmos.img

# 2. Launch DAP bridge connected to the WMOS GDB RSP target
python3 tools/wmos_dap_bridge.py --gdb-host 127.0.0.1 --gdb-port 1234

# 3. Verify built-in protocol self-test (in WMOS shell: run `gdbtest`)
python3 tools/wmos_dap_bridge.py --self-test
```

---

### 4.3 `tools/wmos_ui_designer.py` `(Phase-V Companion Tool)`: `<wmos_ui.h>` 可视化界面生成器 / Visual UI Layout Designer

WMOS Ring-3 图形应用通过 [user/sdk/include/wmos_ui.h](../user/sdk/include/wmos_ui.h) 调用 WindowServer 系统调用 `510..=515`（`wmos_win_open`、`wmos_win_present`、`wmos_win_poll`、`wmos_win_close`、`wmos_clipboard_get/set`、`wmos_win_poll_ime`），内置 Sequoia Dark 色板（`WMOS_COL_BG 0x131722`、`WMOS_COL_CARD 0x1C2233`、`WMOS_COL_ACCENT 0x3B82F6`）与卡片、按钮、滑块、进度条、菜单栏、滚动视图及提示条组件。

Ring-3 GUI apps include [user/sdk/include/wmos_ui.h](../user/sdk/include/wmos_ui.h) on top of WindowServer syscalls `510..=515` (`wmos_win_open`, `wmos_win_present`, `wmos_win_poll`, `wmos_win_close`, clipboard, and IME).

`tools/wmos_ui_designer.py` 支持以声明式 JSON 布局或交互画布导出零依赖 `<wmos_ui.h>` C99 源码，直接接入 `tools/wmos_sdk.py` 编译签名：

`tools/wmos_ui_designer.py` exports declarative layouts directly into zero-dependency `<wmos_ui.h>` C99 source ready for `tools/wmos_sdk.py`:

```bash
# 1. Export declarative UI layout JSON to Ring-3 C99 code targeting <wmos_ui.h>
python3 tools/wmos_ui_designer.py export --layout ./layout.json --out ./sensor_dash/main.c

# 2. Build and sign the generated GUI application with wmos_sdk.py
python3 tools/wmos_sdk.py pack ./sensor_dash --out ./sensor_dash/dist/sensor_dash.wapp

# 3. Run UI designer self-test
python3 tools/wmos_ui_designer.py --self-test
```

### 4.4 AI Agent 安全沙箱与企业自动化工具链 / AI Agent Sandbox & Fleet Automation Tools

- **AI Agent HTTP `:8080` Python SDK**：[tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py) 支持常量时间 HMAC-SHA256 鉴权（`--auth-token`）、能力位掩码门控（`X-Sandbox-Caps`）与毫秒级 RAMFS 快照自动回滚上下文管理器（`client.rollback_guard()`）。
- **企业 MDM 与金丝雀灰度服务端**：[tools/wmos_mdm_server.py](../tools/wmos_mdm_server.py) 提供与 [kernel/src/iot/mdm.rs](../kernel/src/iot/mdm.rs) 字节级一致的 RFC 8032 Ed25519 策略签发、`0..99` 金丝雀分桶及远程锁屏/吊销接口（`--serve --host 0.0.0.0 --port 18095`）。
- **UEFI Secure Boot MOK 签名工具**：[tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py) 支持计算 PE32/PE32+ Authenticode SHA-256 摘要并签发分离 `.sbsig.json` 与 `sbsign` 证书。

- **AI Agent HTTP `:8080` Python SDK**: [tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py) supports constant-time HMAC-SHA256 authentication (`--auth-token`), capability bitmasks (`X-Sandbox-Caps`), and millisecond RAMFS rollback (`client.rollback_guard()`).
- **Enterprise MDM & Canary OTA Server**: [tools/wmos_mdm_server.py](../tools/wmos_mdm_server.py) shares the exact RFC 8032 Ed25519 policy contract and `0..99` canary bucketing with [kernel/src/iot/mdm.rs](../kernel/src/iot/mdm.rs).
- **UEFI Secure Boot MOK Tool**: [tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py) computes PE32/PE32+ Authenticode SHA-256 digests and signs/verifies `BOOTX64.EFI`.

---

## 5. OEM 工厂批量产线预置 / OEM Factory Mass-Production Provisioning

WMOS 产线批量预置工具 [tools/wmos_factory_provision.py](../tools/wmos_factory_provision.py)（纯 Python 3 标准库，零外部依赖）面向三大商业硬件 SKU 提供确定性身份签发、授权码生成、MDM 预注册引导包、烤机质检回执与防篡改批次台账：

[tools/wmos_factory_provision.py](../tools/wmos_factory_provision.py) (Python 3 stdlib only) provisions WMOS's three commercial hardware SKUs with deterministic identities, HMAC-SHA256 tier license keys, Ed25519-signed MDM bootstrap files, burn-in QC receipts, and tamper-evident ledgers:

| 硬件 SKU / Hardware SKU | 产品定位 / Product Role | 默认授权档位 / Default Tier | 默认设备形态 / `ApplianceMode` | 默认 UI 外壳 / UI Shell | 烤机时长 / Burn-In |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `AI_AGENT_BOX` | AI Agent 安全沙箱算力盒 / AI Agent Secure Sandbox Box | `ENT` (`WMOS-ENT-<12HEX>`) | `sandbox` | `macos` | `120 min` |
| `EDGE_KIOSK` | 工业边缘与商业数字标牌终端 / Industrial Edge Kiosk Terminal | `PRO` (`WMOS-PRO-<12HEX>`) | `thinclient` (`kiosk ro on`) | `kiosk` | `60 min` |
| `DEVKIT_PRO` | 双架构商用开发套件 / Dual-Arch Commercial Developer Kit Pro | `PRO` (`WMOS-PRO-<12HEX>`, 可选 `COM`) | `desktop` | `macos` | `30 min` |

### 产线签发与审计命令 / Production Line Commands

```bash
# 1. Provision 10 AI_AGENT_BOX units into ./lot_001
python3 tools/wmos_factory_provision.py provision --sku AI_AGENT_BOX --count 10 --out ./lot_001

# 2. Provision a mixed lot across all 3 SKUs
python3 tools/wmos_factory_provision.py provision --sku ALL --count 30 --batch-id LOT-2026-042 --out ./lot_042

# 3. Verify batch SHA-256 & HMAC seals, CSV ledger consistency, license keys, MDM Ed25519 signatures, and QC receipts
python3 tools/wmos_factory_provision.py verify-batch ./lot_001

# 4. Run full end-to-end self-test (10 units across 3 SKUs + tamper rejection)
python3 tools/wmos_factory_provision.py --self-test
```

每次签发在目标目录输出：
- `factory_ledger.csv`：RFC 4180 标准库存台账（含序列号 `WMOS-2026-<SKU>-<SEQ>`、12 位大写十六进制 `hw_id`、HMAC-SHA256 授权码、内核离线激活码、MAC、Canary 分桶与 QC 结论）。
- `factory_manifest.json`：带 `manifest_sha256` 与 `manifest_hmac_sha256` 双重防篡改封签的批次总清单，逐文件记录全部单机产物摘要。
- `mdm_bootstrap.json`：批次级企业 MDM 预注册导入文件，附带与 [kernel/src/iot/mdm.rs](../kernel/src/iot/mdm.rs) 一致的 Ed25519 初始策略签名。
- `units/<serial_number>/`：单机落盘目录，包含 `license.key`、`mdm_bootstrap.json` 与 `burnin_qc_receipt.json`，可直接由产线刷写工装写入目标机 `/disk/`。

Each run writes `factory_ledger.csv`, the SHA-256/HMAC-sealed `factory_manifest.json`, the fleet `mdm_bootstrap.json`, and per-unit `units/<serial_number>/{license.key,mdm_bootstrap.json,burnin_qc_receipt.json}` artifacts ready to copy onto each unit's `/disk/` partition.

---

## 6. 商业技术支持、硬件换新与安全补丁 SLA 手册 / Commercial Support, Hardware Replacement & Security Patch SLA Handbook

> **授权合规声明 / Licensing Notice**: 依据 [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md)，WMOS 采用「源码可见非商用免费（PolyForm Noncommercial 1.0.0）+ 书面商业授权 / 收益分成」双协议模式。任何商业产品集成、OEM 硬件出货、SaaS 托管或营利性生产部署必须取得版权方 `FWPT.CN (wmsir)` 的正式商业许可。

### 6.1 商业服务等级总览 / Commercial Support Tier Matrix

| 服务维度 / Service Dimension | **Standard（标准商用 / `COM` 评估或基础订阅）** | **Pro（专业商用 / `PRO`）** | **Enterprise（企业 OEM / `ENT`）** |
| :--- | :--- | :--- | :--- |
| **适用场景 / Target Deployment** | 小规模评估、教学实验、单机非关键标牌 / Evaluation, academic labs, small standalone units | 商业 Kiosk、边缘网关、中小车队与开发团队 / Commercial kiosks, edge gateways, production teams | 大规模 OEM 硬件出货、AI Agent 算力集群、工控与医疗关键终端 / OEM mass production, AI Agent fleets, mission-critical appliances |
| **覆盖硬件 SKU / Eligible SKUs** | `DEVKIT_PRO`（基础版） | `EDGE_KIOSK`, `DEVKIT_PRO`, `AI_AGENT_BOX`（单节点） | 全部 SKU + 定制主板 BSP 移植 / All SKUs plus custom motherboard BSP |
| **技术支持渠道 / Support Channels** | 商业工单门户与社区文档 / Ticket portal & documentation | 商业工单门户 + 专属企业邮件队列 / Portal + priority email queue | 7×24 电话热线 + 专属技术客户经理 (TAM) + 即时通讯专线 / 24×7 phone hotline + dedicated TAM + private chat channel |
| **服务时段 / Support Hours** | 工作日 `5×8`（北京时间 09:00 至 17:00，不含法定节假日） / Business hours `5×8` (UTC+8) | 扩展工作日 `5×12`（08:00 至 20:00）+ P1 紧急值守 / Extended `5×12` + P1 on-call | 全天候 `7×24×365` / Continuous `24×7×365` |
| **系统长期维护周期 / LTS Window** | 当前小版本（6 个月） / Current minor release (6 months) | 主版本 `18 个月`安全维护 / `18-month` security maintenance | 主版本 `36 个月` LTS + 可选源码托管（Escrow） / `36-month` LTS + optional source escrow |
| **MDM 与产线工具支持 / Fleet & OEM Tooling** | 离线单机授权 / Offline single-node keys | 私有化 `wmos_mdm_server.py` 部署指导 / Private MDM deployment guidance | 专属 HSM 产线 `wmos_factory_provision.py` 集成、私有根 CA 与金丝雀 OTA 托管 / Custom HSM factory integration, private Root CA, canary OTA operations |

---

### 6.2 故障分级与响应解决 SLA / Incident Severity & Response SLA

| 故障级别 / Severity | 判定标准 / Definition | **Standard 首次响应 / Target Resolution** | **Pro 首次响应 / Target Resolution** | **Enterprise 首次响应 / Target Resolution** |
| :--- | :--- | :--- | :--- | :--- |
| **P1 (严重中断 / Critical)** | 生产集群宕机、内核 Panic 导致批量业务中断、安全漏洞正在被主动利用 / Production fleet outage, recurring kernel panic, active security exploit | `1 个工作日` / 尽力修复（下一常规版本） (`1 BD` / next release) | `4 小时` / `24 小时`提供临时规避或热补丁 (`4h` / `24h` workaround or hotfix) | `30 分钟`（7×24）/ `4 小时`提供规避、`12 小时`交付签名热补丁 (`30m` / `4h` workaround, `12h` signed hotfix) |
| **P2 (高优先级 / High)** | 单节点核心子系统受损（网络、FDE、OTA、MDM、Kiosk 锁定失效），存在临时替代路径 / Major subsystem degraded with workaround | `2 个工作日` / `10 个工作日` (`2 BD` / `10 BD`) | `8 小时` / `3 个工作日` (`8h` / `3 BD`) | `2 小时` / `24 小时` (`2h` / `24h`) |
| **P3 (一般问题 / Normal)** | 非核心应用缺陷、外设兼容调优、SDK 编译与打包问题 / Non-critical app bug, peripheral tuning, SDK build question | `3 个工作日` / 下一次常规迭代 (`3 BD` / next minor) | `1 个工作日` / `5 个工作日` (`1 BD` / `5 BD`) | `4 工作小时` / `3 个工作日` (`4 business hrs` / `3 BD`) |
| **P4 (咨询建议 / Low)** | 使用咨询、架构评审、新硬件 HCL 评估请求 / How-to inquiry, architecture review, new HCL request | `5 个工作日` (`5 BD`) | `2 个工作日` (`2 BD`) | `1 个工作日` (`1 BD`) |

---

### 6.3 硬件质保与 RMA 换新 SLA / Hardware Warranty & RMA Replacement SLA

适用于由官方或其授权 OEM 产线签发（具备有效 `WMOS-2026-<SKU>-<SEQ>` 序列号、`factory_manifest.json` 封签与 `burnin_qc_receipt.json` 质检回执）的 `AI_AGENT_BOX`、`EDGE_KIOSK` 与 `DEVKIT_PRO` 商业硬件整机。

Applies to factory-provisioned `AI_AGENT_BOX`, `EDGE_KIOSK`, and `DEVKIT_PRO` units carrying a valid `WMOS-2026-<SKU>-<SEQ>` serial number, sealed `factory_manifest.json`, and passing `burnin_qc_receipt.json`.

| 指标 / Metric | **Standard** | **Pro** | **Enterprise** |
| :--- | :--- | :--- | :--- |
| **硬件整机质保期 / Warranty Term** | `12 个月`（1 年） | `24 个月`（2 年） | `36 个月`（3 年，支持续保至 5 年） |
| **RMA 更换方式 / Replacement Mode** | **返厂检测维修（Return-to-Depot）**：收到故障件后维修或更换良品 | **先行发件互换（Advance Cross-Ship）**：确认硬件故障后无需等待坏件寄回即发新机 | **4 小时热备机响应 / 次日达极速替换 + 现场备件池**（4-Hour Cold-Spare / NBD Express） |
| **发货时效承诺 / Dispatch Target** | 收到坏件后 `10 个工作日`内寄出 (`10 BD` post-receipt) | 故障确认后 `次工作日（NBD）`或 `48 小时`内发出 (`NBD / 48h`) | 同城/协议仓 `4 小时`送达；跨区域 `次日优先航空件`（`4h local / Next-Day Air`） |
| **死机与授权迁移 / DOA & License Transfer** | 签收 14 天内 DOA 换新；免费重签一次新 `hw_id` 授权码 | 签收 30 天内 DOA 优先换新；RMA 新机自动预刷同档位授权与 `mdm_bootstrap.json` | 签收 30 天内 DOA 即时换新；RMA 新机出厂预绑企业 MDM 组织，旧机 `hw_id` 经 `POST /v1/mdm/revoke` 自动吊销 |
| **故障黑匣子分析 / Crash Forensics** | 客户提交 `/disk/crash/last.dmp` 自助诊断 | 工单附带 `/disk/crash/last.dmp` 根因报告 | 专属工程师复现、内核 minidump 根因审计报告（5 个工作日内出具正式 RCA） |

---

### 6.4 安全补丁与 CVE 修复 SLA / Security Patch & CVE Remediation SLA

所有安全补丁通过 **RFC 8032 Ed25519 签名验证**，优先采用省流量 `WMOSDLT1` 差分包（`deltaota`）结合 **A/B 原子切槽与 3 次启动失败自动回滚**（`sysota`，[kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs)）下发，并在企业集群中按 `0..99` 金丝雀分桶（`tools/wmos_mdm_server.py`）灰度验证。

All security patches are signed with **RFC 8032 Ed25519**, distributed as bandwidth-efficient `WMOSDLT1` binary deltas (`deltaota`) over **A/B atomic OTA with 3-strike automatic rollback** (`sysota`, [kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs)), and promoted progressively through `0..99` MDM canary cohorts.

| CVE 严重等级（CVSS v3.1）/ Severity | **Standard 交付目标** | **Pro 交付目标** | **Enterprise 交付目标** | 通知与交付方式 / Notification & Delivery |
| :--- | :--- | :--- | :--- | :--- |
| **Critical (`9.0` to `10.0`)** | 下次月度安全汇总包（<= 30 天） / Monthly rollup (`<= 30d`) | `<= 72 小时`发布签名 Delta/A-B 补丁 / Signed patch `<= 72h` | `<= 24 小时`发布紧急签名热补丁 + 专属缓解通告 / Emergency signed hotfix `<= 24h` | 安全通告邮件 + Ed25519 签名 OTA + 必要时紧急 CRL/MDM 吊销 |
| **High (`7.0` to `8.9`)** | 月度安全汇总包（<= 30 天） / Monthly rollup (`<= 30d`) | `<= 7 个自然日` / `<= 7 calendar days` | `<= 72 小时` / `<= 72 hours` | 安全通告 + Canary 灰度包 -> 稳定通道 |
| **Medium (`4.0` to `6.9`)** | 季度维护版本（<= 90 天） / Quarterly release (`<= 90d`) | `<= 30 个自然日` / `<= 30 calendar days` | `<= 14 个自然日` / `<= 14 calendar days` | 常规维护包与 `docs/CHANGELOG.md` 追踪 |
| **Low (`0.1` to `3.9`)** | 下一个常规版本 / Next planned minor release | `<= 60 个自然日` / `<= 60 calendar days` | `<= 30 个自然日` / `<= 30 calendar days` | 常规迭代合并发布 |

---

### 6.5 服务违约抵扣、免责范围与商务联系 / Service Credits, Exclusions & Commercial Contact

#### SLA 服务抵扣（仅适用有效期内 Pro 与 Enterprise 付费合同）/ Service Credits (Active Paid Pro & Enterprise Contracts)

- 若当月发生经核实的 P1 首次响应超时、或 Enterprise/Pro 级硬件 RMA 发货超时，客户可在事件结束后 15 个工作日内凭工单号申请当月对应订阅费用的服务抵扣：单次达标率低于 SLA 目标抵扣 `10%` 月费，累计 2 次抵扣 `25%`，单月最高抵扣 `50%` 月度订阅费（自动抵扣下一期账单）。
- For verified misses of P1 first-response or RMA dispatch targets under active Pro or Enterprise agreements, submit the ticket reference within 15 business days to claim monthly subscription credit: `10%` for one missed SLA event, `25%` for two events, capped at `50%` of the monthly fee applied to the next billing cycle.

#### 明确免责与技术边界 / Exclusions & Known Technical Boundaries

1. **不在 SLA 范围内**：未经授权自行修改内核源码、物理人为损坏/进液/雷击、使用未列于 [docs/HCL.md](HCL.md) 且未签订定制 BSP 协议的硬件，以及第三方未签名二进制导致的业务故障。
2. **公开工程边界**（详见 [docs/COMMERCIAL_RELEASE_GA.md](COMMERCIAL_RELEASE_GA.md) 第 4 节）：本系统不分发闭源厂商无线网卡微码（裸机 PC 未获 OEM 固件授权时请使用 RJ45 有线网卡）；内置浏览器为纯 Rust 引擎 + Ring-3 QuickJS（非完整 Chromium/Blink）；原生 3D 游戏着色器编译不在 GA 商用支持范围内。

1. **Exclusions**: Unauthorized kernel modifications, physical/liquid/electrical damage, uncertified hardware outside [docs/HCL.md](HCL.md) without a custom BSP agreement, and failures caused by unsigned third-party binaries.
2. **Published Technical Boundaries** (see [docs/COMMERCIAL_RELEASE_GA.md](COMMERCIAL_RELEASE_GA.md), Section 4): Closed-source PCIe Wi-Fi firmware blobs are not redistributed (use wired RJ45 Ethernet unless OEM-licensed firmware is supplied); the built-in browser uses a compact pure-Rust engine plus Ring-3 QuickJS rather than full Chromium/Blink; native bare-metal 3D gaming shader compilers are outside GA scope.

#### 官方商业授权、OEM 合作与 SLA 签约联系 / Official Licensing & Enterprise Contact

- **版权方与服务主体 / Licensor**: `FWPT.CN (wmsir)`
- **商业授权与 SLA 支持邮箱 / Commercial & Support Email**: `admin@fwpt.cn`
- **官方网站 / Official Website**: `https://fwpt.cn`
- **源码与发布仓库 / Repository**: `https://github.com/wmsir/wmos`

联系签约或报障时请在邮件中注明：**企业主体、设备 SKU（`AI_AGENT_BOX` / `EDGE_KIOSK` / `DEVKIT_PRO`）、设备序列号（`WMOS-2026-...`）、批次号（`batch_id`）、故障级别（P1 至 P4）及 `/disk/crash/last.dmp` 摘要（如有）**。

Include your **organization name, hardware SKU (`AI_AGENT_BOX`, `EDGE_KIOSK`, or `DEVKIT_PRO`), unit serial (`WMOS-2026-...`), batch ID, incident severity (`P1` to `P4`), and `/disk/crash/last.dmp` excerpt (if applicable)** in commercial or support requests.
