# WMOS (`v9.0.0`) — x86_64 Rust Personal Desktop OS

基于 Rust (`#![no_std]`, 100% Stable, `alloc`) 与 Limine 引导协议构建的独立 `x86_64` 微内核**个人桌面操作系统**（兼顾 Mac / Linux POSIX 命令行兼容、macOS Sequoia 可视化 Finder/App Store 体验与可插拔桌面外壳架构），开机直接进入 **macOS Sequoia 风格个人桌面**（顶部菜单栏 + 悬浮 9 图标 Dock + 圆角交通灯窗口 + Spotlight 全局搜索 + Sonoma Dark / Sequoia Light 主题），支持通过 `UiShellPlugin` 在 **macOS Desktop / Classic Taskbar / TTY Terminal / Kiosk Signage** 间热切换；后端 HTTP `:8080` 服务器**默认处于个人待机关闭状态**（`httpd standby`），个人使用无需启动任何后台服务，仅在需要时通过 `httpd start` 或 `Settings` 一键开启；同时提供图形化 `Finder`（收藏边栏/`+Dir`/`+New`/`Copy`/`Paste`/行内重命名/`Grid|List`/Quick Look/`.Trash`）、桌面 `App Store`（一键 `[GET]`/`[OPEN]`/`[DEL]` 与 `/Applications/*.app/Info.plist` 包管理器）、Mac/Linux 常用命令与 `brew`/`pkg`/`installer`/`trash`（`91` 条命令，支持 `;`/`&&`/`|` 管道与 `>`/`>>` 重定向），并保留 PCI/AHCI SATA FAT32 `/disk/<8.3>` 持久化、Intel e1000 网络栈、Modbus/MQTT/OTA、RTOS 看门狗、Ring-3 ELF64 及硬件授权/AI 沙箱能力。

GitHub 仓库：`https://github.com/wmsir/wmos`

---

## 文档、课程与维护规范

> **强制同步原则**：任何代码、配置、脚本或 CI 工作流变更，**必须在同一次提交中同步更新文档**，确保文档与实现 100% 一致。

- **[docs/DESIGN.md](docs/DESIGN.md)** — 完整系统架构、内存/MMIO 映射、启动时序与串口契约、硬件授权/AI 沙箱/`HTTP :8080`/OTA/Modbus/RTOS WDT/Kiosk/Ring-3 子系统设计、镜像构建及 QEMU 校验体系
- **[docs/CHANGELOG.md](docs/CHANGELOG.md)** — 版本里程碑与每次变更的代码级追踪记录
- **[docs/APPLIANCE_AND_SANDBOX.md](docs/APPLIANCE_AND_SANDBOX.md)** — 垂直行业设备 OS 商业授权与 AI Agent 安全沙箱 API / Python SDK 落地指南
- **[docs/book/README.md](docs/book/README.md)** — 11 章《从零用 Rust 写一个能控物联网与工业设备的 64 位操作系统》实战课程总目录（[第 1 章](docs/book/01-boot-and-ci.md) 至 [第 11 章](docs/book/11-appliance-license-and-ai-sandbox.md)）
- **[docs/HARDWARE_KIT.md](docs/HARDWARE_KIT.md)** — ESP32-S3 实机实验硬件套件 BOM 清单、串口/网络接线与联调说明（配套固件：[firmware/esp32_wmos_node/esp32_wmos_node.ino](firmware/esp32_wmos_node/esp32_wmos_node.ino)）
- **[docs/COMMERCIAL.md](docs/COMMERCIAL.md)** — 工业边缘控制、数字标牌终端与教学实训套件商业化落地蓝图
- **[AGENTS.md](AGENTS.md)** — 强制文档同步规则、Rust Stable `#![no_std]` 内核约束与 `.sh` 纯 LF 行尾规范

---

## 核心特性（`v9.0.0`）

