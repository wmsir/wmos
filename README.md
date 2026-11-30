# WMOS (`v6.0.0`) — x86_64 Rust Micro-OS

基于 Rust (`#![no_std]`, 100% Stable, `alloc`) 与 Limine 引导协议构建的独立 `x86_64` 微内核实时桌面与物联网操作系统，集成了 PCI 总线枚举、AHCI SATA DMA 读写驱动、GPT FAT32 `/disk/<8.3>` 持久化与 Kiosk 只读写保护、Intel e1000 网卡 DMA 驱动、IPv4/ARP/DHCP/ICMP/UDP/TCP/HTTP/MQTT/Modbus-TCP 全协议栈、FIPS 180-4 SHA-256 与自验签 HTTP OTA 升级、COM2 外设 MCU UART 驱动与 ESP32-S3 实机固件、RTOS 任务优先级与看门狗、`WMOS IoT Hub` 与全屏 Kiosk 数字标牌看板、Ring-3 用户态隔离（`syscall`/`sysret` 与 ELF64 加载器）、10 章开源内核实战教材以及无头 QEMU BIOS/UEFI 全自动 CI 验证与 8 项 Release 资产发布。

GitHub 仓库：`https://github.com/wmsir/wmos`

---

## 文档、课程与维护规范

> **强制同步原则**：任何代码、配置、脚本或 CI 工作流变更，**必须在同一次提交中同步更新文档**，确保文档与实现 100% 一致。

- **[docs/DESIGN.md](docs/DESIGN.md)** — 完整系统架构、内存/MMIO 映射、启动时序与串口契约、SHA-256/OTA/Modbus/RTOS WDT/Kiosk/Ring-3/GUI 子系统设计、镜像构建及 QEMU 校验体系
- **[docs/CHANGELOG.md](docs/CHANGELOG.md)** — 版本里程碑与每次变更的代码级追踪记录
- **[docs/book/README.md](docs/book/README.md)** — 10 章《从零用 Rust 写一个能控物联网与工业设备的 64 位操作系统》实战课程总目录（[第 1 章](docs/book/01-boot-and-ci.md) 至 [第 10 章](docs/book/10-iot-ota-kiosk.md)）
- **[docs/HARDWARE_KIT.md](docs/HARDWARE_KIT.md)** — ESP32-S3 实机实验硬件套件 BOM 清单、串口/网络接线与联调说明（配套固件：[firmware/esp32_wmos_node/esp32_wmos_node.ino](firmware/esp32_wmos_node/esp32_wmos_node.ino)）
- **[docs/COMMERCIAL.md](docs/COMMERCIAL.md)** — 工业边缘控制、数字标牌终端与教学实训套件商业化落地蓝图
- **[AGENTS.md](AGENTS.md)** — 强制文档同步规则、Rust Stable `#![no_std]` 内核约束与 `.sh` 纯 LF 行尾规范

---

## 核心特性（`v6.0.0`）

- **引导、架构与 Ring-3 用户态隔离**：
  - Limine v10 高半核 ELF64 引导（`0xffffffff80000000`），解析 HHDM、物理内存映射与线性帧缓冲。
  - **7 项 64 位 GDT / TSS / IDT / 8259 PIC / 100 Hz PIT**：配置 `KERNEL_CS`/`KERNEL_DS`/`USER_DS (0x1B)`/`USER_CS (0x23)` 与独立 16 KiB `TSS_RSP0_STACK`、`DOUBLE_FAULT_STACK`（IST1）；CPL=3 异常捕获与内核隔离恢复。
  - **`syscall`/`sysret` ABI 与 ELF64 加载器**：编程 `IA32_EFER.SCE` / `STAR` / `LSTAR` / `FMASK`，支持 `SYS_WRITE (1)`、`SYS_GETPID (20)`、`SYS_EXIT (60)`、`SYS_UPTIME (96)`；通过 `UserAddressSpace` 隔离加载静态 `ET_EXEC` `x86_64` ELF64 并内置示例程序 `/disk/bin/hello.elf`（`exec /disk/bin/hello.elf`）。
  - **COM1 + COM2 双串口、CMOS RTC & ACPI 电源管理**：COM1 (`0x3F8`) 输出内核日志，COM2 (`0x2F8`, `115200 8N1`) 支持面向外部 MCU（如 ESP32-S3）的双向行命令通信；读取 `0x70`/`0x71` 实时时钟；支持 PS/2 `reboot` 与 ACPI I/O 端口 `shutdown`。
  - **RTOS 任务优先级与看门狗自检（`task/mod.rs`）**：基于 `global_asm!` `switch_context` 运行 3 个 16 KiB 栈内核任务（`desktop-ui [CRIT]`、`sys-monitor [NORM]`、`idle-worker [IDLE]`），内置 `wdt_kick()` / `wdt_stats()` 喂狗监控（`wdt` 命令可实时查询）。