- **macOS Sequoia 视觉文件操作与软件商店（`Finder`、`App Store` & `pkg/mod.rs`）**：
  - **Sequoia `Finder`（`FilesApp`）**：左侧集成 7 项收藏边栏（`All` / `Home` / `Docs` / `Dloads` / `Apps` / `Disk` / `Trash`），工具栏支持 `<` 返回、`Open`、`+Dir`、`+New`、`Copy`、`Paste|Empty`、`Ren`（键盘行内重命名）、`Trash|Rest`（移入/还原废纸篓）、`Grid|List`（网格/列表切换）及底部 Quick Look 预览栏，双击 `.app` 直接启动应用。
  - **可视化 `App Store` 与 `/Applications/<Name>.app` 包管理器**：预置 `6` 款开箱即用软件（`HelloApp.app`/`hello-cli`、`SysBench.app`/`sysbench`、`WorldClock.app`/`worldclock`、`MarkNote.app`/`marknote`、`DevTools.app`/`devtools`、`HomeDash.app`/`homedash`），支持图形商店一键 `[GET]`/`[OPEN]`/`[DEL]` 及终端 `brew`/`pkg`/`installer -pkg` 安装，自动写入 `Info.plist` 并持久化至 `/disk/apps.cfg` 跨冷重启自动恢复。
- **macOS 风格个人桌面与可插拔 UI 外壳框架（`kernel/src/gfx/plugin.rs` & `desktop.rs`）**：
  - **开箱即用个人模式（无强制后端服务）**：系统启动后不再强制监听端口 `8080`，串口输出 `[wmos] httpd standby (personal mode)`、`[wmos] pkg ok` 与 `[wmos] ui plugin=macos`；如需开放 HTTP/API 服务，可在终端执行 `httpd start` 或在 `Settings` 中开启（支持随时 `httpd stop`）。
  - **4 套热插拔 `UiShellPlugin` 界面外壳**：支持通过 `ui use <macos|classic|terminal|kiosk>`、`defaults write ui <id>`、顶部菜单栏 `UI` 菜单、`Settings` 或快捷键 `F2` 无重启切换：
    - **`macos`（默认）**：24px 顶部菜单栏（`WM`/当前应用/`File`/`View`/`UI` 可点击下拉菜单 + 右侧 `Find` 按钮）、底部居中悬浮 Dock（`9` 应用图标与活跃圆点）、纯整数圆角窗口（`fill_rounded_rect`）、居中标题与红黄绿交通灯（支持关闭/最小化/最大化缩放），配套 `F1` 全局 `Spotlight` 搜索浮层（含 `.app` 软件包检索）。
    - **`classic`**：经典底部 36px 任务栏、`WMOS` `13` 项开始菜单与窗口标签栏。
    - **`terminal`**：全屏无干扰 POSIX 控制台界面（底部状态提示条可点击或按 `F2` 一键切回桌面）。
    - **`kiosk`**：全屏数字标牌与设备信息看板（`ESC` 返回桌面）。
  - **9 款原生桌面应用与 4 套主题**：内置 `Activity Monitor`、`Terminal`、`Finder`、`TextEdit`、`Calculator`（64 位纯整数 macOS 风格计算器）、`Paint`、`App Store`、`Settings`（可视化切换 UI 插件/主题/HTTP 开关）、`IoT Hub`；支持 `Dark`（Sonoma 深色）、`Light`（Sequoia 浅色）、`Ocean`、`Amber` 四套主题（`F3` 循环切换）。
- **Mac & Linux 兼容 POSIX Shell 与树形目录（`kernel/src/shell.rs` & `fs/mod.rs`）**：
  - **树形目录层次与废纸篓**：RAMFS 支持 `mkdir`/`rmdir`/`remove_tree`/`cp`/`mv`/`is_dir` 与 `.Trash` 移入/还原/清空，预置 `/home/wmos`（`~`）、`~/Desktop`、`~/Documents`、`~/Downloads`、`/Applications`、`/.Trash`、`/tmp`、`/etc/{hostname,os-release}`、`/bin` 与 `/disk`，支持 `$VAR`/`$?`/`~` 展开及别名（`ll`/`la`/`cls`/`md`/`del`）。
  - **管道、重定向与组合执行**：支持 `;` / `&&` 链式执行、`|` 多级管道、`>` / `>>` 输出重定向与 `Ctrl+A/E/C/U/L`/`Home`/`End`/`Delete` 行编辑。
  - **Mac / Linux 常用命令兼容（`91` 条指令）**：内置 `brew`、`pkg`、`installer`、`trash`、`sw_vers`、`uname [-a]`、`neofetch`、`open <app|file|.app>`、`defaults [read|write]`、`pbcopy`/`pbpaste`、`spotlight`、`pwd`、`cd`、`ls [-la]`、`head`、`tail`、`wc`、`grep [-i|-n]`、`find`、`diff`、`sort`、`uniq`、`tee`、`hexdump`/`xxd`、`tree`、`df`、`whoami`、`hostname`、`id`、`env`/`export`/`unset`、`alias`/`unalias`、`history`、`which`、`man`、`free`、`top`、`cal`、`seq`、`expr`、`sleep`、`true`/`false`、`lsblk`、`ip`、`shutdown`。