- **内存管理、存储、SHA-256 OTA 与工业物联网**：
  - **PMM / VMM / Kernel Heap**：4 KiB 位图 PMM（最高 4 GiB）、4 级页表 VMM（支持 `USER_ACCESSIBLE`、独立 `UserAddressSpace` 与 `WRITE_THROUGH` / `CACHE_DISABLE` MMIO 映射）与 `0xFFFF_A000_0000_0000` 合并式全局堆。
  - **PCI + AHCI SATA DMA + GPT FAT32 `/disk/` 持久化与 Kiosk 只读锁**：扫描 PCI 总线 `0..=7`，通过 AHCI `IDENTIFY`、`READ_DMA_EXT`、`WRITE_DMA_EXT` 与 `FLUSH_CACHE_EXT` 读写 SATA 磁盘；支持根目录 `/disk/<8.3>` 文件持久化（`/disk/boot` 与 `/disk/EFI` 子目录受写保护），支持 `kiosk ro on|off` 运行期只读保护（阻止 `write`/`append`/`touch`/`rm`）。
  - **纯 Rust SHA-256 & HTTP OTA 验签引擎（`crypto/sha256.rs` & `ota/mod.rs`）**：提供 `#![no_std]` FIPS 180-4 SHA-256 摘要（开机自检 `[wmos] sha256 self-test ok`）与 `ota pull <ip> <port> <path> <dest>` 自动下载二进制与 `<path>.sha256` 校验并落盘 `/disk/<dest>`（可直接 `exec /disk/otaapp.elf` 执行）。
  - **Intel e1000 NIC + IPv4/ARP/DHCP/ICMP/UDP/TCP/HTTP/MQTT/Modbus-TCP**：支持 Intel `0x100E`/`0x10D3`/`0x100F`/`0x1004` 网卡 16 槽 DMA 收发环、`DHCP` 自动租约、`http_get_body`（`128 KiB` 上限）、MQTT 3.1.1 QoS-0 `PUBLISH` 以及 **Modbus/TCP FC `0x03` 读保持寄存器 / FC `0x06` 写单寄存器**。
  - **IoT 设备中心与 Fleet 数字标牌（`iot/mod.rs` & `iot/fleet.rs`）**：内置 4 类异构设备链路（`lamp` HTTP、`ac` MQTT、`plug` UDP、`mcu` COM2 UART）与远程公告同步 `fleet sync <ip> <port> <path>`。
- **双缓冲 6 窗口桌面、全屏 Kiosk 看板与 38 命令终端**：
  - **6 窗口、3 主题与 10 项 Start 菜单**：支持 `Dark` / `Ocean` / `Amber` 主题、6 窗口（`System Info`、`WMOS Terminal`、`WMOS Paint`、`WMOS Notepad`、`WMOS Files`、`WMOS IoT Hub`）、新增 Start 菜单 `Kiosk Signage` 与全屏 Kiosk 数字标牌视图（展示 `DISK RO`/`DISK RW` 徽章、2x 放大时钟、Fleet 公告及 NET/WDT/IoT 状态栏，`ESC` 返回桌面）。
  - **`WMOS Terminal`（38 条命令 + 历史 + Tab 补全）**：
    - 系统、调度与硬件：`help`、`info`、`mem`、`date`、`uptime`、`lspci`、`ps`、`wdt`、`disks`、`theme <dark|ocean|amber>`、`reboot`、`poweroff`
    - 网络、Modbus 与 IoT：`ifconfig`、`dhcp`、`ipset <ip> <gw>`、`ping [ip]`、`udp <ip> <port> <msg>`、`http <ip> <port> <path>`、`mqtt <ip> <port> <topic> <msg>`、`modbus <read|write> <ip> <port> <unit> <addr> <cnt|val>`、`mcu <cmd>`、`iot list|toggle <id>|set <id> <ip> <port>`
    - 存储、加密、OTA 与标牌：`ls [/disk]`、`cat <file>`、`write <file> <text>`、`append <file> <text>`、`touch <file>`、`rm <file>`、`stat <file>`、`sha256 <file>`、`ota pull <ip> <port> <path> <dest>`、`fleet sync <ip> <port> <path>`、`kiosk <start|stop|ro on|ro off>`
    - 用户态与工具：`exec <path>`、`open <info|term|paint|notepad|files|iot>`、`open notepad <file>`、`echo <text>`、`clear`、`about`