- **硬件绑定授权、可选 AI Sandbox 与工业物联网底座**：
  - 保留硬件绑定 SHA-256 离线授权（`license` / `appliance`）、毫秒级 RAMFS 快照（`snap`）、能力位掩码沙箱与 Ring-3 配额熔断（`sandbox` / `SandboxPolicy`）及可选 `HTTP/1.1 :8080` API 端点（`tools/wmos_agent_sdk.py`）。
- **引导、架构与 Ring-3 用户态隔离**：
  - Limine v10 高半核 ELF64 引导（`0xffffffff80000000`），解析 HHDM、物理内存映射与线性帧缓冲。
  - **7 项 64 位 GDT / TSS / IDT / 8259 PIC / 100 Hz PIT**：配置 `KERNEL_CS`/`KERNEL_DS`/`USER_DS (0x1B)`/`USER_CS (0x23)` 与独立 16 KiB `TSS_RSP0_STACK`、`DOUBLE_FAULT_STACK`（IST1）；CPL=3 异常捕获与内核隔离恢复。
  - **`syscall`/`sysret` ABI 与 ELF64 加载器**：编程 `IA32_EFER.SCE` / `STAR` / `LSTAR` / `FMASK`，支持 `SYS_WRITE (1)`、`SYS_GETPID (20)`、`SYS_EXIT (60)`、`SYS_UPTIME (96)`；通过 `UserAddressSpace` 隔离加载静态 `ET_EXEC` `x86_64` ELF64 并内置 `/disk/bin/hello.elf`（`exec /disk/bin/hello.elf` 或 `sandbox run <file> [max_syscalls]`）。
  - **COM1 + COM2 双串口、CMOS RTC & ACPI 电源管理**：COM1 (`0x3F8`) 输出内核日志，COM2 (`0x2F8`, `115200 8N1`) 联动外部 ESP32-S3 MCU；支持 `rtc` 读取、`reboot` 与 ACPI `shutdown`。
  - **RTOS 任务优先级与看门狗自检（`task/mod.rs`）**：运行 3 个 16 KiB 栈内核任务（`desktop-ui [CRIT]`、`sys-monitor [NORM]`、`idle-worker [IDLE]`），内置 `wdt_kick()` / `wdt_stats()` 喂狗监控。
- **内存管理、存储、SHA-256 OTA 与工业物联网**：
  - **PMM / VMM / Kernel Heap**：4 KiB 位图 PMM（最高 4 GiB）、4 级页表 VMM（`USER_ACCESSIBLE`、独立 `UserAddressSpace`、`WRITE_THROUGH`/`CACHE_DISABLE`）与 `0xFFFF_A000_0000_0000` 合并式全局堆。
  - **PCI + AHCI SATA DMA + GPT FAT32 `/disk/` 持久化与 Kiosk 只读锁**：扫描 PCI 总线 `0..=7`，读写 SATA 磁盘根目录 `/disk/<8.3>` 文件（`/disk/boot` 与 `/disk/EFI` 受写保护），支持 `kiosk ro on|off` 运行期只读保护。
  - **纯 Rust SHA-256 & HTTP OTA 验签引擎（`crypto/sha256.rs` & `ota/mod.rs`）**：提供 `#![no_std]` FIPS 180-4 SHA-256 与 `ota pull <ip> <port> <path> <dest>` 自动验签落盘。
  - **Intel e1000 NIC + IPv4/ARP/DHCP/ICMP/UDP/TCP/HTTP/MQTT/Modbus-TCP**：支持 e1000 DMA 收发环、`DHCP` 租约、`http_get_body`（`128 KiB` 上限）、MQTT 3.1.1 QoS-0 `PUBLISH` 以及 **Modbus/TCP FC `0x03` / FC `0x06`**。
  - **IoT 设备中心与 Fleet 数字标牌（`iot/mod.rs` & `iot/fleet.rs`）**：内置 4 类设备链路（`lamp` HTTP、`ac` MQTT、`plug` UDP、`mcu` COM2 UART）与远程标牌同步 `fleet sync`。
- **双缓冲 9 窗口个人桌面与 Mac/Linux POSIX 兼容终端**：
  - **可插拔 UI 外壳与多主题**：默认加载 `macOS Desktop`（`Dark`/`Light`/`Ocean`/`Amber`），支持 `ui use <macos|classic|terminal|kiosk>`、菜单栏 `UI` 菜单、`Settings` 应用或 `F2` 一键切换，全屏 Kiosk 按 `ESC` 返回。
  - **`Terminal`（兼容 Mac / Linux 常用命令 + 包管理 + 管道/重定向 + Tab 补全，共 `91` 条命令）**：
    - POSIX 文件、目录与废纸篓：`pwd`、`cd`、`ls [-l|-a|-la] [path]`、`mkdir [-p]`、`rmdir`、`cp`、`mv`、`rm [-r]`、`trash <list|put|move|restore|empty>`、`touch`、`cat`、`write`、`append`、`head`、`tail`、`wc`、`grep [-i|-n]`、`find`、`diff`、`sort`、`uniq`、`tee`、`hexdump`/`xxd`、`tree`、`stat`、`sha256`、`df`
    - macOS 应用、软件包与桌面集成：`brew`、`pkg`、`installer`、`sw_vers`、`uname [-a]`、`neofetch`、`ui [list|info|use <id>]`、`defaults [read|write]`、`theme <dark|light|ocean|amber>`、`spotlight`、`open <monitor|term|finder|notes|calc|paint|store|settings|iot|.app|file>`、`pbcopy`、`pbpaste`、`kiosk <start|stop|ro on|ro off>`
    - 系统与环境：`help`、`man`、`which`、`info`、`about`、`whoami`、`hostname`、`id`、`env`、`export`、`unset`、`alias`、`unalias`、`history`、`mem`、`free`、`date`、`uptime`、`cal`、`ps`、`top`、`wdt`、`lspci`、`disks`、`lsblk`、`sleep`、`true`、`false`、`seq`、`expr`、`echo`、`clear`、`reboot`、`poweroff`/`shutdown`
    - 可选网络、IoT 与沙箱服务：`httpd [status|start|stop]`、`ifconfig`、`ip`、`dhcp`、`ipset`、`ping`、`udp`、`http`、`mqtt`、`modbus`、`mcu`、`iot`、`ota`、`fleet`、`license`、`appliance`、`snap`、`sandbox`、`exec`

---

## 目录结构