---

## 目录结构

```text
.
├── .github/workflows/build.yml   # GitHub Actions 自动构建、打包、QEMU 双模式验证、8 项产物上传与 Release
├── .gitattributes                # 强制 *.sh 脚本使用 LF 行尾
├── .gitignore                    # 忽略构建产物、Limine 缓存及临时镜像
├── AGENTS.md                     # 仓库工程约束与文档同步维护规范
├── README.md                     # 项目说明、10 章课程导航与运行指南
├── rust-toolchain.toml           # 锁定 Rust stable + x86_64-unknown-none 目标
├── boot/
│   └── limine.conf               # Limine v10 引导配置（指向 boot():/boot/wmos-kernel）
├── docs/
│   ├── DESIGN.md                 # 代码核验版系统设计与架构文档
│   ├── CHANGELOG.md              # 版本与变更追踪日志
│   ├── COMMERCIAL.md             # 产品化与商业应用方案
│   ├── HARDWARE_KIT.md           # ESP32-S3 实机实验套件 BOM 与接线指南
│   └── book/                     # 10 章实战课程手册（README.md + 01..10）
├── firmware/
│   └── esp32_wmos_node/
│       └── esp32_wmos_node.ino   # ESP32-S3 COM2 UART + HTTP/MQTT/Modbus 配套节点固件
├── scripts/
│   ├── build-images.sh           # 编译 hello.elf 并生成 ISO / RAW / QCOW2 / VMDK / VHD 与 SHA256SUMS.txt
│   └── verify-qemu.sh            # 无头 QEMU BIOS + UEFI（SATA/Modbus/OTA/Fleet/Kiosk/Ring-3）断言与双截图导出
├── user/
│   └── hello.S                   # Ring-3 x86_64 汇编示例程序（链接打包为 /bin/hello.elf）
└── kernel/
    ├── .cargo/config.toml        # x86_64-unknown-none 静态内核编译参数
    ├── Cargo.toml                # wmos-kernel crate 配置（依赖 limine 0.5）
    ├── build.rs                  # 传入 linker-x86_64.ld 链接脚本
    ├── linker-x86_64.ld          # 高半核 (0xffffffff80000000) ELF64 链接脚本
    └── src/
        ├── main.rs               # kmain 初始化、sha256_self_test/fleet::init、wdt_kick 与主循环
        ├── boot_info.rs          # BootSummary / FramebufferInfo 引导信息抽象
        ├── crypto/               # FIPS 180-4 SHA-256 实现（mod.rs、sha256.rs）
        ├── ota/mod.rs            # HTTP + SHA-256 自验签 OTA 下载与落盘引擎
        ├── shell.rs              # WMOS Terminal（38 条命令、历史记录、/disk/ Tab 补全）
        ├── task/mod.rs           # 3 任务优先级调度器、global_asm! 上下文切换与软件看门狗
        ├── user/                 # Ring-3 ELF64 校验与隔离执行器（mod.rs、elf.rs）
        ├── net/                  # IPv4/ARP/DHCP/ICMP/UDP/TCP/HTTP/MQTT/Modbus-TCP（mod.rs、tcp.rs）
        ├── iot/                  # IoT 设备控制总线与 Fleet 远程标牌同步（mod.rs、fleet.rs）
        ├── fs/                   # 统一文件系统（RAMFS + fat32.rs 读写与 Kiosk 只读写保护）
        ├── arch/                 # x86_64 架构支持（cpu、io、serial COM1+COM2、gdt、pic、pit、rtc、idt、syscall）
        ├── mem/                  # 内存管理（pmm 位图、vmm 4 级页表/用户空间、heap 全局分配器）
        ├── drivers/              # 设备驱动（pci、ahci SATA DMA、e1000 NIC DMA、ps2、keyboard、mouse）
        └── gfx/                  # 字体、主题色板、双缓冲 Framebuffer、Kiosk 全屏看板、Apps 与桌面管理
```

---

## 从 GitHub Releases 直接下载