```text
.
├── .github/workflows/build.yml   # GitHub Actions 自动构建、打包、QEMU 双模式验证、8 项产物上传与 Release
├── .gitattributes                # 强制 *.sh 脚本使用 LF 行尾
├── .gitignore                    # 忽略构建产物、Limine 缓存及临时镜像
├── AGENTS.md                     # 仓库工程约束与文档同步维护规范
├── README.md                     # 项目说明、11 章课程导航与运行指南
├── rust-toolchain.toml           # 锁定 Rust stable + x86_64-unknown-none 目标
├── boot/
│   └── limine.conf               # Limine v10 引导配置（指向 boot():/boot/wmos-kernel）
├── docs/
│   ├── DESIGN.md                 # 代码核验版系统设计与架构文档
│   ├── CHANGELOG.md              # 版本与变更追踪日志
│   ├── COMMERCIAL.md             # 工业/物联网商业化应用方案
│   ├── HARDWARE_KIT.md           # ESP32-S3 实机实验套件 BOM 与接线指南
│   ├── APPLIANCE_AND_SANDBOX.md  # 垂直设备授权与 AI Agent 沙箱 API/SDK 文档
│   └── book/                     # 11 章实战课程手册（README.md + 01..11）
├── firmware/
│   └── esp32_wmos_node/
│       └── esp32_wmos_node.ino   # ESP32-S3 COM2 UART + HTTP/MQTT/Modbus 配套节点固件
├── tools/
│   └── wmos_agent_sdk.py         # 纯标准库 Python 3 AI Agent 沙箱客户端与 --smoke-test 套件
├── scripts/
│   ├── build-images.sh           # 编译 hello.elf 并生成 ISO / RAW / QCOW2 / VMDK / VHD 与 SHA256SUMS.txt
│   └── verify-qemu.sh            # 无头 QEMU BIOS + UEFI（Boot #1 全功能 + Boot #2 hostfwd Python SDK）验证
├── user/
│   └── hello.S                   # Ring-3 x86_64 汇编示例程序（链接打包为 /bin/hello.elf）
└── kernel/
    ├── .cargo/config.toml        # x86_64-unknown-none 静态内核编译参数
    ├── Cargo.toml                # wmos-kernel crate 配置（依赖 limine 0.5）
    ├── build.rs                  # 传入 linker-x86_64.ld 链接脚本
    ├── linker-x86_64.ld          # 高半核 (0xffffffff80000000) ELF64 链接脚本
    └── src/
        ├── main.rs               # kmain 初始化（pkg/license/sandbox/httpd/sha256/fleet）、wdt_kick 与主循环
        ├── boot_info.rs          # BootSummary / FramebufferInfo 引导信息抽象
        ├── license/mod.rs        # 硬件绑定 SHA-256 离线授权与 ApplianceMode 状态机
        ├── sandbox/mod.rs        # RAMFS 快照、能力位掩码、不可变审计与 JSON-RPC 调度
        ├── crypto/               # FIPS 180-4 SHA-256 实现（mod.rs、sha256.rs）
        ├── ota/mod.rs            # HTTP + SHA-256 自验签 OTA 下载与落盘引擎
        ├── pkg/mod.rs            # macOS .app 捆绑包（Info.plist）软件商店目录、install/remove/launch 与 /disk/apps.cfg 持久化
        ├── shell.rs              # Mac/Linux POSIX 终端（管道/重定向/目录/brew/pkg/installer/trash/91 条命令与 9 应用）
        ├── task/mod.rs           # 3 任务优先级调度器、global_asm! 上下文切换与软件看门狗
        ├── user/                 # Ring-3 ELF64 校验与 SandboxPolicy 隔离执行器（mod.rs、elf.rs）
        ├── net/                  # IPv4/ARP/DHCP/ICMP/UDP/TCP/HTTP/MQTT/Modbus + 按需启停 httpd :8080
        ├── iot/                  # IoT 设备控制总线与 Fleet 远程标牌同步（mod.rs、fleet.rs）
        ├── fs/                   # 统一文件系统（RAMFS 树形目录与快照 + fat32.rs 读写与只读锁）
        ├── arch/                 # x86_64 架构支持（cpu、io、serial COM1+COM2、gdt、pic、pit、rtc、idt、syscall 配额）
        ├── mem/                  # 内存管理（pmm 位图、vmm 4 级页表/用户空间、heap 全局分配器）
        ├── drivers/              # 设备驱动（pci、ahci SATA DMA、e1000 NIC DMA、ps2、keyboard、mouse）
        └── gfx/                  # 可插拔 UI 外壳（plugin.rs: macOS/Classic/Terminal/Kiosk）、主题色板、9 应用与双缓冲桌面
```

---

## 从 GitHub Releases 直接下载

无需配置本地构建环境，直接前往仓库 Releases 页面即可下载已通过 QEMU BIOS/UEFI、SATA 持久化、硬件授权持久化、HTTP `:8080` Python Agent SDK 实时冒烟、Modbus/TCP、SHA-256 OTA、Fleet/Kiosk 与 Ring-3 ELF64 全量验证的正式版本镜像：

- **Releases 页面**：https://github.com/wmsir/wmos/releases
- **每次 `v*` 标签自动随附 8 项资产**：
  - `wmos.iso`（Hybrid BIOS + UEFI 可引导 ISO，内置 `/bin/hello.elf`）
  - `wmos.img`（64 MiB GPT RAW 镜像，含 `::/bin/hello.elf`）
  - `wmos.qcow2` / `wmos.vmdk` / `wmos.vhd`（QEMU / VMware / VirtualBox 磁盘镜像）
  - `SHA256SUMS.txt`（全部镜像 SHA-256 校验文件）
  - `boot-preview.png`（UEFI 桌面模式 IoT Hub 验证截图）
  - `kiosk-preview.png`（UEFI 全屏 Kiosk / Appliance 数字标牌验证截图）

推送带注释版本标签即可自动触发构建、校验与 Release 发布（仅在 `verify-qemu.sh` 全部通过后上传）：

```bash
git tag -a vX.Y.Z -m "Release WMOS vX.Y.Z" && git push origin vX.Y.Z
```

---

## 下载 GitHub Actions 构建产物

每次推送到 `https://github.com/wmsir/wmos` 的 `main` 分支都会自动触发 **Build and Verify WMOS** 工作流，执行编译、镜像打包、QEMU Legacy BIOS / UEFI 双阶段交互验证以及针对运行中 QEMU 虚拟机的实时 `tools/wmos_agent_sdk.py --smoke-test`：

1. 打开仓库页面：https://github.com/wmsir/wmos/actions
2. 选择最近一次绿色的 **Build and Verify WMOS** 运行记录；
3. 在页面底部的 **Artifacts** 区域下载：
   - **`wmos-images`**：包含以下全部镜像与校验文件：
     - `wmos.iso` — Hybrid BIOS + UEFI 可引导光盘镜像（内置 `/bin/hello.elf`）
     - `wmos.img` — 64 MiB GPT（`ef02` BIOS Boot + `ef00` FAT32 ESP）原始磁盘镜像（内置 `::/bin/hello.elf`）
     - `wmos.qcow2` — QEMU / KVM 推荐镜像
     - `wmos.vmdk` — VMware 虚拟磁盘镜像
     - `wmos.vhd` — VirtualBox / Hyper-V 固定大小虚拟磁盘镜像
     - `SHA256SUMS.txt` — 所有镜像的 SHA-256 校验值
   - **`wmos-ci-logs-and-preview`**：包含 CI 验证日志与实时截图：
     - `qemu-bios.log` — QEMU Legacy BIOS 串口启动日志（含 `[wmos] httpd standby (personal mode)`、`[wmos] ui plugin=macos`）
     - `qemu-uefi.log` — QEMU UEFI (OVMF) + AHCI SATA + e1000 + COM2 MCU 全流程交互验证日志（覆盖 POSIX/macOS 命令、UI 插件热切换、`license`/`appliance`/`snap`/`sandbox`/`httpd` 及 IoT/Modbus/OTA/Fleet/Kiosk）
     - `boot-preview.png` — UEFI macOS 风格个人桌面实时截图
     - `kiosk-preview.png` — UEFI 全屏 Kiosk 数字标牌实时截图

---

## 本地运行镜像指南

### 1. QEMU（推荐）

#### 运行 `.iso` + 挂载 SATA FAT32 磁盘、Intel e1000 网卡与 COM2 MCU（UEFI OVMF 模式）
```bash
# Linux（固件路径常见为 /usr/share/OVMF/OVMF_CODE_4M.fd 或 /usr/share/OVMF/OVMF_CODE.fd）
qemu-system-x86_64 -M q35 -m 256M \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -cdrom wmos.iso -drive file=wmos.img,format=raw \
  -netdev user,id=n0,hostfwd=tcp:127.0.0.1:18080-:8080 -device e1000,netdev=n0 \
  -vga std -serial stdio -serial unix:/tmp/wmos-mcu.sock,server,nowait
```

#### 运行 Python AI Agent SDK（`tools/wmos_agent_sdk.py`）
```bash
# 在另一个终端直接连入上面 hostfwd 暴露的 HTTP/1.1 :8080 API 端点
python3 tools/wmos_agent_sdk.py --url http://127.0.0.1:18080 --smoke-test
```

#### 运行 `.iso`（Legacy BIOS 模式）
```bash
qemu-system-x86_64 -M q35 -m 256M -cdrom wmos.iso -boot d -serial stdio
```