无需配置本地构建环境，直接前往仓库 Releases 页面即可下载已通过 QEMU BIOS/UEFI、SATA 持久化、Modbus/TCP、SHA-256 验签 OTA、Fleet/Kiosk 标牌、IoT 全协议栈与 Ring-3 ELF64 全量验证的正式版本镜像：

- **Releases 页面**：https://github.com/wmsir/wmos/releases
- **每次 `v*` 标签自动随附 8 项资产**：
  - `wmos.iso`（Hybrid BIOS + UEFI 可引导 ISO，内置 `/bin/hello.elf`）
  - `wmos.img`（64 MiB GPT RAW 镜像，含 `::/bin/hello.elf`）
  - `wmos.qcow2` / `wmos.vmdk` / `wmos.vhd`（QEMU / VMware / VirtualBox 磁盘镜像）
  - `SHA256SUMS.txt`（全部镜像 SHA-256 校验文件）
  - `boot-preview.png`（UEFI 桌面模式 IoT Hub 验证截图）
  - `kiosk-preview.png`（UEFI 全屏 Kiosk 数字标牌 + 只读保护验证截图）

推送带注释版本标签即可自动触发构建、校验与 Release 发布（仅在 `verify-qemu.sh` 全部通过后上传）：

```bash
git tag -a vX.Y.Z -m "Release WMOS vX.Y.Z" && git push origin vX.Y.Z
```

---

## 下载 GitHub Actions 构建产物

每次推送到 `https://github.com/wmsir/wmos` 的 `main` 分支都会自动触发 **Build and Verify WMOS** 工作流，执行编译、镜像打包以及 QEMU Legacy BIOS / UEFI（含真实 SATA 盘 FAT32 写入、冷重启持久化、e1000 TCP/HTTP/MQTT/Modbus、OTA 验签、`exec /disk/otaapp.elf` 与 Fleet/Kiosk）交互验证：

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
     - `qemu-bios.log` — QEMU Legacy BIOS 串口启动日志（含 `[wmos] sha256 self-test ok`、`[wmos] syscall+ring3 ok`、`[wmos] com2 mcu uart ok`、`[wmos] iot hub ok`）
     - `qemu-uefi.log` — QEMU UEFI (OVMF) + AHCI SATA + e1000 + COM2 MCU 全流程交互验证日志（含 `dhcp`/`http`/`mqtt`/`modbus`/`ota pull`/`exec /disk/otaapp.elf`/`fleet sync`/`kiosk ro on`/`kiosk start`）
     - `boot-preview.png` — UEFI 桌面模式与 `WMOS IoT Hub` 实时截图
     - `kiosk-preview.png` — UEFI 全屏 Kiosk 数字标牌（含 `DISK RO` 状态徽章与同步后的 Fleet 公告）实时截图

---

## 本地运行镜像指南

### 1. QEMU（推荐）

#### 运行 `.iso` + 挂载 SATA FAT32 磁盘、Intel e1000 网卡与 COM2 MCU（UEFI OVMF 模式）
```bash
# Linux（固件路径常见为 /usr/share/OVMF/OVMF_CODE_4M.fd 或 /usr/share/OVMF/OVMF_CODE.fd）
qemu-system-x86_64 -M q35 -m 256M \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -cdrom wmos.iso -drive file=wmos.img,format=raw \
  -netdev user,id=net0 -device e1000,netdev=net0 \
  -vga std -serial stdio -serial unix:/tmp/wmos-mcu.sock,server,nowait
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

## 配套 10 章实战课程与 ESP32-S3 硬件实验套件

- **10 章源码级教材**：阅读 [docs/book/README.md](docs/book/README.md)，从 Limine 引导、GDT/IDT/PIC、物理/虚拟内存、双缓冲桌面、AHCI + FAT32、调度器与看门狗、e1000/TCP/MQTT/Modbus、Ring-3 ELF64 一路实战到 ESP32-S3 联调与 SHA-256 OTA + Kiosk 标牌终端。
- **ESP32-S3 硬件实验**：参考 [docs/HARDWARE_KIT.md](docs/HARDWARE_KIT.md) 采购与接线，并将 [firmware/esp32_wmos_node/esp32_wmos_node.ino](firmware/esp32_wmos_node/esp32_wmos_node.ino) 烧录至 ESP32-S3，即可通过 COM2 UART 或 Wi-Fi 与真机运行的 WMOS 联动。
- **商业化落地蓝图**：工业 PLC 网关、无人值守数字标牌与高校操作系统实验箱规划见 [docs/COMMERCIAL.md](docs/COMMERCIAL.md)。