#### 运行 `.img` / `.qcow2` 磁盘镜像
```bash
# RAW 磁盘镜像（自带 GPT FAT32 分区，可直接在系统内挂载并持久读写根目录 /disk/<8.3>）
qemu-system-x86_64 -M q35 -m 256M -drive file=wmos.img,format=raw -serial stdio

# QCOW2 磁盘镜像（BIOS 或配合上方 OVMF 参数以 UEFI 启动）
qemu-system-x86_64 -M q35 -m 256M -drive file=wmos.qcow2,format=qcow2 -serial stdio
```

### 2. VirtualBox

- **方式 A（使用 `wmos.iso`）**：
  1. 新建虚拟机，类型选择 `Other`，版本选择 `Other/Unknown (64-bit)`，内存分配 `256 MB` 以上；
  2. 在 **设置 -> 存储** 中将 `wmos.iso` 挂载到光驱；若同时挂载 `wmos.vhd` 到 SATA 控制器，可在系统内通过 `WMOS Files` 或 `/disk/` 浏览磁盘文件；
  3. BIOS 与 EFI 模式均支持（可在 **设置 -> 系统 -> 启用 EFI** 切换）。
- **方式 B（使用 `wmos.vhd`）**：
  1. 新建虚拟机时选择 **使用已有的虚拟硬盘文件**，选中 `wmos.vhd`（推荐挂载在 AHCI SATA 控制器下）；
  2. 如需 UEFI 启动，勾选 **设置 -> 系统 -> 启用 EFI (仅限特殊操作系统)**。

### 3. VMware Workstation / Player / Fusion

- **方式 A（使用 `wmos.iso`）**：
  1. 创建新虚拟机（选择“稍后安装操作系统”），客户机类型选 `Other -> Other 64-bit`；
  2. 在虚拟机设置中将 CD/DVD 指向 `wmos.iso` 并启动。
- **方式 B（使用 `wmos.vmdk`）**：
  1. 创建自定义虚拟机，在“选择磁盘”步骤选择 **使用现有虚拟磁盘**（建议选 SATA 控制器），指定 `wmos.vmdk`；
  2. 在 **虚拟机设置 -> 选项 -> 高级** 中可自由选择 **BIOS** 或 **UEFI** 固件类型。

---

## 本地构建与验证（Linux / WSL2）

```bash
# 安装依赖（Ubuntu / Debian）
sudo apt-get update && sudo apt-get install -y \
  xorriso mtools gdisk qemu-utils qemu-system-x86 ovmf build-essential python3

# 添加裸机编译目标并编译内核
rustup target add x86_64-unknown-none
(cd kernel && cargo build --release)

# 打包镜像并运行 QEMU 双模式与 SATA 磁盘交互验证
chmod +x scripts/build-images.sh scripts/verify-qemu.sh
./scripts/build-images.sh
./scripts/verify-qemu.sh
```

---

## 配套 11 章实战课程与 ESP32-S3 硬件实验套件

- **11 章源码级教材**：阅读 [docs/book/README.md](docs/book/README.md)，从 Limine 引导、GDT/IDT/PIC、物理/虚拟内存、双缓冲桌面、AHCI + FAT32、调度器与看门狗、e1000/TCP/MQTT/Modbus、Ring-3 ELF64、ESP32-S3 联调、SHA-256 OTA + Kiosk 标牌终端一路实战到第 11 章硬件绑定授权与 AI Agent 安全沙箱运行时。
- **垂直设备与 AI 沙箱方案**：完整商业授权分级、能力位掩码、HTTP `:8080` API 与 Python SDK 接入文档见 [docs/APPLIANCE_AND_SANDBOX.md](docs/APPLIANCE_AND_SANDBOX.md)。
- **ESP32-S3 硬件实验**：参考 [docs/HARDWARE_KIT.md](docs/HARDWARE_KIT.md) 采购与接线，并将 [firmware/esp32_wmos_node/esp32_wmos_node.ino](firmware/esp32_wmos_node/esp32_wmos_node.ino) 烧录至 ESP32-S3，即可通过 COM2 UART 或 Wi-Fi 与真机运行的 WMOS 联动。
- **商业化落地蓝图**：工业 PLC 网关、无人值守数字标牌与高校操作系统实验箱规划见 [docs/COMMERCIAL.md](docs/COMMERCIAL.md)。
