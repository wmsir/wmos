# WMOS (`v58.0.0`) 系统设计与架构文档

> 本文档严格对应仓库当前实现代码，所有地址、常数、数据结构、中断向量、串口标记与构建/验证流程均以实际源码为准。

---

## 1. 项目概览与工程定位

**WMOS**（crate `wmos-kernel` v0.1.0 + 原生 ARM64 crate `wmos-kernel-aarch64` + 跨架构共享库 `wmos-core` / 里程碑 `v58.0.0`）是一个基于 **Rust Stable (`#![no_std]`, `#![no_main]`, `edition = "2021"`)** 构建的独立 `x86_64` + **`aarch64` 双架构**多核微内核**全形态融合商用操作系统**（在 `v57.0.0` 基础上合入 **VMware / 实体机开箱自动联网：开机自动 DHCP、AMD PCnet32 (`vlance`) 真驱动与 Intel `e1000`/`e1000e` `RAL0.AV`/`EERD` 硬件加固**，内置 `284` 条 Shell 命令；物理世界边界见 [docs/BEYOND_V56_PHYSICAL_FRONTIER.md](BEYOND_V56_PHYSICAL_FRONTIER.md)）。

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

---

## 2. 系统总体分层架构

```mermaid
flowchart TD
    Boot["Limine v10 Bootloader\n(BIOS / UEFI)"] --> Entry["kmain\nkernel/src/main.rs"]
    Entry --> BootInfo["BootSummary / FramebufferInfo\nkernel/src/boot_info.rs"]
    Entry --> Arch["Arch Layer\ngdt / idt(IRQ0+APIC64/65/255) / acpi(MADT) / apic(LAPIC+IOAPIC) / smp(AP Pool) / syscall / serial(COM1+COM2) / pic / pit / rtc"]
    Entry --> Mem["Memory Layer\npmm / vmm (UserAddressSpace) / heap"]
    Entry --> Crypto["Crypto & Zero-Trust Auth Layer\nSHA-256/512 / Ed25519 / WebPKI CA / HMAC-HKDF-PBKDF2 / X25519 / ChaCha20-Poly1305 / AES-128-GCM / X.509 / auth"]
    Entry --> Drivers["Drivers Layer\npci / block(ahci+nvme+virtio_blk) / nic(e1000+e1000e+rtl8169+rtl8139+virtio_net) / xhci(USB 3.0 + HID Kbd/Mouse) / audio(Intel HDA/AC97) / ps2 / kbd / mouse"]
    Entry --> Installer["Bare-Metal Installer & Auditor\nkernel/src/installer.rs (GPT CRC32 + FAT32 ESP + hwcheck)"]
    Entry --> FS["Storage Layer\nRAMFS(Snapshot) + FAT32 Nested Subdirs & VFAT LFN /disk/ (kernel/src/fs/{mod,fat32}.rs)"]
    Entry --> Task["Preemptive RTOS Scheduler & WDT\nkernel/src/task/mod.rs (PIT IRQ0 Priority-Weighted Preempt + Watchdog)"]
    Entry --> Net["Network, TLS 1.3 & Chat/HTTP Layer\nARP / DHCP / DNS / ICMP / UDP(LAN QQ :19999) / TCP / RFC 8446 TLS 1.3 (HTTPS) / WAN QQ :19998 / Telnet / httpd :8080"]
    Entry --> License["License & Appliance Engine\nkernel/src/license/mod.rs"]
    Entry --> Sandbox["AI Agent Sandbox & Audit\nkernel/src/sandbox/mod.rs"]
    Entry --> IoT["IoT & Fleet Layer\nIoT Bus + Fleet Signage (kernel/src/iot/{mod,fleet}.rs)"]
    Entry --> OTA["OTA Engine\nHTTP + SHA-256 Verified (kernel/src/ota/mod.rs)"]
    Entry --> Pkg["App Bundle & Pkg Manager\n/Applications/*.app + /disk/apps.cfg (kernel/src/pkg/mod.rs)"]
    Entry --> User["Ring-3 Userland (SSE2 + Linux/musl ABI)\nELF64 Loader + TinyCC C99 + QuickJS ES2023 (kernel/src/user/{elf,cc,js,proc}.rs)"]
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
    Desktop --> FB["Double-Buffered 4K Glass Compositor & Universal Codec Plugins\nkernel/src/gfx/{fb,color,jpeg,gif,png,codec,media,icons}.rs (FFmpeg Ring-3 + MP4/MKV/WebM/HEVC/VP9/AAC/MP3/WebP)"]
    Desktop --> CJK["12x12 CJK Font (972 glyphs) + i18n + Pinyin IME\nkernel/src/gfx/{font,font_cjk,i18n,ime}.rs"]
    Desktop --> Wallpaper["4K Multi-Format Photo Wallpaper Engine\nkernel/src/gfx/wallpaper.rs (JPEG/PNG/GIF/BMP/TGA/PPM + /disk/wall.cfg)"]
    Desktop --> Shortcuts["Desktop Icons & .lnk/.desktop Shortcuts\nkernel/src/gfx/shortcuts.rs (/home/wmos/Desktop + /disk/desk.cfg)"]
    Desktop --> Plugin["Pluggable UI Shell Plugins\nkernel/src/gfx/plugin.rs (macOS 12-icon Dock/Classic/Terminal/Kiosk)"]
    Desktop --> Kiosk["Full-Screen Kiosk View\nkernel/src/gfx/kiosk.rs"]
    Desktop --> Apps["12 GUI Apps + Media Player + WMOS QQ + Chrome + Control Center + Launchpad\napps.rs & browser.rs & chat.rs & player.rs"]
    Desktop --> Shell["Cross-OS POSIX TerminalState\nkernel/src/shell.rs (152 cmds: hwcheck/install/device/mp3/music/cc/gcc/tcc/run/codec/play/media/mediainfo/ca/ota/lsusb/audio/spawn/jobs/proctest/lscpu/smp/sched/blktest/curl/https/tls/auth/js/qq/chrome)"]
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
| :--- | :--- |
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
| [tools/wmos_chat_relay.py](../tools/wmos_chat_relay.py) | 纯 Python 3 标准库 `WMOS QQ` 局域网 UDP `:19999` 发现/群聊节点 + 广域网 TCP `:19998` 多人中继服务端与跨平台 CLI 聊天客户端 |
| [scripts/build-images.sh](../scripts/build-images.sh) | 编译链接 `user/hello.S` 为 `dist/hello.elf`、从源码构建纯 `x86-64-v1` (SSE2-only) `musl-1.2.5` 与官方 FFmpeg 7.1 解码静态库，并交叉编译 QuickJS（`dist/qjs.elf`）、`proc_test.c`（`dist/proc_test.elf`）、`h264bsd`（`dist/h264dec.elf`）与 FFmpeg 全能解码插件（`dist/wmos_ffdec.elf`，均通过 `objdump` ISA 闸门），生成 11 份全格式示例媒体打入 `::/Media/` 与 `::/plugins/` 并打包 ISO/IMG/QCOW2/VMDK/VHD |
| [scripts/verify-qemu.sh](../scripts/verify-qemu.sh) | 无头 QEMU 6 阶段验证（BIOS + UEFI 4 核/iPadOS/iOS/MP3/TinyCC/FFmpeg/Ed25519 CA/QuickJS/QQ E2EE + 冷重启 SDK + Cloud VirtIO-Only + `640×960` 原生竖屏移动启动 + 裸机 PC USB HID/Realtek RTL8139/GPT 安装器与独立 NVMe UEFI 冷启动） |
| [tools/wmos_flash_usb.ps1](../tools/wmos_flash_usb.ps1) | Windows 安全 USB 启动盘写盘工具（仅允许 `BusType=USB` 非系统盘，含 GPT/SHA-256 校验与大写 `YES` 确认） |
| [docs/PC_INSTALL_GUIDE.md](PC_INSTALL_GUIDE.md) | 物理 Windows PC 实机 U 盘启动、BIOS 设置、`hwcheck` 硬件体检与硬盘实机安装指南 |
| [user/hello.S](../user/hello.S) | 独立 Ring-3 x86_64 AT&T 汇编用户程序（链接至 `0x400000` 并打包为 `/bin/hello.elf`） |
| [user/wmos_qjs.c](../user/wmos_qjs.c) | Ring-3 官方 `bellard/quickjs` ES2023 静态 `musl` 运行器（打包为 `/bin/qjs.elf`） |
| [user/wmos_mp4dec.c](../user/wmos_mp4dec.c) | Ring-3 ISO BMFF + `oneam/h264bsd` (ISO/IEC 14496-10 H.264/AVC Baseline) 静态 `musl` MP4/MOV/H264 解码器（打包为 `/bin/h264dec.elf`，输出 `WMV1` RGB888 帧包） |
| [user/wmos_ffdec.c](../user/wmos_ffdec.c) | Ring-3 官方 FFmpeg 7.1 (`libavformat`/`libavcodec`/`libswscale`/`libswresample`) 静态 `x86-64-v1` `musl` 全能解码插件（打包为 `/plugins/wmos_ffdec.elf`，支持 `--probe`/`--decode` 与 `WMV2` 音画一体输出） |
| [user/proc_test.c](../user/proc_test.c) | Ring-3 POSIX 多进程与管道实测程序（静态 `x86-64-v1` `musl` 打包为 `/bin/proc_test.elf`，实测 `pipe`/`dup`/`sched_yield`/`SYS_WMOS_SPAWN`/`waitpid`） |
| [kernel/Cargo.toml](../kernel/Cargo.toml) | `wmos-kernel` crate 元数据与 `limine = "0.5"` 依赖 |
| [kernel/.cargo/config.toml](../kernel/.cargo/config.toml) | 裸机目标与 `relocation-model=static`、`code-model=kernel` 编译参数 |
| [kernel/build.rs](../kernel/build.rs) | 传入 `-T kernel/linker-x86_64.ld` 链接参数并监听脚本变更 |
| [kernel/linker-x86_64.ld](../kernel/linker-x86_64.ld) | 高半核 ELF64 链接脚本（基址 `0xffffffff80000000`） |
| [kernel/src/main.rs](../kernel/src/main.rs) | `kmain` 初始化序列（`license::init`、`pkg::init`、`wallpaper::init`、`shortcuts::init`、`sandbox::init`、`httpd::init`、`sha256::self_test`、`wdt_kick`）与事件主循环 |
| [kernel/src/boot_info.rs](../kernel/src/boot_info.rs) | `BootSummary` 与 `FramebufferInfo` 引导信息契约 |
| [kernel/src/license/mod.rs](../kernel/src/license/mod.rs) | 硬件绑定 SHA-256 离线授权（`LicenseTier`、`ApplianceMode`、`generate_key`、`activate`、`/disk/license.key`） |
| [kernel/src/sandbox/mod.rs](../kernel/src/sandbox/mod.rs) | `CAP_*` 能力位掩码、RAMFS 快照（`snap_*`）、不可变审计日志与 JSON-RPC 调度 `handle_agent_json` |
| [kernel/src/auth/mod.rs](../kernel/src/auth/mod.rs) | 商业多用户认证、PBKDF2-HMAC-SHA256 口令存储（`/disk/users.cfg` 持久化）、RBAC 权限（`root`/`wmos`/动态用户）、Sequoia 锁屏状态与硬件 RTC 安全审计日志 |
| [kernel/src/crypto/mod.rs](../kernel/src/crypto/mod.rs) | 商业密码学子系统导出（`sha256`/`sha512`/`ed25519`/`rsa`/`p256`/`ca`/`hmac`/`x25519`/`chacha20`/`aes_gcm`/`x509`）、SHA-256 CTR `csprng_fill` 与开机全套 RFC/NIST 自检 `self_test_all` |
| [kernel/src/crypto/rsa.rs](../kernel/src/crypto/rsa.rs) | 纯 Rust `#![no_std]` RSA-2048/4096 64-bit CIOS 蒙哥马利模幂与 RFC 8017 RSASSA-PKCS1-v1_5 (`SHA-256`) + RSASSA-PSS (`SHA-256` / MGF1-SHA256) 验签及开机自检（`[wmos] crypto rsa selftest ok`） |
| [kernel/src/crypto/p256.rs](../kernel/src/crypto/p256.rs) | 纯 Rust `#![no_std]` NIST P-256 (`secp256r1` / `prime256v1`) 4-limb CIOS 蒙哥马利域与 Jacobian 射影坐标 ECDSA-SHA256 ASN.1 DER 验签及开机自检（`[wmos] crypto p256 selftest ok`） |
| [kernel/src/crypto/sha256.rs](../kernel/src/crypto/sha256.rs) | 纯 Rust `#![no_std]` FIPS 180-4 SHA-256 流式摘要实现（`pub struct Sha256`、`digest`、`hex`、`hex_of`、`self_test`） |
| [kernel/src/crypto/sha512.rs](../kernel/src/crypto/sha512.rs) | 纯 Rust `#![no_std]` FIPS 180-4 SHA-512 流式摘要与测试向量自检 |
| [kernel/src/crypto/ed25519.rs](../kernel/src/crypto/ed25519.rs) | 纯 Rust `#![no_std]` RFC 8032 Ed25519 数字签名（5-limb radix-$2^{51}$ GF($2^{255}-19$) 扭曲爱德华兹曲线 `public_key`/`sign`/`verify` 与 §7.1 官方向量自检） |
| [kernel/src/crypto/ca.rs](../kernel/src/crypto/ca.rs) | 商业 WebPKI 根 CA 信任库（内置 ISRG Root X1 / DigiCert Global Root G2 / GTS Root R1 / GlobalSign Root CA 与 `/disk/ca_roots.cfg` 企业自定义 CA）及多证书链 + Ed25519 验签 `verify_chain` |
| [kernel/src/crypto/hmac.rs](../kernel/src/crypto/hmac.rs) | RFC 2104 `hmac_sha256`、常量时间 `ct_eq`、RFC 5869 `hkdf_extract`/`hkdf_expand`、RFC 8446 `hkdf_expand_label` 与 RFC 2898 `pbkdf2_hmac_sha256` |
| [kernel/src/crypto/x25519.rs](../kernel/src/crypto/x25519.rs) | RFC 7748 常量时间 X25519 椭圆曲线密钥协商（GF($2^{255}-19$) 16-limb 整数蒙哥马利阶梯）与测试向量自检 |
| [kernel/src/crypto/chacha20.rs](../kernel/src/crypto/chacha20.rs) | RFC 8439 ChaCha20-Poly1305 AEAD 加解密（`seal`/`open`）与 §2.5.2 测试向量自检 |
| [kernel/src/crypto/aes_gcm.rs](../kernel/src/crypto/aes_gcm.rs) | NIST FIPS 197 AES-128 与 SP 800-38D AES-128-GCM AEAD 加解密（`seal`/`open`）与官方测试向量自检 |
| [kernel/src/crypto/x509.rs](../kernel/src/crypto/x509.rs) | ASN.1 DER X.509 证书解析器（提取 Subject/Issuer CN、SAN DNS、有效期、`TBSCertificate` 原文、SPKI 算法/Ed25519 公钥、`signatureValue` 与 SHA-256 指纹） |
| [kernel/src/ota/mod.rs](../kernel/src/ota/mod.rs) | 零信任自验签 HTTP OTA 引擎（SHA-256 + Ed25519 分离 `.sig` 签名校验、`/disk/ota_pub.key` 公钥配置与 `strict` 强制模式） |
| [kernel/src/pkg/mod.rs](../kernel/src/pkg/mod.rs) | 跨平台应用包管理器（`12` 款 `CATALOG` 应用含 `codec-ffmpeg`、`wmos-media`、`google-chrome` 与 `wmos-qq`、支持 `/Applications/<Name>.app` + `/usr/share/applications/<id>.desktop` + `/Program Files/Google/Chrome/chrome.exe`、`/disk/apps.cfg` 持久化与 `.deb`/`.dmg`/`.pkg`/`.desktop`/`.AppImage`/`.exe`/`.msi` 安装） |
| [kernel/src/shell.rs](../kernel/src/shell.rs) | 跨平台 POSIX `TerminalState`（`MAX_INPUT_LEN = 256`，管道/重定向/`codec`/`play`/`media`/`mediainfo`/`ffprobe`/`ca`/`ota`/`httpd auth\|token`/`qq e2ee`/`lsusb`/`audio`/`spawn`/`jobs`/`proctest`/`lscpu`/`smp`/`sched`/`blktest`/`curl`/`https`/`tls`/`auth`/`js` 共 `143` 条命令） |
| [kernel/src/task/mod.rs](../kernel/src/task/mod.rs) | 3 任务硬件定时器优先级抢占调度器（`TaskPriority::{Critical=60ms, Normal=30ms, Idle=10ms}`、`on_timer_irq`、`set_preempt_enabled`、`PreemptStats`）、`global_asm!` 上下文切换与软件看门狗（`WdtStats`、`wdt_kick`） |
| [kernel/src/user/mod.rs](../kernel/src/user/mod.rs) | 用户态子系统导出：`elf`、`js`、`proc` |
| [kernel/src/user/proc.rs](../kernel/src/user/proc.rs) | POSIX Ring-3 进程控制表（最多 `32` 项 `PID`/`PPID`/`UID`/`GID`/`CPU`/退出码/stdout，支持父子嵌套派生 `spawn_path_sync`、`wait_child` 与 `kill_pid`） |
| [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) | ELF64 `ET_EXEC` 加载器、`UserAddressSpace` 隔离、256 KiB 用户栈、Linux System V `argc`/`argv`/`envp`/`auxv` 栈构造与 `run_elf_for_pid` / `run_elf_with_io` / `run_elf_sandboxed` |
| [kernel/src/user/js.rs](../kernel/src/user/js.rs) | Ring-3 QuickJS ES2023 调度服务（加载 `/disk/bin/qjs.elf`，提供 `version`/`eval_expr`/`eval_file`/`eval_dom_script` 供终端与 Chrome 调用） |
| [kernel/src/net/mod.rs](../kernel/src/net/mod.rs) | `NetConfig`（含 `dns`/`dns_port`）、IPv4/ARP/DHCPv4（Option 6 DNS）/ICMP/UDP（含 `LAN_UDP_PORT = 19999` 分发）、共享 RFC-1035 DNS 解析器与按需放行的 `httpd::on_tcp_packet` (`:8080`) / `chat::on_wan_tcp_packet` 分发 |
| [kernel/src/net/chat.rs](../kernel/src/net/chat.rs) | 双模 QQ 聊天协议栈：局域网 UDP `:19999` 零配置广播发现/群聊/私聊 + 广域网事件驱动持久 TCP `:19998` 中继客户端（域名解析、在线好友表、未读计数、窗口震动与 `/disk/qq.cfg` 持久化） |
| [kernel/src/net/tcp.rs](../kernel/src/net/tcp.rs) | 同步 `TcpStream` 状态机（32 KiB 窗口 + `recv_exact` 流边界读取）、带真实 `Host:` 头的 `http_get_host`/`http_get_body_host`（`512 KiB` 上限）、RFC-854 `TelnetSession`/`telnet_exchange`、MQTT 3.1.1 与 Modbus/TCP（FC `0x03`/`0x06`） |
| [kernel/src/net/tls.rs](../kernel/src/net/tls.rs) | 原生 RFC 8446 TLS 1.3 客户端（`TlsStream`、`https_get_with_meta`、`inspect_endpoint`、Chunked 传输解码、3 跳重定向、`/disk/tlspins.cfg` SHA-256 证书指纹钉扎与 `NewSessionTicket` 透明兼容） |
| [kernel/src/net/httpd.rs](../kernel/src/net/httpd.rs) | 可选按需启停嵌入式 HTTP/1.1 `:8080` 服务器（个人模式默认 `ENABLED = false`；`httpd start` 开启） |
| [kernel/src/iot/mod.rs](../kernel/src/iot/mod.rs) | IoT 设备注册表与统一控制总线（`DeviceKind`、`SmartDevice`、`toggle`、`mcu_send`、`set_endpoint`） |
| [kernel/src/iot/fleet.rs](../kernel/src/iot/fleet.rs) | `FleetSignage` 远程数字标牌公告存储与 HTTP 同步（`init`、`snapshot`、`sync`） |
| [kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs) | 统一文件系统层：RAMFS 树形目录（`RAMDIRS`/`mkdir`/`rmdir`/`remove_tree`/`copy`/`rename`、`.Trash` 移入/还原/清空与快照钩子）、FAT32 `/disk/` 多层子目录与 VFAT LFN 持久化读写及 Kiosk 只读锁 |
| [kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs) | GPT (`EFI PART`, `ef00`) 与 FAT32 BPB/簇链/目录索引（`dirs` + `files`）、`mkdir_path`（自动写 `.`/`..` 项）、`write_path`/`delete_path` 自动 VFAT `0x0F` 长文件名（LFN）生成与回收驱动 |
| [kernel/src/arch/mod.rs](../kernel/src/arch/mod.rs) | 架构层导出：`acpi`、`apic`、`cpu`、`gdt`、`idt`、`io`、`pic`、`pit`、`rtc`、`serial`、`smp`、`syscall` |
| [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs) | ACPI RSDP（v1 RSDT / v2 XSDT）与 MADT（`"APIC"`）解析器，提取 CPU Local APIC、I/O APIC 与 IRQ 重映射（ISO）拓扑 |
| [kernel/src/arch/apic.rs](../kernel/src/arch/apic.rs) | xAPIC MMIO（`0xFFFF_B002_0000_0000`）本地控制器与 IOAPIC（`0xFFFF_B003_0000_0000`）探测、PIT 校准定时器、周期中断（Vector `64`）与硬件 IPI 发送（Vector `65`） |
| [kernel/src/arch/smp.rs](../kernel/src/arch/smp.rs) | Limine `MpResponse` 多核 AP 唤醒（最多 `MAX_CPUS = 16`）、CR3/GDT/IDT/APIC 同步、每核 `RUNQ_CAP = 8` 无锁 Per-CPU 运行队列与跨核 Work Stealing 引擎（`parallel_benchmark`、`run_per_cpu_runq_test`） |
| [kernel/src/arch/io.rs](../kernel/src/arch/io.rs) | 端口 I/O：`inb`、`outb`、`inw`、`outw`、`inl`、`outl` 与 `io_wait` |
| [kernel/src/arch/cpu.rs](../kernel/src/arch/cpu.rs) | `cli`、`sti`、`hlt`、`sti_and_hlt`、`halt_loop`、`rdtsc`、`read_cr3`、`invlpg`、`reboot`、`shutdown` |
| [kernel/src/arch/serial.rs](../kernel/src/arch/serial.rs) | COM1 (`0x3F8`) 内核串口日志与 COM2 (`0x2F8`) 115200 8N1 外部 MCU 行通信驱动 |
| [kernel/src/arch/gdt.rs](../kernel/src/arch/gdt.rs) | 7 项 64 位 GDT（含 `USER_DS`/`USER_CS`）、`Tss`、`TSS_RSP0_STACK`、`DOUBLE_FAULT_STACK`（IST1）与 AP 核心安全加载函数 `load_ap_gdt()` |
| [kernel/src/arch/pic.rs](../kernel/src/arch/pic.rs) | 双 8259 PIC 重映射（`0x20`/`0x28`）、IRQ 掩码配置与 `send_eoi` |
| [kernel/src/arch/pit.rs](../kernel/src/arch/pit.rs) | 8254 PIT 通道 0（100 Hz）全局滴答计数 |
| [kernel/src/arch/rtc.rs](../kernel/src/arch/rtc.rs) | CMOS (`0x70`/`0x71`) 实时时钟 `RtcDateTime` 读取、BCD/12h 解码与纯整数 `unix_timestamp()`（供 Ring-3 `clock_gettime`） |
| [kernel/src/arch/idt.rs](../kernel/src/arch/idt.rs) | 256 项 IDT、`global_asm!` 52 项中断桩（含 PIT IRQ0 抢占钩子及 APIC 向量 `64`/`65`/`255`）、`load_idtr()`、`isr_dispatch` 与 CPL=3 用户态异常隔离恢复 |
| [kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs) | Ring-3 FPU/SSE2 使能、4 层嵌套 32 KiB `SYSCALL_STACKS`、POSIX 管道（`pipe`/`pipe2`/`dup`/`dup2`）、父子嵌套进程派生与回收（`SYS_WMOS_SPAWN=450`/`wait4`/`kill`/`getppid`/`sched_yield`/`sched_getcpu`）及 ~45 项 Linux/`musl` 系统调用 |
| [kernel/src/mem/mod.rs](../kernel/src/mem/mod.rs) | 内存管理导出：`heap`、`pmm`、`vmm` |
| [kernel/src/mem/pmm.rs](../kernel/src/mem/pmm.rs) | 128 KiB 物理页帧位图分配器（最高 4 GiB）与 `PmmStats` |
| [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) | 4 级页表映射/解映射、`USER_ACCESSIBLE`、`UserAddressSpace` 隔离与自检 |
| [kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs) | `HEAP_START` 内核堆映射、`#[global_allocator]` 与自检 |
| [kernel/src/drivers/mod.rs](../kernel/src/drivers/mod.rs) | 设备驱动导出：`ahci`、`audio`、`block`、`e1000`、`keyboard`、`mouse`、`nic`、`nvme`、`pci`、`ps2`、`virtio`、`virtio_blk`、`virtio_net`、`xhci` |
| [kernel/src/drivers/xhci.rs](../kernel/src/drivers/xhci.rs) | PCIe USB 3.0 xHCI 主控制器驱动（`0xFFFF_B008_0000_0000`、DCBAA/Command Ring/Event Ring、`NO_OP` 校验、Root Hub 端口复位与 `ENABLE_SLOT`/`ADDRESS_DEVICE`/`GET_DESCRIPTOR` USB 设备枚举） |
| [kernel/src/drivers/audio.rs](../kernel/src/drivers/audio.rs) | Intel HD Audio（`0xFFFF_B009_0000_0000`、CORB/RIRB 动词传输、Codec/DAC/Pin 发现、48 kHz 16-bit 立体声 PCM BDL DMA 播放）与 AC97 音频驱动及软件混音器 |
| [kernel/src/drivers/pci.rs](../kernel/src/drivers/pci.rs) | PCI 配置空间（`0xCF8`/`0xCFC`）总线 `0..=7` 枚举、`read_u8`/`read_u16`/`read_bar64` 64 位 BAR 解析与 `enable_mem_and_bus_master` |
| [kernel/src/drivers/block.rs](../kernel/src/drivers/block.rs) | 统一商业块存储抽象层：自动探测 AHCI / NVMe 1.4 / VirtIO-Blk，择优挂载 GPT/FAT32 `/disk/` 并提供按总线 DMA 自检 `test_bus`（`blktest`） |
| [kernel/src/drivers/nic.rs](../kernel/src/drivers/nic.rs) | 统一商业以太网卡抽象层：自动路由 `net/` 至 Intel `e1000` 或云主机 `virtio-net` |
| [kernel/src/drivers/ahci.rs](../kernel/src/drivers/ahci.rs) | AHCI SATA 控制器 DMA 读写驱动（`IDENTIFY 0xEC`、`READ_DMA_EXT 0x25`、`WRITE_DMA_EXT 0x35`、`FLUSH_CACHE_EXT 0xEA`） |
| [kernel/src/drivers/nvme.rs](../kernel/src/drivers/nvme.rs) | PCIe NVMe 1.4 固态硬盘驱动（`0xFFFF_B004_0000_0000`、Admin Identify Controller/NS1、I/O SQ1/CQ1 与同步 DMA 读/写/刷盘） |
| [kernel/src/drivers/virtio.rs](../kernel/src/drivers/virtio.rs) | VirtIO 1.0 Modern PCI（`cap_id = 0x09`）MMIO 能力解析、特征协商与 Split Virtqueue 引擎 |
| [kernel/src/drivers/virtio_blk.rs](../kernel/src/drivers/virtio_blk.rs) | VirtIO 1.0 PCI 块存储驱动（`0x1AF4:0x1001/0x1042`，`0xFFFF_B005_0000_0000`，支持 DMA 读/写/Flush 与直接挂载云主机 FAT32） |
| [kernel/src/drivers/virtio_net.rs](../kernel/src/drivers/virtio_net.rs) | VirtIO 1.0 PCI 网络驱动（`0x1AF4:0x1000/0x1041`，`0xFFFF_B006_0000_0000`，12 字节 `virtio_net_hdr_v1` + 16 槽 RX/TX 环） |
| [kernel/src/drivers/e1000.rs](../kernel/src/drivers/e1000.rs) | Intel e1000/e1000e NIC DMA 驱动（MMIO 128 KiB、16 槽 RX/TX 环与 `NicInfo`） |
| [kernel/src/drivers/ps2.rs](../kernel/src/drivers/ps2.rs) | 8042 PS/2 双端口控制器初始化与 IntelliMouse 滚轮协议探测（`200/100/80` + `0xF2`） |
| [kernel/src/drivers/keyboard.rs](../kernel/src/drivers/keyboard.rs) | Set 1 + `0xE0` + `LEFT_CTRL` + `LEFT_ALT` 键盘扫描码解码（含 `F1..F5`/`Ctrl+Space`/`Alt+Tab`/`Home`/`End`/`Delete`/`Ctrl(u8)`）与 512 槽 SPSC 队列 |
| [kernel/src/drivers/mouse.rs](../kernel/src/drivers/mouse.rs) | IRQ12 3/4 字节 PS/2 IntelliMouse 包同步解码与原子坐标/滚轮增量状态 |
| [kernel/src/gfx/mod.rs](../kernel/src/gfx/mod.rs) | 图形层导出：`apps`、`browser`、`chat`、`clipboard`、`codec`、`color`、`desktop`、`fb`、`font`、`font_cjk`、`gif`、`i18n`、`icons`、`ime`、`jpeg`、`kiosk`、`media`、`player`、`plugin`、`png`、`shortcuts`、`ui`、`wallpaper` 及 `DesktopState` |
| [kernel/src/gfx/codec.rs](../kernel/src/gfx/codec.rs) | 可插拔多媒体编解码插件注册表（`CODEC_CATALOG` 4 套插件、ELF64/SHA-256 验签、`/disk/codecs.cfg` 持久化、本地/HTTP(S) 外部插件加载） |
| [kernel/src/gfx/media.rs](../kernel/src/gfx/media.rs) | 统一纯整数原生与插件多媒体引擎（ISO BMFF `avcC profile_idc`、Ring-3 `h264dec.elf` `WMV1` + FFmpeg 7.1 `wmos_ffdec.elf` `WMV2` 音画一体桥接、RIFF AVI/WAV、动态 GIF89a、WebP/渐进式 JPEG、缺插件 `MediaError::PluginRequired` 自动识别与全局媒体库扫描） |
| [kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs) | macOS Sequoia QuickTime + Photos 全能影音播放器 `MediaPlayerApp`（Dock #12，`724×444` 窗口、`202px` 媒体库、顶部 `[+装插件]`/`[全能插件]` 徽章、缺插件一键安装提示卡、照片 90° 旋转/设为壁纸、48 柱实时波形与 `tick()` 动画驱动） |
| [kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs) | 纯整数 `#![no_std]` macOS Chrome 风格 `WMOS MiniHTML v21.0` 浏览器（原生 RFC 8446 TLS 1.3 `https://` 绿锁徽章与证书卡 + Ring-3 QuickJS ES2023 `<script>` 执行、最多 4 标签带省略号防截断、自动聚焦全选 Omnibox、共享 DNS + HTTP/HTTPS 抓取与 4K 相片预览） |
| [kernel/src/gfx/chat.rs](../kernel/src/gfx/chat.rs) | QQ NT / macOS Sequoia 风格三栏聊天客户端 `ChatApp`（企鹅头像状态栏、局域网大厅/广域网广场/在线好友未读红点列表、蓝/灰圆角消息气泡、滚轮翻页、表情/震动工具栏、广域网服务器栏与独占键盘输入） |
| [kernel/src/gfx/clipboard.rs](../kernel/src/gfx/clipboard.rs) | IRQ 安全全局共享文本剪贴板（联动 `TextEdit` `Ctrl+C`/`Ctrl+V` 与 Shell `pbcopy`/`pbpaste`） |
| [kernel/src/gfx/color.rs](../kernel/src/gfx/color.rs) | RGBX/BGRX 打包/解包、`blend`/`lerp`/`lighten`/`darken`、Apple Sequoia 碳灰/瓷白 4 套主题（`Theme::{Dark, Light, Ocean, Amber}`）与黑底白边光标色常量 |
| [kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs) | 4K 双缓冲 RAM 帧缓存（`MAX_BACKBUFFER_PIXELS = 8_847_360` + 堆安全余量守护、`resolution_tier()`）、Alpha 混合、4×4 超采样抗锯齿、空心柔化阴影、2-Pass 毛玻璃模糊与定点双线性插值 |
| [kernel/src/gfx/font.rs](../kernel/src/gfx/font.rs) | 95 字符 `8x8` ASCII 字库及中英变宽测量（`char_width`/`text_width`） |
| [kernel/src/gfx/font_cjk.rs](../kernel/src/gfx/font_cjk.rs) | [tools/gen_cjk_font.ps1](../tools/gen_cjk_font.ps1) 自动生成的 `12x12` Unicode 汉字与中文标点二分查找点阵字库（`1,266` 字模，完整覆盖全套全局拼音词库与超级终端界面） |
| [kernel/src/gfx/gif.rs](../kernel/src/gfx/gif.rs) | 纯整数 `#![no_std]` GIF87a/GIF89a 单帧与多帧动态 LZW 解码器（支持 GCE 延迟/透明色/交错扫描行）及 `encode_gif_16` / `generate_demo_animated_gif()` / `self_test()` |
| [kernel/src/gfx/i18n.rs](../kernel/src/gfx/i18n.rs) | `zh_CN.UTF-8` / `en_US.UTF-8` 双语运行期切换与 `/disk/lang.cfg` 持久化 |
| [kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs) | 纯整数 Apple 风格光泽渐变 Squircle 像素图标库（12 大 Dock 应用含 4×4 超采样珊瑚紫 Media Player、4 色 Google Chrome 与红围巾企鹅 QQ、11 款商店软件、Macintosh HD、金属网格废纸篓、Aqua 文件夹与菜单栏微图标） |
| [kernel/src/gfx/ime.rs](../kernel/src/gfx/ime.rs) | 系统级全局 `#![no_std]` 中文拼音输入法引擎（76 组高频多字词组 + 350+ 全 A-Z 单音节 + 前缀联想 + 翻页候选，全应用及软键盘通用） |
| [kernel/src/gfx/jpeg.rs](../kernel/src/gfx/jpeg.rs) | 纯整数 `#![no_std]` Baseline DCT JPEG 编解码器（最高 `4096x4096`、`4:4:4`/`4:2:2`/`4:2:0`、`DRI`/`RST`、流式 MCU 降采样、DC 快速路径、`encode_jpeg_4k_from_grid` 与 `self_test()`） |
| [kernel/src/gfx/png.rs](../kernel/src/gfx/png.rs) | 纯整数 `#![no_std]` 流式双行重构 PNG 编解码器（支持至 `4096x4096` 4K RGBA 仅需 ~`32 KiB` 行缓冲，含 `IHDR`/`PLTE`/`IDAT`/`IEND`、DEFLATE 与 5 种滤波器） |
| [kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs) | 7 格式 4K 相片壁纸引擎（`.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm`）、默认 `3840x2160` `sequoia_4k.jpg` + `alpine_sunset.jpg` + `ocean_wave.gif`、动态 `target_dims_for`、全屏 `ScreenCache`、`render_preset_swatch` 与 `/disk/wall.cfg` 持久化 |
| [kernel/src/gfx/shortcuts.rs](../kernel/src/gfx/shortcuts.rs) | 4 个内置系统桌面图标（双语显示）+ `.lnk` / freedesktop `.desktop` 双向快捷方式解析与 `/disk/desk.cfg` 持久化 |
| [kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs) | 可插拔 6 套 UI 外壳注册表（`APP_COUNT = 12`、`UiPluginId::{MacOs, IpadOs, Ios, Classic, Terminal, Kiosk}`、macOS/iPadOS Dock 悬停浮起与毛玻璃名称气泡、iPadOS 台前调度交通灯缩略卡与 50/50↔65/35 分屏分隔抓手、iOS 18 灵动岛实时告警与第 1/2 页 SpringBoard/App 资源库） |
| [kernel/src/gfx/vkb.rs](../kernel/src/gfx/vkb.rs) | 苹果风格毛玻璃触控虚拟软键盘（QWERTY/`123` 符号/Shift/Del/Space/Return/Hide，实时注入 `KeyEvent` 并为 iOS 单应用自动避让高度） |
| [kernel/src/gfx/kiosk.rs](../kernel/src/gfx/kiosk.rs) | 全屏 Kiosk 数字标牌看板视图（`v28.0.0` 深色圆角柔和阴影玻璃卡片、`DISK RO`/`DISK RW` 胶囊徽章、2x 时钟与 Fleet 公告卡） |
| [kernel/src/gfx/ui.rs](../kernel/src/gfx/ui.rs) | `StackBuf<N>`、`Window::draw_themed`（`28px` 渐变高光标题栏、`12x12` 抗锯齿交通灯、多层柔影与右下角缩放手柄）与 `13x19` 黑底白边 macOS `CursorLayer` |
| [kernel/src/gfx/image_editor.rs](../kernel/src/gfx/image_editor.rs) | 纯整数 `#![no_std]` 图片打开与编辑工作室（`PaintApp`/`ImageEditorApp`）：多格式解码（含 `media::decode_path` 回退）、双线性降采样、8 种绘图/裁剪/吸管/BFS 填充工具、旋转/翻转/亮度/对比度/灰度/复古/反色/模糊/锐化、缩放/平移、12 步撤销重做、内置图片选择器与 PNG/BMP 导出 |
| [kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs) | 桌面应用：双语 Sequoia `Finder`（图片行支持 `Edit` 直达画板编辑）、`TextEdit`（拼音 IME）、`CalculatorApp`、重导出 `PaintApp`/`PaintAction`、`12` 款商店 `AppStoreApp`、苹果自适应 4 分类侧栏/顶栏卡片式 `SettingsApp`（外观形态/多端接力/声音显示/硬件装机）与 `IotApp` |
| [kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs) | `DesktopState` 12 窗口合成器（苹果多端接力 Continuity、通知中心与小组件抽屉、控制中心音量+亮度双滑块与触控工具行、触控可解锁毛玻璃锁屏、窄屏终端软换行 `collect_wrapped_terminal_rows`、自适应 Launchpad 与全局屏幕亮度调光） |

---

## 3. 内存空间与链接布局

### 3.1 高半核 ELF64 链接布局（`kernel/linker-x86_64.ld`）

- **目标格式与入口**：`OUTPUT_FORMAT(elf64-x86-64)`、`ENTRY(kmain)`。
- **高半核起始虚拟地址**：`. = 0xffffffff80000000;`（配合 `code-model=kernel` 处于高 2 GiB 地址空间）。
- **程序头 (`PHDRS`)**：3 个 `PT_LOAD` 段：`text`、页对齐后的 `rodata`、页对齐后的 `data`（含 `.bss` 和 `COMMON`）。
- **Limine 请求段保护**：在 `.data` 段中显式保留 `KEEP(*(.requests_start_marker))`、`KEEP(*(.requests))`、`KEEP(*(.requests_end_marker))`，并丢弃 `.eh_frame*` 与 `.note .note.*`。

### 3.2 Limine 请求、PMM、VMM、Heap 与 MMIO 虚拟地址布局

[kernel/src/main.rs](../kernel/src/main.rs) 注册 6 项 Limine 请求（`BASE_REVISION`、`FRAMEBUFFER_REQUEST`、`MEMORY_MAP_REQUEST`、`HHDM_REQUEST`、`RSDP_REQUEST`、`MP_REQUEST`），`BootSummary::from_limine` 统计 `usable_ram_bytes` 与 `total_ram_bytes`。

| 虚拟/物理地址空间 | 用途与容量参数 | 定义位置 |
| :--- | :--- | :--- |
| `0x0000_0000_0040_0000` .. `< 0x0000_7000_0000_0000` (`USER_ADDR_CEIL`) | Ring-3 用户态 ELF64 `PT_LOAD` / `brk` 与匿名 `mmap`（`USER_MMAP_BASE = 0x2000_0000`，动态上限 `32 MiB`）隔离映射区 | [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) |
| `0x0000_7FFF_F000_0000` .. `0x0000_7FFF_F004_0000` (`USER_STACK_BASE`, 64 页 = 256 KiB) | Ring-3 用户态隔离栈区（按 Linux System V AMD64 ABI 布置 `argc`/`argv`/`envp`/`auxv` 并 16 字节对齐） | [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) |
| `0x0000_0000_0010_0000` (`MIN_USABLE_PHYS`) .. `4 GiB` (`MAX_PHYS`) | PMM 4 KiB 页帧位图管理区（`[u64; 16384]` = 128 KiB，最多 `1_048_576` 帧，1 MiB 以下保留） | [kernel/src/mem/pmm.rs](../kernel/src/mem/pmm.rs) |
| `0xffff_8000_0000_0000` (HHDM 基址) | Limine 物理内存直映区，供 VMM 访问四级页表及 AHCI 访问物理 DMA 帧 | [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) |
| `0xffff_9000_0000_0000` (`TEST_BASE`, 最多扫描 4096 页) | VMM `self_test()` 动态映射/写入 `0x574D_4F53_CAFE_BABE`/解映射测试虚址段 | [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) |
| `0xffff_a000_0000_0000` (`HEAP_START`, 2 MiB .. 128 MiB) | 内核堆区（`MIN_PAGES = 512` .. `MAX_PAGES = 32768`，按 `free_frames / 3` 安全封顶，映射 `PRESENT \| WRITABLE`） | [kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs) |
| `0xffff_b000_0000_0000` (`AHCI_MMIO_VIRT`, 2 页 = 8 KiB) | AHCI HBA BAR5 寄存器映射区（`PRESENT \| WRITABLE \| WRITE_THROUGH \| CACHE_DISABLE`） | [kernel/src/drivers/ahci.rs](../kernel/src/drivers/ahci.rs) |
| `0xffff_b001_0000_0000` (`E1000_MMIO_VIRT`, 32 页 = 128 KiB) | Intel e1000 NIC BAR0 寄存器映射区（`PRESENT \| WRITABLE \| WRITE_THROUGH \| CACHE_DISABLE`） | [kernel/src/drivers/e1000.rs](../kernel/src/drivers/e1000.rs) |
| `0xffff_b002_0000_0000` (`LAPIC_MMIO_VIRT`, 1 页 = 4 KiB) | Local APIC（xAPIC）MMIO 寄存器映射区（默认物理基址 `0xFEE0_0000`，按 MADT/MSR 映射） | [kernel/src/arch/apic.rs](../kernel/src/arch/apic.rs) |
| `0xffff_b003_0000_0000` (`IOAPIC_MMIO_VIRT`, 1 页 = 4 KiB) | I/O APIC MMIO 寄存器映射区（探测最大重定向表项 `IOAPICVER`） | [kernel/src/arch/apic.rs](../kernel/src/arch/apic.rs) |
| `0xffff_b004_0000_0000` (`NVME_MMIO_VIRT`, 4 页 = 16 KiB) | PCIe NVMe 1.4 BAR0 寄存器及 Admin/I/O Doorbell 映射区 | [kernel/src/drivers/nvme.rs](../kernel/src/drivers/nvme.rs) |
| `0xffff_b005_0000_0000` (`VIRTIO_BLK_MMIO_VIRT`, 最高 16 页 = 64 KiB) | VirtIO 1.0 Modern PCI Block 能力配置与 Notify Doorbell 映射区 | [kernel/src/drivers/virtio_blk.rs](../kernel/src/drivers/virtio_blk.rs) |
| `0xffff_b006_0000_0000` (`VIRTIO_NET_MMIO_VIRT`, 最高 16 页 = 64 KiB) | VirtIO 1.0 Modern PCI Network 能力配置与 Notify Doorbell 映射区 | [kernel/src/drivers/virtio_net.rs](../kernel/src/drivers/virtio_net.rs) |
| `0xffff_b007_0000_0000` (`ACPI_SCRATCH_VIRT`, 临时最高 17 页 = 68 KiB) | ACPI RSDP/XSDT/RSDT/MADT 固件物理表临时安全映射读窗（读后即解映射并 `invlpg`） | [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs) |
| `0xffff_b008_0000_0000` (`XHCI_MMIO_VIRT`, 8 页 = 32 KiB) | PCIe USB 3.0 xHCI BAR0（Cap/Op/Ports/Runtime/Doorbell）寄存器映射区 | [kernel/src/drivers/xhci.rs](../kernel/src/drivers/xhci.rs) |
| `0xffff_b009_0000_0000` (`HDA_MMIO_VIRT`, 4 页 = 16 KiB) | Intel HD Audio BAR0（GCAP/GCTL/CORB/RIRB/Output Stream Descriptor）寄存器映射区 | [kernel/src/drivers/audio.rs](../kernel/src/drivers/audio.rs) |
| `0xffff_b00a_0000_0000` (`RTL8169_MMIO_VIRT`, 2 页 = 8 KiB) | Realtek RTL8168/8111/8169/8136/8125 PCIe 千兆网卡 BAR2/BAR0 寄存器映射区 | [kernel/src/drivers/rtl8169.rs](../kernel/src/drivers/rtl8169.rs) |
| `0xffff_ffff_8000_0000` | 内核 ELF64 高半核代码/只读数据/数据/BSS 映射基址 | [kernel/linker-x86_64.ld](../kernel/linker-x86_64.ld) |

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
    KMain->>KMain: "cli() + serial::init() -> [wmos] boot ok (v21.0.0)"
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
    KMain->>FS: "pkg::init() -> [wmos] pkg ok catalog=9 installed=<n>"
    KMain->>UI: "png/jpeg/gif self_test + wallpaper::init() + shortcuts::init()"
    KMain->>Sec: "sandbox::init() -> [wmos] sandbox ok"
    KMain->>Net: "net::httpd::init() -> [wmos] httpd standby (personal mode)"
    KMain->>IoT: "iot::init() + fleet::init() -> [wmos] iot hub ok devices=4"
    KMain->>Arch: "pit::init() + mouse::set_bounds + ps2::init() -> [wmos] pit+ps2 ok & mouse wheel=on|off"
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
| :--- | :--- | :--- |
| `[wmos] boot ok (v21.0.0)` | `main.rs` | COM1 初始化完成（BIOS/UEFI 必检前缀 `[wmos] boot ok`） |
| `[wmos] gdt+tss ok` | `main.rs` | 64 位 GDT、TSS 与 IST1 双重错误栈加载完成（BIOS/UEFI 必检） |
| `[wmos] idt+pic ok` | `main.rs` | 双 8259 PIC 重映射与 256 项 IDT 加载完成（BIOS/UEFI 必检） |
| `[wmos] syscall+ring3 ok` | `main.rs` | 7 项 GDT（含 Ring-3 段）及 `SYSCALL`/`SYSRET` MSR 配置完成（BIOS/UEFI 必检） |
| `[wmos] fpu+sse2 ring3 ok` | `main.rs` | Ring-3 硬件 x87 FPU + SSE2（`CR0`/`CR4.OSFXSR`/`OSXMMEXCPT`）就绪（BIOS/UEFI 必检） |
| `[wmos] com2 mcu uart ok` | `main.rs` | COM2 (`0x2F8`, 115200 8N1) 外部 MCU 串口通道初始化完成（BIOS/UEFI 必检） |
| `[wmos] pmm ok free=<n> total=<n> frames` | `main.rs` | PMM 位图初始化完成（BIOS/UEFI 必检前缀 `[wmos] pmm ok`） |
| `[wmos] vmm self-test ok` | `main.rs` | VMM 4 级页表自检通过（BIOS/UEFI 必检） |
| `[wmos] heap ok size=<kib> KiB` | `main.rs` | 内核堆映射与自由链表初始化完成（BIOS/UEFI 必检前缀 `[wmos] heap ok`） |
| `[wmos] heap self-test ok` | `main.rs` | `Box`/`Vec`/`String` 分配与合并释放自检通过（BIOS/UEFI 必检） |
| `[wmos] acpi madt ok cpus=<n> ioapics=<m> lapic=<hex>` | `main.rs` | ACPI RSDP/XSDT/MADT 解析成功（BIOS/UEFI 必检前缀 `[wmos] acpi madt ok`） |
| `[wmos] apic ok id=<id> ver=<hex> ioapic_entries=<n>` | `main.rs` | BSP Local APIC 映射激活与 I/O APIC 探测完成（BIOS/UEFI 必检前缀 `[wmos] apic ok`） |
| `[wmos] sha256 self-test ok` | `main.rs` | 纯 Rust FIPS 180-4 SHA-256 标准向量 `"abc"` 摘要自检通过（BIOS/UEFI 必检） |
| `[wmos] crypto tls13 selftest ok` | `main.rs` | HMAC/HKDF/PBKDF2/X25519/ChaCha20-Poly1305/AES-128-GCM 全套 RFC/NIST 向量自检通过（BIOS/UEFI 必检） |
| `[wmos] rtc ok YYYY-MM-DD HH:MM:SS` | `main.rs` | CMOS RTC 首次一致读取成功（BIOS/UEFI 必检前缀 `[wmos] rtc ok`） |
| `[wmos] fs ok files=<n> bytes=<b>` | `main.rs` | RAMFS 预置文件加载及自检通过（BIOS/UEFI 必检前缀 `[wmos] fs ok`） |
| `[wmos] pci ok devices=<n>` | `main.rs` | PCI 总线 `0..=7` 枚举完成（BIOS/UEFI 必检前缀 `[wmos] pci ok`） |
| `[wmos] ahci ok disks=<0\|1> model=<m> sectors=<s>` | `main.rs` | AHCI 探测与 `IDENTIFY` 完成（BIOS/UEFI 必检前缀 `[wmos] ahci ok`；Boot #1 必检 `disks=1`，VirtIO-Only 必检 `disks=0`） |
| `[wmos] nvme ok ver=<maj>.<min> model=<m> sectors=<s> lba_bytes=<b>` | `main.rs` | PCIe NVMe 1.4 控制器与 NS1 就绪（Boot #1 挂 NVMe 时必检） |
| `[wmos] virtio-blk ok sectors=<s> flush=<bool>` | `main.rs` | VirtIO 1.0 Modern PCI 块设备就绪（Boot #1 与 Boot #4 云主机必检） |
| `[wmos] disk fat32 ok files=<n> bus=<ahci\|nvme\|virtio-blk>` | `main.rs` | 经统一块层自动择优挂载 `/disk/` FAT32（Boot #1 `bus=ahci`，Boot #4 `bus=virtio-blk`） |
| `[wmos] virtio-net ok mac=<mac>` | `main.rs` | VirtIO 1.0 Modern PCI 网卡就绪（Boot #4 云主机必检） |
| `[wmos] smp ok cpus=<on>/<tot> bsp=<id> apic_20ms=<t>` | `main.rs` | Limine MP 多核 AP 唤醒与 Local APIC 定时器校准完成（BIOS/UEFI 必检前缀 `[wmos] smp ok`；Boot #1 必检 `4/4`，Boot #4 必检 `2/2`） |
| `[wmos] sched preempt ok` | `main.rs` | PIT IRQ0 硬件定时器优先级抢占式调度开启（BIOS/UEFI 必检） |
| `[wmos] xhci ok ver=<maj>.<min> ports=<p> noop=<bool> devices=<d>` / `[wmos] usb device ok port=<p> slot=<s> vid=<v> pid=<p>` | `main.rs` | PCIe USB 3.0 xHCI 初始化、`NO_OP` 环校验及 USB 设备描述符枚举（UEFI Boot #1 必检 `noop=true devices=2`） |
| `[wmos] audio <intel-hda\|ac97> ok codec=<hex> dac=<n> pin=<n>` / `[wmos] audio play ok kind=<k> freq=<f> bytes=<b> vol=<v>` | `main.rs` / `shell.rs` | Intel HDA/AC97 音频控制器 CORB/RIRB 探测及 48 kHz 立体声 PCM DMA 播放标记（UEFI Boot #1 必检） |
| `[wmos] lscpu online=<on>/<tot> ioapics=<n>` / `[wmos] smp bench ok` / `[wmos] smp runq ok cpus=<c> jobs=16` / `[wmos] proctest ok pid=<p> exit=0` / `[wmos] proc spawn pid=<p> exit=0` / `[wmos] lsusb devices=<n>` / `[wmos] blktest <bus> ok` / `[wmos] sched status preempt=<bool>` | `shell.rs` | 多核拓扑、IPI 跑分、Per-CPU 工作窃取、Ring-3 POSIX 管道与父子派生、USB 枚举、音频播放、存储 DMA 验证与抢占统计标记（Boot #1/#4 必检） |
| `[wmos] sched ok tasks=<n>` | `main.rs` | 3 任务 RTOS 调度器初始化且至少完成 2 次上下文切换（BIOS/UEFI 必检前缀 `[wmos] sched ok`） |
| `[wmos] license ok hw=<12HEX> tier=<COM\|PRO\|ENT>` | `license/mod.rs` | 硬件指纹授权引擎初始化并加载 `/disk/license.key`（BIOS/UEFI 必检前缀 `[wmos] license ok`；Boot #2 必检 `tier=PRO`） |
| `[wmos] sandbox ok` | `main.rs` | AI Agent 安全沙箱初始化并采集 `"base"` RAMFS 基线快照（BIOS/UEFI 必检） |
| `[wmos] httpd standby (personal mode)` | `main.rs` | 个人模式默认不监听 HTTP `:8080` 后端（BIOS/UEFI 必检） |
| `[wmos] qq ok uin=<uin> lan_port=19999` | `net/chat.rs` | `WMOS QQ` 聊天子系统初始化并派生硬件 UIN / 恢复 `/disk/qq.cfg`（BIOS/UEFI 必检前缀 `[wmos] qq ok uin=`） |
| `[wmos] qq lan scan sent` / `qq lan peer` / `qq lan send` / `qq lan recv` | `net/chat.rs` | 局域网 UDP `:19999` 节点发现、群聊/私聊收发（UEFI Boot #1 必检） |
| `[wmos] qq wan connected` / `qq wan welcome` / `qq wan send` / `qq wan recv` | `net/chat.rs` | 广域网持久 TCP `:19998` 域名连接、在线好友表与实时群聊/私聊收发（UEFI Boot #1 必检，含 GUI 键盘直输回归） |
| `[wmos] httpd started port=8080` / `[wmos] httpd stopped` | `httpd.rs` | 用户通过 `httpd start|stop` 或 `Settings` 按需启停可选 HTTP 服务器（Boot #2 SDK 联调必检 `started`） |
| `[wmos] ui plugin=<macos\|classic\|terminal\|kiosk>` | `desktop.rs` | 初始化或热切换可插拔桌面 UI 外壳（BIOS/UEFI 必检初始 `[wmos] ui plugin=macos`；Boot #1 覆盖多插件切换） |
| `[wmos] ui theme=<Dark\|Light\|Ocean\|Amber>` | `desktop.rs` | 切换外观主题色板（UEFI Boot #1 必检 `Light` 与 `Dark`） |
| `[wmos] e1000 ok mac=<mac>` / `[wmos] e1000 skipped` | `main.rs` | 检测到 Intel e1000/e1000e 并完成 MMIO 与收发环初始化（UEFI Boot #1 必检前缀 `[wmos] e1000 ok mac=`） |
| `[wmos] net ok ip=<ip> gw=<gw>` | `main.rs` | IPv4/ARP/ICMP/UDP/TCP 协议栈启动（UEFI Boot #1 必检前缀 `[wmos] net ok ip=10.0.2.15`） |
| `[wmos] iot hub ok devices=<n>` | `main.rs` | IoT 设备中心初始化完成（预置 4 台设备，BIOS/UEFI 必检前缀 `[wmos] iot hub ok`） |
| `[wmos] pit+ps2 ok` | `main.rs` | 100 Hz PIT 与 8042 PS/2 初始化完成（BIOS/UEFI 必检） |
| `[wmos] mouse wheel=<on\|off>` | `main.rs` | PS/2 IntelliMouse 滚轮探测结果（ID `3`/`4` 为 `on`，BIOS/UEFI 必检前缀 `[wmos] mouse wheel=`） |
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
| `[wmos] pkg ok catalog=<n> installed=<m>` | `pkg/mod.rs` | 跨平台包管理器初始化并从 `/disk/apps.cfg` 恢复已安装应用（BIOS/UEFI 必检前缀 `[wmos] pkg ok`；Boot #2 必检 `catalog=9 installed=5`） |
| `[wmos] png ok` | `main.rs` | 纯整数 PNG 编码->解码往返自检通过（BIOS/UEFI 必检） |
| `[wmos] jpeg ok` | `main.rs` | 纯整数 Baseline DCT JPEG 编码->解码往返自检通过（BIOS/UEFI 必检） |
| `[wmos] gif ok` | `main.rs` | 纯整数 GIF89a LZW 编码->解码往返自检通过（BIOS/UEFI 必检） |
| `[wmos] locale ok lang=<zh_CN.UTF-8\|en_US.UTF-8>` | `i18n.rs` | 双语区域初始化完成（默认 `zh_CN.UTF-8`，BIOS/UEFI 必检前缀 `[wmos] locale ok`） |
| `[wmos] locale set <zh_CN.UTF-8\|en_US.UTF-8>` | `i18n.rs` | 运行期切换系统语言并持久化 `/disk/lang.cfg` |
| `[wmos] pkg install <id> ok` / `fmt=<deb\|dmg\|pkg\|desktop\|appimage\|exe\|msi\|elf>` | `pkg/mod.rs` | 软件包安装并生成 `/Applications/<Name>.app/`、`/usr/share/applications/<id>.desktop` 及 Windows `/Program Files/` 兼容入口 |
| `[wmos] chrome fetch ok url=<url> bytes=<n>` | `browser.rs` | WMOS Chrome 通过共享 RFC-1035 DNS + e1000 TCP + 带 `Host:` 头 HTTP/1.0 成功拉取真实网页或相片载荷（UEFI Boot #1 必检） |
| `[wmos] chrome open url=<url>` | `desktop.rs` | 通过终端 `chrome <url>` / `open http://...` 导航并前置 Google Chrome 窗口 |
| `[wmos] window tile <left\|right\|full>` | `desktop.rs` | Sequoia 窗口左半屏/右半屏/全屏平铺完成 |
| `[wmos] launchpad <open\|close>` | `desktop.rs` | `F5` / 控制中心打开或关闭 Launchpad 全屏启动台 |
| `[wmos] pkg remove <id> ok` | `pkg/mod.rs` | 卸载 `.app` 捆绑包并同步更新 `/disk/apps.cfg` 成功 |
| `[wmos] pkg launch <id> ok` | `pkg/mod.rs` | 成功运行 `.app`（内置工具或 Ring-3 ELF64 二进制） |
| `[wmos] trash move <src> -> <dst>` | `fs/mod.rs` | 文件、目录或 `.app` 移入 `.Trash` 废纸篓并记录 `TRASH_ORIG` 原始父路径完成 |
| `[wmos] trash restore <base> -> <target>` | `fs/mod.rs` | 从 `.Trash` 按原路径/指定目标还原文件或目录成功 |
| `[wmos] trash empty count=<n>` | `fs/mod.rs` | 清空 `.Trash` 并释放 `<n>` 条项目 |
| `[wmos] wallpaper ok source=<src> (<w>x<h>)` | `wallpaper.rs` | 预置 4K JPEG/PNG/GIF/BMP 相片壁纸与 `/disk/wall.cfg` 持久化恢复完成（BIOS/UEFI 必检前缀 `[wmos] wallpaper ok`；Boot #2 必检 `source=home/wmos/Pictures/sequoia_4k.jpg`） |
| `[wmos] wallpaper set <src> (<w>x<h>)` / `gradient` | `wallpaper.rs` | 运行期设置图片壁纸或渐变壁纸并持久化 `/disk/wall.cfg` |
| `[wmos] wallpaper fit=<cover\|stretch\|tile>` | `wallpaper.rs` | 切换壁纸适配缩放模式并持久化 `/disk/wall.cfg` |
| `[wmos] shortcuts ok built_in=4 user=<n>` | `shortcuts.rs` | 桌面图标与 `/disk/desk.cfg` 用户快捷方式恢复完成（BIOS/UEFI 必检前缀 `[wmos] shortcuts ok`；Boot #2 必检 `built_in=4 user=3`） |
| `[wmos] shortcut add <id> -> <label>` / `remove <id>` | `shortcuts.rs` | 创建或移除桌面快捷方式（同步 `/home/wmos/Desktop/<id>.lnk` 与 `/disk/desk.cfg`） |
| `[wmos] desktop drop -> trash (<id>)` | `desktop.rs` | 左键拖拽用户快捷方式/桌面项落入 `Trash` 图标完成移除 |
| `[wmos] desktop show` / `[wmos] desktop restore` | `desktop.rs` | `F4`、顶栏 `[DT]` 或 `desktop show` 最小化窗口显示桌面/恢复窗口 |
| `[wmos] window switch -> <title>` | `desktop.rs` | `Alt+Tab` 快捷键切换前景活动窗口 |
| `[wmos] fs disk rm <norm> ok` | `fs/mod.rs` | `rm` 或 `FilesApp` 成功删除根目录 `/disk/<8.3>` FAT32 文件并释放簇链 |
| `[wmos] dhcp ok ip=<ip> gw=<gw>` | `shell.rs` | `dhcp` 成功完成 `DHCPDISCOVER`/`DHCPOFFER`/`DHCPREQUEST`/`DHCPACK` 租约获取 |
| `[wmos] http ok <ip>:<port><path>` | `shell.rs` | `http` 成功经 TCP/IPv4 发送 `HTTP/1.0 GET` 并收到响应 |
| `[wmos] mqtt ok <topic>=<msg>` | `shell.rs` | `mqtt` 成功完成 MQTT 3.1.1 `CONNECT`/`CONNACK`/QoS-0 `PUBLISH`/`DISCONNECT` |
| `[wmos] modbus read ok` | `shell.rs` | `modbus read` 成功完成 FC `0x03` 读保持寄存器（UEFI Boot #1 必检） |
| `[wmos] modbus write ok reg<addr>=<val>` | `shell.rs` | `modbus write` 成功完成 FC `0x06` 写单寄存器与回显校验（UEFI Boot #1 必检） |
| `[wmos] ota verified sha256=<hex> dest=<path> bytes=<n>` | `ota/mod.rs` | OTA 拉取 `<path>` 与 `<path>.sha256` 并通过 64 位 SHA-256 验签落盘（UEFI Boot #1 必检前缀） |
| `[wmos] fleet sync ok` | `iot/fleet.rs` | `fleet sync` 成功经 HTTP 更新 `FleetSignage` 公告内容（UEFI Boot #1 必检） |
| `[wmos] continuity handoff from=<old> to=<new> app=<app>` | `desktop.rs` | 苹果三端（`macos`/`ipados`/`ios`）热切换时触发 Continuity 多端无缝接力并联动灵动岛/通知中心（UEFI Boot #1 必检） |
| `[wmos] vkb open=<true\|false>` / `[wmos] vkb key ok` | `vkb.rs` | 触控虚拟软键盘展开/收起及真实 `KeyEvent` 触控按键注入（UEFI Boot #1 必检） |
| `[wmos] notif center open=<true\|false>` | `desktop.rs` | 苹果通知中心与小组件抽屉展开/收起（UEFI Boot #1 必检） |
| `[wmos] display brightness=<40..100>` | `desktop.rs` | 全局纯整数屏幕亮度调光生效（UEFI Boot #1 必检 `85` 与 `100`） |
| `[wmos] ios page=<1\|2>` | `desktop.rs` | iOS 18 主屏第 1 页 SpringBoard 与第 2 页 App 资源库切换（UEFI Boot #1 必检） |
| `[wmos] superdev ok id=<id> name=<n> udp=19996 tcp=19997` | `superdev.rs` | 鸿蒙式超级终端与隔空投送网络总线初始化完成（BIOS/UEFI 必检前缀 `[wmos] superdev ok id=`，总计 `44` 项必检启动标记） |
| `[wmos] superdev peer id=...` / `clip recv` / `clip send ok` / `drop send ok` / `drop recv ok` / `handoff send ok` / `hub open=<bool>` | `superdev.rs` / `desktop.rs` | 真实局域网多端发现、双向通用剪贴板同步、双向 TCP `:19997` 隔空投送文件、任务流转与超级终端雷达面板（UEFI Boot #1 全量必检） |
| `[wmos] ime enabled=<true\|false>` / `[wmos] ime test query=<q> matches=<n>` / `[wmos] ime commit len=<B>` | `ime.rs` / `shell.rs` | 系统级全局中文拼音输入法开关、多字词组检索测试与候选上屏（UEFI Boot #1 必检） |
| `[wmos] ios widget page=<0\|1\|2>` / `[wmos] ios edit=<true\|false>` / `[wmos] ios swipe page=<1\|2>` | `desktop.rs` | iOS 18 智能叠放小组件切换、主屏图标编辑重排与触摸滑动切页（UEFI Boot #1 必检） |
| `[wmos] kiosk ro=on` / `[wmos] kiosk ro=off` | `shell.rs` | 终端开启或关闭 FAT32 磁盘只读保护（UEFI Boot #1 必检 `[wmos] kiosk ro=on`） |
| `[wmos] kiosk mode=on` / `[wmos] kiosk mode=off` | `desktop.rs` | 进入或退出全屏 Kiosk 数字标牌看板视图（UEFI Boot #1 必检 `[wmos] kiosk mode=on`） |
| `[wmos] iot toggle <id> ok state=<on\|off>` | `iot/mod.rs` | IoT 设备成功通过对应传输通道切换状态 |
| `[wmos] mcu ok <reply>` | `iot/mod.rs` | COM2 UART MCU 成功返回一行应答 |
| `[wmos] ping <ip> ok` / `[wmos] ping host=<host> ip=<ip> ok` | `shell.rs` | `ping` 解析域名/URL/IPv4 并收到匹配 ICMP Echo Reply 后输出真实毫秒 RTT 与统计摘要（UEFI Boot #1 必检 IP 与域名双目标） |
| `[wmos] dns server=<ip>:<port>` | `shell.rs` | `dns <ip>[:port]` 切换当前 RFC-1035 DNS 服务器（UEFI Boot #1 必检 `10.0.2.2:15353`） |
| `[wmos] dns ok <domain> -> <ip>` | `shell.rs` | `nslookup` 通过 RFC-1035 UDP DNS 成功解析目标域名 IPv4 A 记录（UEFI Boot #1 必检 `wmos.test -> 10.0.2.2`） |
| `[wmos] telnet ok <host>:<port>` | `shell.rs` | `telnet` 成功建立 RFC-854 TCP 连接并完成 IAC 协商与收发（UEFI Boot #1 必检 `wmos.test:12323`） |
| `[wmos] udp sent <ip>:<port>` | `shell.rs` | `udp` 命令成功通过 `net::send_udp` 发送 UDP/IPv4 数据报 |
| `[wmos] user: <line>` | `syscall.rs` | Ring-3 用户程序通过 `SYS_WRITE` 输出的一行标准输出（UEFI Boot #1 必检） |
| `[wmos] user elf exit=<code>` | `elf.rs` | Ring-3 ELF64 进程退出并回收地址空间（UEFI Boot #1 必检经 OTA 下载验证后的 `exec /disk/otaapp.elf` 输出 `[wmos] user elf exit=0`） |
| `[wmos] qjs file ok path=<p> exit=0` / `[wmos] qjs eval ok exit=0` | `user/js.rs` | 终端 `js`/`qjs`/`node` 成功在硬件隔离 Ring-3 运行真实 QuickJS ES2023（UEFI Boot #1 必检） |
| `[wmos] chrome js ok exit=0 bytes=<n>` | `user/js.rs` | WMOS Chrome 自动提取网页内联 `<script>` 并经 Ring-3 QuickJS DOM 模式执行完成（UEFI Boot #1 必检） |
| `[wmos] crypto tls13 selftest ok` | `main.rs` | 开机通过 SHA-256、RFC 5869 HKDF、RFC 7748 X25519、RFC 8439 ChaCha20-Poly1305 与 NIST AES-128-GCM 全套向量自检（BIOS/UEFI 必检） |
| `[wmos] tls13 handshake ok host=<h> cipher=<c> cn=<cn> fp=<fp>` | `net/tls.rs` | 与远程服务器完成 RFC 8446 TLS 1.3 加密握手与 Finished MAC 校验（UEFI Boot #1 必检 `host=wmos.test`） |
| `[wmos] https get ok status=<s> url=<u> bytes=<n>` | `net/tls.rs` | 通过原生 TLS 1.3 隧道完成 HTTPS/1.1 请求与响应解密（UEFI Boot #1 必检 `status=200`） |
| `[wmos] chrome https ok url=<u> cipher=<c> bytes=<n>` | `browser.rs` | WMOS Chrome 原生直连 `https://` 完成 TLS 1.3 解密与页面渲染（UEFI Boot #1 必检） |
| `[wmos] fs disk mkdir <norm> ok` | `fs/mod.rs` | FAT32 成功创建嵌套子目录（支持 VFAT LFN 与 `.`/`..` 初始化；UEFI Boot #1 必检 `disk/projects`） |
| `[wmos] auth useradd <u> uid=<id> role=<r>` / `passwd` / `su` / `sudo` / `lock` / `unlock` | `auth/mod.rs` | 多用户 PBKDF2-HMAC-SHA256 账号管理、RBAC 提权审计与 Sequoia 锁屏解锁事件（UEFI Boot #1 必检） |
| `[wmos] user fault vec=<v> err=<e> rip=<r> cr2=<c> ops=<o>` | `idt.rs` | 捕获 CPL=3 用户态异常（含 `CR2` 与故障指令 8 字节）并隔离中止进程，不触发内核停机 |
| `[wmos] notepad saved <name> (<n> B)` | `apps.rs` | `Notepad` 保存文件到 RAMFS 或根目录 `/disk/<8.3>` FAT32 磁盘 |
| `[wmos] reboot requested` / `[wmos] poweroff requested` | `shell.rs` / `desktop.rs` | 触发重启或 ACPI 关机 |
| `[wmos] EXCEPTION vec=<v> err=<e> rip=<r> rsp=<s>` | `idt.rs` | 捕获 CPU 异常 `0..=31` 并停机（BIOS/UEFI 严禁出现） |
| `[wmos] PANIC: <info>` | `main.rs` | 内核发生 Rust Panic 并停机（BIOS/UEFI 严禁出现） |

---

## 5. 核心子系统详细设计

### 5.1 架构层、7 项 GDT 与快速系统调用（`kernel/src/arch/`）

- **COM1/COM2 双串口驱动（[serial.rs](../kernel/src/arch/serial.rs)）**：COM1 (`0x3F8`) 专用于内核启动/诊断串口输出；`com2_init()` 将 COM2 (`0x2F8`) 配置为 `115200 8N1` 与 14 字节 FIFO 并执行环回自检，提供 `com2_write_bytes(data)` 与 `com2_exchange_line(cmd, timeout_ticks)`（排空残留 RX `LSR_RX_READY (0x01)` 后写入换行命令并在 PIT 超时内协作等待最多 128 字节 MCU 响应行）。
- **16/32 位端口 I/O 与关机（[io.rs](../kernel/src/arch/io.rs), [cpu.rs](../kernel/src/arch/cpu.rs)）**：`inw`/`outw`/`inl`/`outl` 供 PCI 与 ACPI 端口访问；`cpu::shutdown()` 关中断后依次向 QEMU/Bochs/VirtualBox ACPI 关机端口写入 `outw(0x604, 0x2000)`、`outw(0xB004, 0x2000)`、`outw(0x4004, 0x3400)`，未立即断电则进入 `halt_loop()`。`sti_and_hlt()` 原子开中断休眠。
- **7 项 GDT/TSS 与用户态异常隔离（[gdt.rs](../kernel/src/arch/gdt.rs), [idt.rs](../kernel/src/arch/idt.rs)）**：
  - `GDT` 扩展至 7 项以契合 x86_64 `STAR`/`SYSRETQ` 选择子顺序：`0x00` Null、`0x08` `KERNEL_CS`、`0x10` `KERNEL_DS`、`0x18` User Data（`USER_DS = 0x1B`）、`0x20` User Code（`USER_CS = 0x23`）、`0x28`/`0x30` 16 字节 TSS；`tss.rsp[0]` 指向 16 KiB `TSS_RSP0_STACK` 栈顶，`tss.ist[0]` 指向 16 KiB `DOUBLE_FAULT_STACK` 栈顶。
  - 256 项 IDT + `global_asm!` 15 寄存器保存桩；`isr_dispatch` 对 `0..=31` 异常检测 `(frame.cs & 3) == 3`，若源于 CPL=3 用户态则打印 `[wmos] user fault vec=<v> err=<e> rip=<r> cr2=<c> ops=<o>` 并调用 `syscall::abort_user_from_fault(-1)` 隔离终止用户进程而不触发内核停机；8259 PIC 重映射 `0x20`/`0x28`（掩码 `0xF8`/`0xEF`）、100 Hz PIT（`11931`）、CMOS `0x70`/`0x71` 双读一致性 `RtcDateTime`。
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
- **Heap（[heap.rs](../kernel/src/mem/heap.rs)）**：映射 `2 MiB .. 128 MiB`（`MIN_PAGES = 512` .. `MAX_PAGES = 32768`，按可用物理页 `free_frames / 3` 安全封顶）于 `HEAP_START = 0xFFFF_A000_0000_0000`，`AllocHeader` 支持任意对齐无泄漏合并释放，可支撑 4K UHD `3840×2160` 双缓冲帧缓存（`33 MiB`）与 4K 相片解码缓存。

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

- **IPv4 基础、DHCPv4、共享 RFC-1035 DNS 与 UDP 交换（[net/mod.rs](../kernel/src/net/mod.rs)）**：
  - 默认 `NetConfig` 为 `10.0.2.15/24`、网关 `10.0.2.2`、DNS `10.0.2.3:53`；`set_config(ip, netmask, gateway)` 动态更新配置并清空 `ARP_CACHE_SIZE = 16` 缓存，`set_dns(dns, dns_port)` 更新当前 DNS 服务器；`poll()` 每轮排空最多 `16` 个以太网帧并自动响应入站 ARP/ICMP Echo。
  - `dhcp_acquire()` 经 UDP `68 -> 67` 广播（`0.0.0.0 -> 255.255.255.255`，`DHCP_XID = 0x574D_5635`，BOOTP Cookie `[99, 130, 83, 99]`）发送 `DHCPDISCOVER`（Option 53=`1`、Option 55=`[1, 3, 6]`），在 `200` PIT ticks 内接收 `DHCPOFFER`（解析 `yiaddr` 及 Option `1`/`3`/`6`/`54`），再发送 `DHCPREQUEST` 并等待 `DHCPACK`（Option 53=`5`）后自动应用 `set_config` 与 Option 6 DNS；支持通配接收发往端口 `68` 的 UDP 广播/单播响应。
  - `dns_resolve_via(host, dns_ip, dns_port)` 构造标准 RFC-1035 UDP A 记录查询并解析压缩指针应答；`dns_resolve(host)` 按 `cfg.dns -> 10.0.2.3:53 -> 1.1.1.1:53 -> 8.8.8.8:53` 依次回退解析（内置 `localhost` 与 `wmos-mac` 快速直返）；`resolve_host(raw)` 自动剥离 `http://`/`https://`/`telnet://`、路径、查询串与 `:port` 后统一返回 `(clean_host, ipv4, resolved_via_dns)`。
  - `ping(target_ip, seq)` 构造 `ICMP_ECHO_ID = 0x574D` 请求并返回真实毫秒 RTT（`elapsed_ticks.max(1) * 1000 / pit::HZ`）；`send_udp` 与 `udp_exchange(dst_ip, dst_port, payload, timeout_ticks)` 支持单向发送以及基于 `40000..=49999` 临时端口的请求-应答交换。
- **同步 TCP 状态机、HTTP/1.0（带 `Host:` 头）、RFC-854 Telnet、MQTT 3.1.1 与 Modbus/TCP（[net/tcp.rs](../kernel/src/net/tcp.rs)）**：
  - `TcpStream` 基于 `pseudo_header_checksum` 与 `send_ipv4_packet` 实现 `connect()`（`SYN` -> `SYN|ACK` -> `ACK`）、`send_all()`（`PSH|ACK` 分片与 `ACK` 确认）、`recv_until_close()` / `recv_some()` 与 `close()`（`FIN|ACK`），在等待报文期间转发非 TCP 帧至 `handle_non_tcp_frame` 以保持 ARP/ICMP 响应。
  - `http_get_host(host_header, dst_ip, port, path)` 与 `http_get_body_host(host_header, dst_ip, port, path)`（及旧兼容包装 `http_get`/`http_get_body`）发送带真实 `Host: <domain>` 与 `User-Agent: WMOS-Chrome/15.0` 的 `HTTP/1.0 GET`（`Connection: close`，`MAX_HTTP_BYTES = 512 * 1024`），支持多域名虚拟主机站点、OTA ELF64 及远程相片载荷。
  - **RFC-854 Telnet 会话引擎**：`TelnetSession::connect(host_label, dst_ip, dst_port)` 测量 TCP 3 次握手 RTT；`recv_text(wait_ticks)` 通过 `filter_telnet_iac` 过滤 `IAC (0xFF)` 协商字节并自动回复 `DO -> WONT` / `WILL -> DONT`、剥离 `SB..SE` 子协商；`send_line` 追加 `\r\n` 发送命令；`telnet_exchange` 封装单次探测/收发闭环；`TerminalState` 持有 `telnet: Option<TelnetSession>` 并在 `DesktopState::handle_tick` 轮询 `poll_telnet()` 实现实时 `telnet>` 交互提示符。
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

### 5.13 滚轮交互、窗口缩放、智能回收站、跨应用剪贴板与 `Alt+Tab`（`v11.0.0`）

- **PS/2 IntelliMouse 4 字节滚轮与 `Alt+Tab`（[ps2.rs](../kernel/src/drivers/ps2.rs), [mouse.rs](../kernel/src/drivers/mouse.rs), [keyboard.rs](../kernel/src/drivers/keyboard.rs)）**：
  - `ps2::init()` 向鼠标连续发送 `0xF3` + `200 / 100 / 80` 采样率激活序列并用 `0xF2` 查询设备 ID；若返回 `3` 或 `4` 则调用 `mouse::set_wheel_enabled(true)`，串口输出 `[wmos] mouse wheel=on|off`。IRQ12 根据包长同步读取 `3` 或 `4` 字节数据包，将有符号低 4 位滚轮位移累积至 `WHEEL_DELTA` 并经 `mouse::take_wheel()` 消费。
  - 键盘驱动新增 `LEFT_ALT`（`0x38`/`0xB8`）状态跟踪，按下 `Alt+Tab` 发送 `KeyEvent::AltTab`，驱动 `DesktopState::switch_next_window()` 循环前置下一个可见/最小化窗口并输出 `[wmos] window switch -> <title>`。
- **窗口角部拖拽缩放与滚轮滚动（[ui.rs](../kernel/src/gfx/ui.rs), [desktop.rs](../kernel/src/gfx/desktop.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `Window::draw_themed` 在活动窗口右下角绘制 3 点缩放抓手，`resize_handle_hit_test` 检测右下角热区；`DesktopState` 通过 `ResizeState` 在左键拖拽时实时缩放并刷新活动窗口。
  - `TerminalState` 新增 `scroll_back` / `scroll_by` 支持回看历史输出；`Finder` 支持 `scroll_by` 列表/网格滚轮滚动及 500ms 内双击打开目录/文件/`.app`。
- **智能回收站、拖入删除与全局剪贴板（[fs/mod.rs](../kernel/src/fs/mod.rs), [clipboard.rs](../kernel/src/gfx/clipboard.rs), [apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `fs::mod` 引入 `TRASH_ORIG` 映射记录原始父目录，支持对非系统目录及其子项整体移入/还原 `.Trash`；`restore_from_trash(name, "")` 自动回迁至原始目录并输出 `[wmos] trash restore <base> -> <target>`；`trash_count()` 返回 `.Trash` 实时项目数。
  - `DesktopState` 将非空回收站渲染为橙色桶体加红色计数角标，右键 `Trash` 图标弹出 `Empty Trash` 菜单；将用户桌面项或快捷方式左键拖至 `Trash` 图标直接移入回收站或卸载桌面快捷方式并打印 `[wmos] desktop drop -> trash (<id>)`。
  - 新增 IRQ 安全共享剪贴板 [clipboard.rs](../kernel/src/gfx/clipboard.rs)，打通 `TextEdit` 的 `Ctrl+C`/`Ctrl+V` 与终端 `pbcopy`/`pbpaste`。

### 5.14 中文渲染、拼音输入法、PNG 壁纸、Linux/macOS 双生态兼容与 Sequoia 控制中心（`v12.0.0`）

- **12×12 中文点阵、双语 i18n 与拼音 IME（[font_cjk.rs](../kernel/src/gfx/font_cjk.rs), [i18n.rs](../kernel/src/gfx/i18n.rs), [ime.rs](../kernel/src/gfx/ime.rs)）**：
  - 由 [tools/gen_cjk_font.ps1](../tools/gen_cjk_font.ps1) 扫描全部内核源码及常用中文 UI/系统字符生成 `887+` 个 `12×12` 单色点阵字模（按 Unicode 码点排序二分查找），`Framebuffer::draw_char`、`draw_str_clipped` 与 `draw_str_centered` 按 ASCII `8px` / 中文 `13px` 混合步进渲染；
  - `i18n.rs` 支持 `zh_CN.UTF-8`（默认）与 `en_US.UTF-8` 实时切换并持久化 `/disk/lang.cfg`；`ime.rs` 为 `TextEdit` 提供 `Ctrl+Space` 内置拼音候选词输入法。
- **纯整数 `#![no_std]` PNG 编解码与 Linux/macOS 壁纸兼容（[png.rs](../kernel/src/gfx/png.rs), [wallpaper.rs](../kernel/src/gfx/wallpaper.rs)）**：
  - 实现零浮点 PNG `decode_png`（支持存储块、固定哈夫曼与动态哈夫曼 DEFLATE 及 5 种滤波器）与 `encode_png_rgb`，内置第 5 张 `.png` 壁纸 `cupertino.png` 并同步落盘 `System/Library/Desktop Pictures/Sequoia.png` 与 `usr/share/backgrounds/wmos-linux.png`；支持终端 `gsettings set ... picture-uri file://...`、`feh --bg-fill|--bg-scale|--bg-tile` 与 `osascript`。
- **Linux + macOS 双生态应用安装器与 Sequoia 桌面体验（[pkg/mod.rs](../kernel/src/pkg/mod.rs), [desktop.rs](../kernel/src/gfx/desktop.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 内置商店 `CATALOG` 扩充至 `8` 款应用（含 `neovim` 与 `weather`），安装后同时落盘 macOS `/Applications/<Name>.app/Info.plist` 与 Linux `/usr/share/applications/<id>.desktop` + `/usr/bin/<id>`；`install_from_file` 支持 `.deb` / `.dmg` / `.pkg` / `.desktop` / `.AppImage` / ELF64，命令行支持 `apt`/`apt-get`/`dpkg`/`hdiutil`/`xdg-open`；
  - 新增 Sequoia 顶部控制中心 `[CC]`、`F5` 全屏 `Launchpad` 启动台、窗口左/右/全屏平铺及右上角自动消隐通知横幅。

### 5.15 Apple macOS 像素质感全面升级：毛玻璃模糊、4×4 抗锯齿、双线性壁纸与矢量 Squircle 图标（`v13.0.0` / `v13.0.1`）

- **纯整数 Alpha 合成、4×4 超采样抗锯齿与真毛玻璃模糊（[color.rs](../kernel/src/gfx/color.rs), [fb.rs](../kernel/src/gfx/fb.rs), [heap.rs](../kernel/src/mem/heap.rs)）**：
  - `color.rs` 实现 `Color::unpack`、`blend`、`lerp`、`lighten`/`darken`，将默认 `Dark` 主题升级为 macOS Sequoia 碳灰中性色板（`win_bg: #1E1F24`、`accent: #0A84FF`、`text_primary: #F5F5F7`），交通灯采用苹果标准 `#FF5F56`/`#FFBD2E`/`#27C93F`，指针光标升级为苹果经典**黑底 1px 白边**（`CURSOR_W = 13`, `CURSOR_H = 19`）。
  - `fb.rs` 新增 4×4 子像素超采样圆角（`corner_cov_4x4`）与圆（`draw_circle_aa`）、顶部圆角渐变（`fill_top_rounded_gradient_v`）、空心外环 4 层柔化投影（`draw_soft_shadow` 经 `fill_rect_alpha_excl` 跳过内部不透明区域，速度提升约 8 倍且避免黑影渗入毛玻璃面板内部）、O(1) 滑动求和 2-Pass 可分离盒式模糊毛玻璃面板（`draw_glass_panel`，`radius = 3` + 顶部 1px 玻璃高光）及带阴影文字（`draw_str_shadowed`）。
  - `heap.rs` 将最大内核堆上限由 `MAX_PAGES = 4096`（16 MiB）安全扩展至 `MAX_PAGES = 8192`（32 MiB），支撑全屏双线性壁纸缓存（`ScreenCache`）与双缓冲合成。
- **双线性高清壁纸管线、防叠糊架构与悬层遮挡合成守护（[wallpaper.rs](../kernel/src/gfx/wallpaper.rs), [plugin.rs](../kernel/src/gfx/plugin.rs), [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 预置 5 张壁纸分辨率提升至 `240×150` 并引入多谐波平滑山脊与谷地雾霭层次；`fb.rs` 的 `pack_bilinear_rgb_image` / `blit_rgb_image` 升级为纯整数 8-bit 定点双线性插值（零锯齿、零马赛克）；`wallpaper.rs` 维护全屏 `ScreenCache` 并提供 `render_subrect` / `render_thumbnail`。
  - `MacOsPlugin` 将壁纸从 `y = 0` 全屏满铺，使 `26px` 毛玻璃顶部菜单栏实时模糊真实天空；`draw_macos_menubar_only` 在时钟节拍刷新前先经 `render_subrect` 恢复纯净天空背景条再执行毛玻璃模糊；`DesktopState::has_glass_overlay()` 统一守护 `handle_key`、`handle_mouse`、`handle_tick` 与 `present_window_dirty`，在控制中心/Launchpad/Spotlight/菜单/通知悬层开启时自动跳过局部覆写或走全帧合成，彻底杜绝终端输入或光标闪烁擦除毛玻璃悬层。
  - 新增 `macos_menu_layout()` 按 `font::text_width(label) + 18` 动态排布顶栏菜单宽度，彻底修复 `"界面"` 截断；左侧替换为苹果风格几何徽标，右侧改用原生矢量 Wi-Fi 信号弧、聚焦搜索放大镜、控制中心双滑块与显示桌面微图标。
- **纯整数 Apple Squircle 像素图标库、Bento 毛玻璃控制中心与精细布局修复（[icons.rs](../kernel/src/gfx/icons.rs), [ui.rs](../kernel/src/gfx/ui.rs), [apps.rs](../kernel/src/gfx/apps.rs), [kiosk.rs](../kernel/src/gfx/kiosk.rs)）**：
  - 新增 [icons.rs](../kernel/src/gfx/icons.rs)，为全部 9 个内置应用（含经典双色微笑 Finder、银灰外框 EKG 监视器、银框终端、黄顶便签、苹果橙键计算器、调色板画板、蓝底白 `A` 商店、钛银齿轮设置、智能家居）、8 款商店软件及桌面图标（铝制 Macintosh HD、雪山相册、空/满纸团金属网格废纸篓、Aqua 蓝文件夹）绘制带高光与柔影的真实 Squircle 图标。
  - `Window::draw_themed` 升级为 `28px` 渐变高光标题栏 + 1px 顶部玻璃高光 + `12×12` 抗锯齿交通灯；`ICON_CELL_W` 扩至 `88px`（`left_strip = 102`）修复 `系统性能跑分` 截断；默认 `App Store` 窗口扩宽至 `544×380` 完整展示全部副标题与真实图标；控制中心升级为 `284×248` macOS Bento 2×2 毛玻璃磁贴 + 实时双线性壁纸预览卡 + 图形化分屏控制；`Kiosk` 看板同步升级为圆角柔影暗黑玻璃卡片风格，`sw_vers` 升级至 `13.0.1`（`26M1301`）。

### 5.16 跨平台 Google Chrome 兼容、原生 Chrome 浏览器与 4K 多格式相片壁纸引擎（`v14.0.0` / `v14.0.1`）

- **128 MiB 4K 堆与 7 格式流式相片解码器（[heap.rs](../kernel/src/mem/heap.rs), [fb.rs](../kernel/src/gfx/fb.rs), [jpeg.rs](../kernel/src/gfx/jpeg.rs), [gif.rs](../kernel/src/gfx/gif.rs), [png.rs](../kernel/src/gfx/png.rs), [wallpaper.rs](../kernel/src/gfx/wallpaper.rs)）**：
  - `heap.rs` 将上限扩至 `MAX_PAGES = 32768`（`128 MiB`）并按 `free_frames / 3` 动态缩放；`fb.rs` 将双缓冲像素上限扩至完整 4K（`MAX_BACKBUFFER_PIXELS = 8_847_360`），仅当 `heap::stats().free_bytes >= needed + 16 MiB` 时分配，并提供 `Framebuffer::resolution_tier()`（`4K UHD` / `2K QHD` / `1080p FHD` / `HD`）。
  - `jpeg.rs` 实现纯整数 Baseline DCT JPEG 编解码（支持至 `4096x4096`、`4:4:4`/`4:2:2`/`4:2:0`、`DRI`/`RST`、`dc_cat <= 11` 边界校验、流式 MCU 降采样与 DC 快速路径），`encode_jpeg_4k_from_grid` 开机生成标准 `3840x2160` 4K UHD JPEG 壁纸 `sequoia_4k.jpg`；`gif.rs` 实现纯整数 GIF87a/89a LZW 编解码（含交错扫描行）；`png.rs` 改用 2 行滑动重构缓冲（4K RGBA 仅占约 `32 KiB`）；`wallpaper.rs` 补充无压缩/RLE TGA 解码，统一支持 `.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm` 7 种相片格式并记录 `src_width`/`src_height`/`format` 原图元数据，采用非关中断原子锁（保证 4K 解码与全屏块拷贝期间 IRQ1 键鼠不丢包），提供 `render_preset_swatch` 供 `SettingsApp` 渲染 4×2 预览图库。
- **跨平台 Google Chrome 包兼容与原生 Chrome-UI 浏览器（[browser.rs](../kernel/src/gfx/browser.rs), [pkg/mod.rs](../kernel/src/pkg/mod.rs), [icons.rs](../kernel/src/gfx/icons.rs), [desktop.rs](../kernel/src/gfx/desktop.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `pkg/mod.rs` 将 `CATALOG` 扩至 `9` 款（新增 `google-chrome` / `GoogleChrome.app`，`launch_app_idx: Some(9)`），`find_spec` 统一映射 `google-chrome-stable`/`chrome`/`chromium`/`Google.Chrome`/`ChromeSetup.exe`/`GoogleChrome.dmg` 别名；`install_from_file` 新增 Windows `.exe`/`.msi`/`MZ` 支持，写入 `/Program Files/Google/Chrome/chrome.exe` 与 `/usr/bin/google-chrome-stable` 兼容入口并持久化至 `/disk/apps.cfg`；`fs/mod.rs` 预置 `google-chrome-stable.deb`、`GoogleChrome.dmg`、`ChromeSetup.exe`。
  - `browser.rs` 实现桌面应用 `#9`（`APP_COUNT = 10`）：最多 4 个圆角标签页、可编辑 Omnibox、`Ctrl+L/T/W/R` 快捷键与滚轮滚动、5 项本地化书签、`chrome://newtab|version|bookmarks`、`file:///` 文本与 4K 相片预览及一键 `[设为桌面壁纸]`、`https://` 诚实无 TLS 1.3 边界提示 + 一键 HTTP/代理回退，以及 `http://` 真实 e1000 TCP + RFC-1035 UDP DNS（`10.0.2.3:53`）网页抓取与 `PageBlock` 排版（回环 `127.0.0.1` 准确显示 `httpd :8080` 状态）；`icons.rs` 新增 4×4 超采样纯整数 4 色 Google Chrome Squircle 图标；Bento 控制中心壁纸卡将 `4K` 标识置于标题行（`桌面壁纸 4K` / `Wallpaper 4K`）避免与分辨率互裁；`shell.rs` 扩充至 `109` 条命令（新增 `winget`、`chrome`、`google-chrome`），`sw_vers` 升级至 `14.0.1`（`26M1401`）。

### 5.17 浏览器键盘焦点根治、`WMOS MiniHTML` 内核透明化与域名/IP 网络工具链（`v15.0.0`）

- **根治 Chrome 键入网址窜入 Terminal 的焦点窃取缺陷（[desktop.rs](../kernel/src/gfx/desktop.rs), [browser.rs](../kernel/src/gfx/browser.rs)）**：
  - **根因**：此前 `BrowserApp::new()` 以 `omnibox_focused: false` 启动，未聚焦时 `handle_key` 返回 `false`，导致 `DesktopState::handle_key` 直接落入 `self.open_and_focus(1)` 把键盘焦点强行抢回 `Terminal`。
  - **修复**：`DesktopState::handle_key` 在 `wins[9]`（Chrome）处于打开且激活状态时无条件截留并返回，绝不再向 `Terminal` 透传按键；`BrowserApp` 引入 `omnibox_selected` 与 `focus_omnibox()`，在首次打开、新建标签、`Home`、`Ctrl+L` 及点击地址栏/新标签搜索框时自动聚焦并全选地址栏（蓝色选区高亮），在 Chrome 激活期间按下任意可打印字符（`0x20..=0x7E`）直接自动聚焦并覆写 Omnibox，支持 `Ctrl+A`/`Ctrl+C`/`Ctrl+V` 与系统剪贴板联动；同时经 `net::dns_resolve` + `tcp::http_get_body_host` 发送真实 `Host: <domain>` 请求头，并在 `chrome://version` 与 `chrome://newtab` 明确标注自研 `WMOS MiniHTML v15.0 (NOT Blink/V8)` 内核身份与当前 DNS 服务器。
- **真实域名/IP `ping`、`telnet`、`nslookup`、`dns` 与域名版 `http`（[net/mod.rs](../kernel/src/net/mod.rs), [net/tcp.rs](../kernel/src/net/tcp.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `shell.rs` 扩充至 `112` 条命令（新增 `telnet`、`nslookup`、`dns`，`sw_vers` 升级至 `15.0.0` / `26M1500`）：
    - `ping [-c N] <host|url|ip>`：支持域名、URL 或 IPv4 目标（默认 4 包，含 `127.0.0.1`/本机环回与发收丢包率统计），修正此前将毫秒 RTT 再乘以 `10` 的计时缺陷；
    - `telnet [-q] <host|url|ip> [port=23] [send_line...]`：支持交互式 `telnet>` 会话（`handle_tick` 持续轮询 `poll_telnet()`，支持 `quit`/`exit`/`Esc`/`Ctrl+C`/`Ctrl+]` 断开）与单次探测/收发模式，自动处理 RFC-854 IAC 协商；
    - `nslookup <domain> [dns_ip[:port]]` 与 `dns [ip[:port]]`：实时查询域名 A 记录或切换 DNS 服务器，并在 `ifconfig`/`ip` 中展示当前 `DNS:`；
    - `http <host|ip> [port] [path]`：全面升级支持域名解析与真实 `Host:` 头请求。

### 5.18 `WMOS QQ` 局域网 + 广域网实时聊天软件与配套中继服务（`v16.0.0`）

- **双模网络协议栈（[net/chat.rs](../kernel/src/net/chat.rs) & [net/mod.rs](../kernel/src/net/mod.rs)）**：
  - **局域网零配置模式（UDP `:19999`）**：`net::handle_non_tcp_frame` 拦截发往本机、全局广播 `255.255.255.255` 及子网广播 `.255` 的 UDP `:19999` 帧并实时交付 `chat::on_lan_udp_packet`；支持 `WMOSQQ|1|BEACON/PONG/GRP/DM/NUDGE` 五类协议帧，发送端自动同步广播至 `255.255.255.255:19999`、网关（支持 QEMU SLIRP 宿主机直连）及已发现局域网好友 IP。
  - **广域网持久中继模式（TCP `:19998`）**：基于事件驱动 TCP 客户端状态机（`SynSent -> Established -> Closed`），经 `net::resolve_host` 解析任意公网域名或 IP，入站 TCP 分片由 `net::poll()` 经 `chat::wan_matches_port` 零丢包投递至 `chat::on_wan_tcp_packet`，自动 ACK、按行解析 `WELCOME`/`USER`/`LEFT`/`MSG`/`NUDGE`/`SYS`/`PONG` 并维护 20 秒 `PING` 保活心跳。
  - **配置与记录持久化**：按硬件指纹 `license::info().hw_id` 派生 8 位默认 QQ 号（`100xxxxx`），将昵称、在线状态与广域网服务器地址持久化至 `/disk/qq.cfg`，并同步归档聊天记录至 `/home/wmos/Documents/qq_history.log`。
- **QQ NT 风格桌面客户端与 11 图标 Dock（[gfx/chat.rs](../kernel/src/gfx/chat.rs), [icons.rs](../kernel/src/gfx/icons.rs), [desktop.rs](../kernel/src/gfx/desktop.rs), [pkg/mod.rs](../kernel/src/pkg/mod.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `APP_COUNT` 扩至 `11`（`#10 企鹅聊 QQ`），`icons.rs` 新增 4×4 抗锯齿天蓝底黑企鹅红围巾 Squircle 图标；`pkg::CATALOG` 扩至 `10` 款（新增 `wmos-qq` / `WMOSQQ.app`）。
  - `ChatApp` 实现经典三栏布局（44px 企鹅头像与在线/忙碌/离开状态栏 + 158px 局域网大厅/广域网广场/在线好友未读红点列表 + 右侧蓝/灰圆角消息气泡、滚轮翻页、`[微笑]`/`[赞]`/`[握手]`/`[火箭]`/`[震动]` 工具栏与广域网服务器连接栏），激活期间严格独占键盘输入；`DesktopState::handle_tick` 轮询 `net_chat::take_dirty()` 与 `take_toast()` 实现毫秒级新消息自动重绘与震动横幅提醒。
  - `shell.rs` 扩充至 `114` 条命令（新增 `qq`、`chat`，`sw_vers` 升级至 `16.0.0` / `26M1600`）；新增纯 Python 3 零依赖配套中继与跨平台客户端 [tools/wmos_chat_relay.py](../tools/wmos_chat_relay.py)，可部署在任意局域网主机或公网 VPS 与 WMOS 实时互通。

### 5.19 硬件隔离 Ring-3 真实 QuickJS ES2023 引擎与 Linux/`musl` 兼容层（`v17.0.0`）

- **Ring-3 硬件 SSE2/x87 与 Linux/`musl` 系统调用层（[syscall.rs](../kernel/src/arch/syscall.rs), [elf.rs](../kernel/src/user/elf.rs), [vmm.rs](../kernel/src/mem/vmm.rs), [rtc.rs](../kernel/src/arch/rtc.rs), [idt.rs](../kernel/src/arch/idt.rs)）**：
  - 内核仍严格保持 100% 纯整数无浮点（`x86_64-unknown-none` 禁用 SSE/x87），`syscall::init()` 通过配置 `CR0`（清 `EM`/`TS`，置 `MP`/`NE`）与 `CR4`（置 `OSFXSR`/`OSXMMEXCPT`）并在 `enter_user_trampoline` 执行 `fninit` + `ldmxcsr 0x1F80`，让 Ring-3 用户态原生执行 IEEE-754 SSE2/x87 浮点指令。
  - `syscall_entry` 扩展为 32 KiB `SYSCALL_STACK` 与完整 6 参 `SyscallRegs`（`rax, rdi, rsi, rdx, r10, r8, r9`），实现 ~35 项 Linux x86_64 系统调用（含 `brk`、匿名 `mmap`/`mremap`/`mprotect`/`munmap` 动态映射上限 `32 MiB` 且随 `UserAddressSpace::drop` 全量回收、`arch_prctl(ARCH_SET_FS)` 写入 `IA32_FS_BASE`、`writev`/`readv`、`open`/`openat`/`read`/`lseek`/`stat`/`fstat`/`newfstatat`、由硬件 CMOS RTC `rtc::unix_timestamp()` 驱动的 `clock_gettime`/`gettimeofday`、`getrandom` 与 `exit_group`），同时向下 100% 兼容旧版 `user/hello.S` 的 20/96 号调用。
  - `elf.rs` 将 Ring-3 用户栈扩至 `256 KiB`（`64` 页）并按 Linux System V AMD64 ABI 构造 16 字节对齐初始栈（`argc`/`argv`/`envp`/`auxv` 含 `AT_PHDR`/`AT_PHENT`/`AT_PHNUM`/`AT_PAGESZ`/`AT_ENTRY`/`AT_RANDOM`）；`vmm::UserAddressSpace` 新增 `cpu::invlpg` 保证运行期 `brk`/`mmap` 即时刷新 TLB；`idt.rs` 捕获 Ring-3 异常时补充输出 `CR2`。
- **真实官方 QuickJS ES2023 静态编译、终端 `js`/`node` 与 Chrome `<script>` 执行（[user/wmos_qjs.c](../user/wmos_qjs.c), [user/js.rs](../kernel/src/user/js.rs), [shell.rs](../kernel/src/shell.rs), [browser.rs](../kernel/src/gfx/browser.rs), [scripts/build-images.sh](../scripts/build-images.sh)）**：
  - `scripts/build-images.sh` 从源码使用纯 `x86-64-v1`（`-march=x86-64 -msse2 -mfpmath=sse -mno-sse3 -mno-ssse3 -mno-sse4.1 -mno-sse4.2 -mno-avx -mno-avx2 -mno-bmi -mno-bmi2 -mno-fma -fcf-protection=none`）构建 `musl-1.2.5` 静态库（避免 Ubuntu 26.04 `amd64v3` 预编译 `libc.a` 在 QEMU `qemu64` 下触发 `#UD`），随后拉取官方 `bellard/quickjs`（`quickjs.c`/`dtoa.c`/`libregexp.c`/`libunicode.c`/`cutils.c`）并与 `user/wmos_qjs.c` 静态编译为 `dist/qjs.elf`，经 `objdump -d` 确认零 AVX/BMI/LZCNT/SSE4 非基线指令（`rep bsf`/`tzcnt` 为基线安全编码）且宿主机冒烟通过后打入光盘 `/bin/qjs.elf` 与磁盘 `::/bin/qjs.elf`；运行器内置 `16 MiB` 内存上限、`192 KiB` JS 栈上限与 `5000` 步死循环中断守护。
  - `shell.rs` 扩充至 `117` 条命令（新增 `js`/`qjs`/`node`，`sw_vers` 升级至 `17.0.0` / `26M1700`），预置 `/home/wmos/Documents/demo.js` 演示 SSE2 浮点 `Math.sqrt(2)`/`Math.PI`、`Array.map`/`reduce`、`JSON.stringify` 与 `Promise` 微任务；`browser.rs` 新增大小写不敏感 `extract_until_close_script` 提取网页内联 `<script>` 并经 `user::js::eval_dom_script` 在 Ring-3 实时运行，将 `document.write`/`console.log`/`getElementById().innerText` 输出渲染为 `QuickJS ES2023 Live Output (Ring-3)` 代码块。

### 5.20 商用安全底座：原生 RFC 8446 TLS 1.3 / HTTPS、PBKDF2 多用户锁屏与持久化 FAT32 LFN（`v18.0.0`）

- **纯 Rust `#![no_std]` 商业密码学套件与 RFC 8446 TLS 1.3 客户端（[crypto/](../kernel/src/crypto/), [net/tls.rs](../kernel/src/net/tls.rs), [net/tcp.rs](../kernel/src/net/tcp.rs)）**：
  - 实现 `HMAC-SHA256`、`HKDF-Extract`/`HKDF-Expand`/`HKDF-Expand-Label`、`PBKDF2-HMAC-SHA256`、常量时间 `X25519`（GF($2^{255}-19$) 16-limb 整数算术）、`ChaCha20-Poly1305`、`AES-128-GCM`、ASN.1 DER X.509 叶子证书解析与 `csprng_fill`，并在 `kmain` 开机运行全套 RFC/NIST 测试向量自检（`[wmos] crypto tls13 selftest ok`）。
  - `net/tls.rs` 基于 `TcpStream`（32 KiB 窗口与 `recv_exact` 流边界读取）实现完整 TLS 1.3 握手（SNI、`supported_versions=0x0304`、`x25519`、`TLS_CHACHA20_POLY1305_SHA256` / `TLS_AES_128_GCM_SHA256`、中间盒 `ChangeCipherSpec` 兼容、服务端 `Finished` 常量时间验签、`NewSessionTicket` 透明跳过、Chunked 解码、3 跳重定向与 `/disk/tlspins.cfg` SHA-256 证书指纹钉扎）。
  - 接入 `browser.rs`（`https://` 原生绿锁 `TLS 1.3` 徽章 + 翡翠绿证书信息卡 + HTTPS 页内 `<script>` Ring-3 QuickJS 执行 + 标签页 `...` 省略号防截断）与 `shell.rs`（`curl`/`https`/`tls` 命令）。
- **多用户 PBKDF2 认证、RBAC 与 Sequoia 锁屏（[auth/mod.rs](../kernel/src/auth/mod.rs), [desktop.rs](../kernel/src/gfx/desktop.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 预置 `root`（`uid=0`）与 `wmos`（`uid=1000`），采用 1000 轮随机盐 `PBKDF2-HMAC-SHA256` 落盘 `/disk/users.cfg`；提供 `useradd`/`userdel`/`passwd`/`su`/`sudo`/`lock`/`audit` 并联动动态 `whoami`/`id`/Shell 提示符（共 `127` 条命令，`sw_vers` 升级至 `18.0.0` / `26M1800`）。
  - `desktop.rs` 实现全屏 Sequoia 毛玻璃锁屏遮罩（`draw_lock_screen_overlay`），锁屏期间严格拦截所有快捷键与鼠标交互直至密码校验通过；同步精修终端左内边距至 `12px`。
- **持久化 FAT32 嵌套子目录与 VFAT 长文件名（[fs/fat32.rs](../kernel/src/fs/fat32.rs), [fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - 新增 `mkdir_path`（自动写标准 `.`/`..` 目录项，支持至 4 层深度）与 `write_path`/`delete_path`，对超 8.3 文件名自动生成标准 VFAT `0x0F` UCS-2 LFN 目录项与唯一 `~N` 短名别名校验和，同时保持 `/disk/EFI` 与 `/disk/boot` 写保护及 Kiosk `RO` 只读锁定；经 Linux `mtools` 与 UEFI Boot #2 冷重启双重实测验证。

### 5.21 商业硬件扩展与多核 SMP 引擎：ACPI/APIC/SMP、硬件抢占调度与 NVMe/VirtIO 云驱动（`v19.0.0`）

- **ACPI MADT 解析、Local/IO APIC 与 Limine 多核 SMP 引擎（[acpi.rs](../kernel/src/arch/acpi.rs), [apic.rs](../kernel/src/arch/apic.rs), [smp.rs](../kernel/src/arch/smp.rs), [gdt.rs](../kernel/src/arch/gdt.rs), [idt.rs](../kernel/src/arch/idt.rs)）**：
  - `main.rs` 注册 Limine `RSDP_REQUEST` 与 `MP_REQUEST`；`acpi::init()` 解析 v1 RSDT 与 v2 XSDT 校验和及 MADT（`"APIC"`）Type 0/1/2/5 记录；`apic::init()` 将 xAPIC 映射至 `0xFFFF_B002_0000_0000` 并探测 IOAPIC（`0xFFFF_B003_0000_0000`），通过 PIT 20ms 窗口校准每核 Local APIC 周期定时器。
  - `smp::init()` 遍历 `MpResponse::cpus()` 并经 `GotoAddress` 唤醒最多 `16` 颗 AP 核心：每颗 AP 同步 BSP `CR3`、调用不触碰繁忙 TSS 的 `gdt::load_ap_gdt()` 与 `idt::load_idtr()`、激活本核 Local APIC 周期中断（Vector `64`）与硬件 IPI（Vector `65`，spurious Vector `255`），并进入无锁 SHA-256 并行计算线程池；`smp bench` 通过真实硬件 IPI 唤醒全部 AP 核心并行完成多核哈希计算并校验合并摘要。
- **PIT IRQ0 硬件定时器优先级抢占调度（[task/mod.rs](../kernel/src/task/mod.rs), [idt.rs](../kernel/src/arch/idt.rs), [main.rs](../kernel/src/main.rs)）**：
  - 保留 3 任务优先级队列（`Critical = 6` ticks / `60ms`、`Normal = 3` ticks / `30ms`、`Idle = 1` tick / `10ms`），在 PIT IRQ0（Vector `32`）发送 PIC EOI 后安全调用 `task::on_timer_irq((frame.cs & 3) == 0)`（跳过 Ring-3 SSE2 态避免干扰用户 XMM 寄存器，并以非阻塞 try-lock 防重入死锁），配合 `sched [preempt on|off]` 动态切换抢占/协作模式与 `PreemptStats` 实时计数。
- **商用 PCIe NVMe 1.4、VirtIO 1.0 Modern PCI Block/Net 与统一硬件抽象（[pci.rs](../kernel/src/drivers/pci.rs), [nvme.rs](../kernel/src/drivers/nvme.rs), [virtio.rs](../kernel/src/drivers/virtio.rs), [virtio_blk.rs](../kernel/src/drivers/virtio_blk.rs), [virtio_net.rs](../kernel/src/drivers/virtio_net.rs), [block.rs](../kernel/src/drivers/block.rs), [nic.rs](../kernel/src/drivers/nic.rs)）**：
  - `pci.rs` 扩展 `read_u8`/`read_u16`/`read_bar64` 64 位 BAR 解析与 `enable_mem_and_bus_master`。
  - `nvme.rs` 实现完整 NVMe 1.4 PCIe 驱动（`0xFFFF_B004_0000_0000`）：禁用/复位控制器、分配 64 槽 Admin SQ/CQ 与 I/O SQ1/CQ1、`IDENTIFY` Controller/NS1、4 KiB DMA 扇区读写与 `NVM_CMD_FLUSH`。
  - `virtio.rs`、`virtio_blk.rs`、`virtio_net.rs` 实现标准 VirtIO 1.0 Modern PCI（`cap_id = 0x09`）MMIO 传输与 Split Virtqueue：支持 `0x1AF4:0x1001/0x1042` 块设备 DMA 读写/Flush 与 `0x1AF4:0x1000/0x1041` 12 字节 `virtio_net_hdr_v1` 网卡收发环。
  - `block.rs` 与 `nic.rs` 将 `fs/fat32.rs`、`net/{mod,tcp}.rs`、`license/mod.rs`、`shell.rs`、`desktop.rs` 统一解耦为多总线适配层：开机自动在 AHCI / NVMe / VirtIO-Blk 间定位并挂载 GPT/FAT32 `/disk/`，网络栈无缝运行在 Intel `e1000` 或云端 `virtio-net` 上，终端新增 `lscpu`、`smp [bench]`、`sched [preempt on|off]`、`blktest <nvme|virtio|ahci>`（共 `131` 条命令，`sw_vers` 升级至 `19.0.0` / `26M1900`）。

### 5.22 多进程 POSIX 子系统与 Per-CPU 无锁工作窃取 SMP 运行队列（`v20.0.0`）

- **Ring-3 POSIX 进程控制表、4 层嵌套系统调用栈与真实管道/派生/回收（[user/proc.rs](../kernel/src/user/proc.rs), [arch/syscall.rs](../kernel/src/arch/syscall.rs), [user/elf.rs](../kernel/src/user/elf.rs), [user/proc_test.c](../user/proc_test.c)）**：
  - `user/proc.rs` 维护全局 POSIX 进程控制表（最多 `32` 项，分配单调 `PID >= 100`，记录 `PPID`、`UID`/`GID`、运行核 `cpu_id`、`ProcState::{Running, Exited, Killed}`、退出码、执行时长与 stdout 捕获）。
  - `arch/syscall.rs` 引入 4 层独立 32 KiB `SYSCALL_STACKS[4]` 与保存/恢复机制（安全保存父进程 `KERNEL_SAVE_RSP`/`CR3`/`FS_BASE`/`USER_RUNTIME`/`SandboxPolicy`），实现内存环形缓冲区 POSIX 管道（`SYS_PIPE=22`、`SYS_PIPE2=293`、`SYS_DUP=32`、`SYS_DUP2=33`、`MAX_OPEN_FDS=32`）以及 `SYS_SCHED_YIELD=24`、`SYS_WAIT4=61`（按标准 `WIFEXITED`/`WEXITSTATUS` 位布局回写 `wstatus`）、`SYS_KILL=62`、`SYS_GETPPID=110`、`SYS_SCHED_GETCPU=309` 与父子嵌套 ELF 派生 `SYS_WMOS_SPAWN=450`。
  - `scripts/build-images.sh` 使用纯 `x86-64-v1` `musl-1.2.5` 交叉编译实测程序 [user/proc_test.c](../user/proc_test.c) 为 `/disk/bin/proc_test.elf`（同步通过 `objdump` ISA 闸门），端到端验证 `pipe()` + `dup()` + `write()`/`read()` + `sched_yield()` + 派生真实子进程 `/disk/bin/hello.elf` + `waitpid()` 回收退出码 `0`。
- **Per-CPU 无锁运行队列与跨核工作窃取（[arch/smp.rs](../kernel/src/arch/smp.rs), [shell.rs](../kernel/src/shell.rs), [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - `smp.rs` 为每颗 CPU 配备 8 槽无锁环形 `PerCpuRunq`，AP 空闲时依次消费本核队列、执行跨核 `try_steal_from_peers`（原子 CAS 窃取并累加 `steals`）后进入无竞态 `cli + sti_and_hlt`；新增 `smp runq` 实测 16 项偏置并发作业的跨核调度与工作窃取，`lscpu` 实时展示 `STEALS`/`RUNQ` 列。
  - `shell.rs` 扩充至 `136` 条命令（新增 `spawn`、`jobs`、`wait`、`kill`、`proctest`，`sw_vers` 升至 `20.0.0` / `26M2000`），`ps` 同步展示内核 RTOS 任务与 Ring-3 POSIX 进程表，Activity Monitor 实时显示 `SMP/Proc` 进程总数。

### 5.23 现代桌面外设与多媒体：PCIe USB 3.0 xHCI 与 Intel HD Audio / AC97（`v21.0.0`）

- **PCIe USB 3.0 xHCI 控制器与设备枚举（[drivers/xhci.rs](../kernel/src/drivers/xhci.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 扫描 PCI `class=0x0C, subclass=0x03, prog_if=0x30`，将 BAR0 映射至 `0xFFFF_B008_0000_0000`（32 KiB），以 32 位对齐读取 `CAPLENGTH`/`HCIVERSION`（兼容 QEMU `qemu-xhci` 寄存器访问宽度），完成控制器 `HCRST` 复位、DCBAA（兼容 Scratchpad Buffers）、Command Ring（含 Link TRB 环绕）、Event Ring 与 Interrupter 0 配置，并下发真实 `NO_OP` Command TRB 校验事件环闭环。
  - 遍历全部 Root Hub 端口（`PORTSC`），对已连接未使能端口执行安全 `PR` 复位并清理 RW1CS 状态位，通过 `ENABLE_SLOT` -> 构造 Input/Slot/EP0 Context -> `ADDRESS_DEVICE` -> EP0 Control Transfer（Setup/Data/Status 3-TRB）读取真实 18 字节 USB Device Descriptor（提取 `idVendor`/`idProduct`/`bcdUSB`/`bDeviceClass` 与链接速率），在终端提供 `lsusb` 查看。
- **Intel HD Audio & AC97 纯整数 PCM 音频引擎（[drivers/audio.rs](../kernel/src/drivers/audio.rs), [shell.rs](../kernel/src/shell.rs), [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 优先探测 Intel HDA（`class=0x04, subclass=0x03`，映射 BAR0 至 `0xFFFF_B009_0000_0000`）并兼容 Intel ICH AC97（`0x04:0x01`）；执行 `GCTL.CRST` 复位、`STATESTS` Codec 探测与单页 4 KiB CORB/RIRB 动词环初始化（对 QEMU `hda-codec` 静默忽略的可选 SET 动词采用分层轮询上限并自动与硬件 `RIRBWP` 重同步），自动查询 Codec Vendor ID 与 AFG/DAC/Pin 节点并配置 `48 kHz 16-bit Stereo` Stream Tag 1。
  - 使用 64 项纯整数四分之一正弦表 `SINE_Q64`（零浮点）合成带平滑淡出包络的纯音与三和弦提示音，通过 4 项 BDL（16 KiB）直接写入硬件 Output Stream Descriptor 启动真实 DMA 播放，提供 `audio [info|beep|chime|vol <0..100>|mute|unmute]`（共 `138` 条命令，`sw_vers` 升至 `21.0.0` / `26M2100`），并在 Activity Monitor 实时显示 `USB/Aud` 状态。

### 5.24 企业级零信任安全体系：Ed25519、WebPKI CA、签名 OTA、QQ E2EE 与 HMAC 控制面（`v22.0.0`）

- **纯 Rust `#![no_std]` SHA-512 + RFC 8032 Ed25519 数字签名（[crypto/sha512.rs](../kernel/src/crypto/sha512.rs), [crypto/ed25519.rs](../kernel/src/crypto/ed25519.rs), [main.rs](../kernel/src/main.rs)）**：
  - 零外部依赖、零浮点实现 FIPS 180-4 SHA-512 与 RFC 8032 Ed25519（5-limb radix-$2^{51}$ GF($2^{255}-19$) 域算术、扩展扭曲爱德华兹点坐标统一加法与 576 位标量模 $L$ 约减），开机运行官方 §7.1 测试向量及篡改拒绝校验并输出 `[wmos] crypto ed25519 selftest ok`（必检启动标记扩至 `41` 项）。
- **商业 WebPKI 根 CA 信任库与 TLS 1.3 Ed25519 证书链/握手验签（[crypto/ca.rs](../kernel/src/crypto/ca.rs), [crypto/x509.rs](../kernel/src/crypto/x509.rs), [net/tls.rs](../kernel/src/net/tls.rs), [gfx/browser.rs](../kernel/src/gfx/browser.rs)）**：
  - 内置 4 枚主流 WebPKI 根 CA（ISRG Root X1、DigiCert Global Root G2、GTS Root R1、GlobalSign Root CA）并支持通过 `ca add/rm/list/verify` 持久化企业自定义根证书及 Ed25519 公钥至 `/disk/ca_roots.cfg`。
  - `net/tls.rs` 完整解析多证书 `Certificate` 链，对 Ed25519 签发证书执行真实 `TBSCertificate` 密码学验签，并在 `CertificateVerify` (`0x0807`) 阶段按 RFC 8446 §4.4.3 校验服务端握手签名，分级判定 `TrustLevel::{Pinned, VerifiedCa, Tofu}`；Chrome 地址栏自动升级为翡翠绿 `TLS 1.3 CA` 徽章与证书链详情卡。
- **Ed25519 防篡改签名 OTA、QQ X25519/ChaCha20 E2EE 与零信任 `:8080` 控制面（[ota/mod.rs](../kernel/src/ota/mod.rs), [net/chat.rs](../kernel/src/net/chat.rs), [gfx/chat.rs](../kernel/src/gfx/chat.rs), [net/httpd.rs](../kernel/src/net/httpd.rs), [tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py), [tools/wmos_chat_relay.py](../tools/wmos_chat_relay.py)）**：
  - `ota` 新增 `ota status|pubkey <64-hex>|strict <on|off>`（持久化 `/disk/ota_pub.key`），拉取 `<path>.sig` 与 OpenSSL Ed25519 互通验签并在篡改签名时强制拒收（`[wmos] ota ed25519 tamper rejected`）。
  - `WMOS QQ` 复用 `x25519` + `hkdf_extract/expand` + `chacha20::seal/open` 实现 `E2EE:<24-hex-nonce>:<hex-ct+tag>` 端到端加密（`qq e2ee on|off|key|status` 与聊窗顶部可点击翡翠绿 `[E2EE]` 开关），中继服务器仅转发不透明密文。
  - `:8080` 嵌入式 HTTP/1.1 API 新增 `httpd token <secret>` 与 `httpd auth on|off`，对 `/api/agent`、`/api/files`、`/api/audit` 强制校验常量时间 `X-WMOS-Auth: hmac-sha256=<hex>`（未授权返回 `401 Unauthorized` 并记 `[wmos] httpd auth deny`），同步升级 `tools/wmos_agent_sdk.py --auth-token`（命令总数增至 `139`，`sw_vers` 升至 `22.0.0` / `26M2200`）。

### 5.25 原生 MP4 (H.264/MJPEG) / AVI / MOV / GIF / WAV 视频音频与 4K 照片播放系统（`v23.0.0`）

- **Ring-3 可写文件 I/O 与真实 H.264/AVC MP4/MOV 解码器（[syscall.rs](../kernel/src/arch/syscall.rs), [user/wmos_mp4dec.c](../user/wmos_mp4dec.c), [build-images.sh](../scripts/build-images.sh)）**：
  - `arch/syscall.rs` 扩展 `OpenFileKind::WriteFile { path, buf }`（`MAX_WRITE_FILE_BYTES = 24 MiB`，遵循 `SandboxPolicy.allow_write` 并在 `close` 或进程退出时自动落盘 `fs::write`），并将 `SYS_WRITEV`（20）路由扩展至所有 `fd >= 1`（保留对旧版 `hello.S` `syscall 20 (0,0,0)` 的 100% 兼容）以完整支撑 `musl` `fwrite()`/`fseek()`/`fclose()`。
  - `user/wmos_mp4dec.c` 集成 ISO BMFF（`ftyp`/`moov`/`trak`/`mdia`/`mdhd`/`hdlr`/`minf`/`stbl`/`stsd`/`avcC`/`stsz`/`stco`/`co64`/`stsc`/`stts`）解复用器与官方开源 `oneam/h264bsd`（ISO/IEC 14496-10 H.264/AVC Baseline Profile），由 `scripts/build-images.sh` 以纯 `x86-64-v1` `musl-1.2.5` 交叉编译为 `/disk/bin/h264dec.elf`（通过 `objdump` ISA 闸门与宿主机冒烟），支持 `--info` 与 `--decode <in> <out.wmv1> [max_frames]`，输出 16 字节头部 + RGB888 帧包 `WMV1` 至 `/tmp/wmos_vdec.wmv1`。
- **统一纯整数内核多媒体引擎与硬件 HDA 音频播放（[gfx/media.rs](../kernel/src/gfx/media.rs), [gfx/gif.rs](../kernel/src/gfx/gif.rs), [gfx/jpeg.rs](../kernel/src/gfx/jpeg.rs), [drivers/audio.rs](../kernel/src/drivers/audio.rs)）**：
  - `gfx/media.rs` 统一支持 6 大多媒体路径：(1) `.mp4`/`.mov`/`.m4v`（`avc1`/`avc3` 自动调用 Ring-3 `/disk/bin/h264dec.elf`；MJPEG 直接内核逐帧解码；支持提取 `sowt`/`twos`/`raw ` PCM 音轨）；(2) `.h264`/`.264` 裸 Annex-B 码流；(3) RIFF `.avi`（`00dc`/`00db` MJPEG 视频 + `01wb` 8/16-bit PCM 音轨）；(4) 多帧动态 `.gif`（`gif::decode_gif_frames` 完整解析 GCE 帧延迟、透明色、帧处置与交错扫描，并由 `fs/mod.rs` 内置 `home/wmos/Movies/aurora_anim.gif`）；(5) RIFF `.wav`（8/16-bit PCM 解码 + 48 柱归一化音频波形，经 `drivers/audio.rs::play_raw_pcm` 纯整数线性重采样至 48 kHz 立体声直推 Intel HD Audio BDL DMA）；(6) 7 种常见最高 4K 照片格式（`.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm`）。`jpeg.rs` 预置标准 Annex-K 默认霍夫曼表以原生解码无 `DHT` 摄像头/AVI MJPEG 帧。
- **macOS Sequoia `影音播放 Media`（Dock #12）与全链路终端/桌面打通（[gfx/player.rs](../kernel/src/gfx/player.rs), [gfx/icons.rs](../kernel/src/gfx/icons.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs), [gfx/apps.rs](../kernel/src/gfx/apps.rs), [pkg/mod.rs](../kernel/src/pkg/mod.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `APP_COUNT` 扩至 `12`（`#11 影音播放 Media`），`icons.rs` 新增 4×4 超采样珊瑚紫播控 Squircle 图标；`pkg::CATALOG` 扩至 `11` 款（新增 `wmos-media` / `MediaPlayer.app`）；Finder 侧栏扩至 10 项（新增 `Movies`/`影片视频`，`FINDER_SIDEBAR_ZH` 编译期绑定 `FINDER_SIDEBAR_ITEMS.len()`）且双击视频/音频/照片、Spotlight 搜索与桌面快捷方式均自动启动 `MediaPlayerApp`。
  - `MediaPlayerApp` 采用 macOS QuickTime + Photos 风格暗色影院布局（默认 `756×444` 窗口）：`202px` 可折叠左侧媒体库（`All`/`Vid`/`Pic`/`Aud` 筛选、`36px` 格式色标与防截断 `..` 省略号）、顶部编解码/分辨率 HUD（自动省略号防裁切，照片态展示 `Rot90`/`旋转` 与 `Set BG`/`设为壁纸`）、等比黑边视频帧渲染与 48 柱 WAV 实时波形、可点击拖动时间轴、底部播控栏（`|<`、`||`/`|>`、`>|`、`Loop`、`Slide`/`Mute`/`Aud`），采用点击聚焦键盘模型（由终端打开时不抢占终端键盘，点击播放器后响应 `Space`/`Left`/`Right`/`L`/`R`/`S`/`M`），`DesktopState::handle_tick` 驱动流畅实时帧刷新。
  - `shell.rs` 扩充至 `142` 条命令（新增 `play`、`media`、`mediainfo` 及 `ffprobe` 别名，`sw_vers` 升至 `23.0.0` / `26M2300`）；新增串口验证标记：`[wmos] media probe ok`、`[wmos] media decode ok`、`[wmos] media audio ok`、`[wmos] player open video|photo|audio`。

### 5.26 全能音视频解码与可插拔 Ring-3 Codec 插件架构（`v24.0.0`）

- **Ring-3 大文件/大内存、高速无锁 FAT32 读取与 Linux 系统调用扩展（[fat32.rs](../kernel/src/fs/fat32.rs), [fs/mod.rs](../kernel/src/fs/mod.rs), [elf.rs](../kernel/src/user/elf.rs), [syscall.rs](../kernel/src/arch/syscall.rs)）**：
  - `fat32.rs` 将 `MAX_READ_BYTES` 扩至 `32 MiB`、`MAX_CLUSTER_HOPS` 扩至 `65536`，重构 `read_chain` 引入 512B FAT 扇区缓存（FAT 读取降至 1/128）、连续簇 8 扇区（4 KiB）合并 DMA 与精确 `Vec::with_capacity` 预分配，并暴露 `read_file_region` 供 `fs/mod.rs::read` 在释放 `DISKFS` IRQ 锁后执行块读取，避免读取数 MiB 级插件/影片时长时间关中断阻塞 PS/2 键鼠与 PIT 时钟。
  - `elf.rs` 将 `USER_STACK_PAGES` 扩至 `128`（`512 KiB`）；`syscall.rs` 将 `USER_MAX_DYNAMIC_BYTES` 扩至 `64 MiB`，新增 `SYS_PREAD64` (17)、`SYS_PWRITE64` (18)、`SYS_GETRLIMIT` (97)、`SYS_SYSINFO` (99)、`SYS_SCHED_GETAFFINITY` (204) 与 `SYS_STATX` (332)，同时支持对 `WriteFile` 执行 `read`/`pread64`。
- **官方 FFmpeg 7.1 静态 Ring-3 全能解码插件与 `WMV2` 协议（[user/wmos_ffdec.c](../user/wmos_ffdec.c), [build-images.sh](../scripts/build-images.sh)）**：
  - `scripts/build-images.sh` 以纯 `x86-64-v1`（`--disable-asm --disable-x86asm --disable-inline-asm --disable-pthreads --disable-everything --enable-small` + `BASELINE_CFLAGS`）静态编译官方 FFmpeg `n7.1` 解码库（`libavformat`、`libavcodec`、`libswscale`、`libswresample`、`libavutil`）并链接 `user/wmos_ffdec.c` 为 `dist/wmos_ffdec.elf`（通过 `objdump` x86-64-v1 ISA 闸门并打包至 `::/plugins/wmos_ffdec.elf`）。
  - 定义 68 字节头 + 音轨 + 帧包的 **`WMV2`** 二进制协议：`[0..4] "WMV2"`、`out_w/out_h/fps/frame_count/dur_ms/src_w/src_h/audio_sr/audio_ch/media_flags` + `vcodec[16]` + `acodec[16]` + `audio_bytes` 16-bit PCM（经 `libswresample` 统一重采样为 interleaved `S16LE`）+ `frame_count` 个 RGB24 帧（经 `libswscale` `SWS_BILINEAR` 缩放），支持 `--probe`、`--decode <in> <out.wmv2> [max_frames] [start_ms]`（内置 `av_seek_frame` 跳转）。
- **可插拔编解码插件注册表与 GUI 一键安装即播（[gfx/codec.rs](../kernel/src/gfx/codec.rs), [gfx/media.rs](../kernel/src/gfx/media.rs), [gfx/player.rs](../kernel/src/gfx/player.rs), [pkg/mod.rs](../kernel/src/pkg/mod.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `gfx/codec.rs` 管理 `CODEC_CATALOG` 4 套插件（内置 `h264-baseline` + 可安装 `ffmpeg-universal` / `codec-audio-hd` / `codec-webp-pro`），安装时校验 ELF64 头与 SHA-256 指纹、以零拷贝 `Arc<Vec<u8>>` 缓存活跃插件 ELF 至内核内存（避免重复读取磁盘）并持久化至 `/disk/codecs.cfg`；`universal_plugin_available_in_repo()` 仅查目录元数据（零磁盘 I/O）；支持 `codec list|install|install-file|pull|rm`，同时上架 App Store `FFmpegCodec.plugin`（`CATALOG = 12`，兼容 `apt`/`brew`/`winget` 安装）。
  - `gfx/media.rs` 解析 MP4 `avcC` `profile_idc` 及 MKV/WebM/FLV/TS/M4A/AAC/OGG/FLAC/WebP/渐进式 JPEG (`SOF2`)：开箱直接播放 Baseline H.264 MP4/MJPEG/AVI/MP3/GIF/WAV/4K 照片；遇到高规格或扩展格式时若插件未装则输出 `[wmos] media plugin required id=...` 并在 `MediaPlayerApp` 舞台弹出 macOS 风格 `[一键安装插件并立即播放]` 卡片，一键安装激活后即刻解码播放。

### 5.27 原生开箱 MP3 音乐流式播放与系统内 TinyCC C99 本机编译运行体系（`v25.0.0`）

- **零插件内置 MP3 解码、纯 Rust ID3/封面与 Intel HDA 连续分片流式播控（[user/wmos_mp3dec.c](../user/wmos_mp3dec.c), [drivers/audio.rs](../kernel/src/drivers/audio.rs), [gfx/media.rs](../kernel/src/gfx/media.rs), [gfx/player.rs](../kernel/src/gfx/player.rs)）**：
  - `scripts/build-images.sh` 以纯 `x86-64-v1` `musl` 交叉编译单头文件公共领域 `lieff/minimp3` 与 `user/wmos_mp3dec.c` 为内置 `/disk/bin/mp3dec.elf`（归入 `h264-baseline` 核心包），支持 `--info` 与 `--decode <in.mp3> <out.wma1> [max_secs=90]`，输出 24 字节 `WMA1` 头 + 完整歌曲 16-bit 立体声 PCM（最高 `12 MiB`），任意 CBR/VBR MP3 零插件开箱直放。
  - `gfx/media.rs::parse_id3_metadata` 以纯 Rust `#![no_std]` 解析 ID3v2.3/v2.4（`TIT2`/`TPE1`/`TALB`/`TYER`/`TDRC` 含 ISO-8859-1/UTF-8/UTF-16 解码与 `APIC` 内嵌 JPEG/PNG 专辑封面提取）及 ID3v1 尾部标签；`drivers/audio.rs` 新增非阻塞连续分片流式引擎（`stream_start`/`stream_poll`/`stream_pause`/`stream_resume`/`stream_stop`/`stream_seek_ms`/`stream_set_loop`/`stream_live_bars`），由桌面 100 Hz 定时器每 ~80 ms 向 Intel HDA BDL DMA 馈送 85 ms PCM 块并驱动 `MediaPlayerApp` 左侧专辑封面/黑胶卡片、ID3 信息、48 柱实时跳动频谱、进度拖动与歌单自动切歌。
- **真实 TinyCC C99 本机编译器、轻量 WMOS C99 SDK 与 `/disk/bin/` 原生命令执行（[user/sdk/](../user/sdk/), [kernel/src/user/cc.rs](../kernel/src/user/cc.rs), [arch/syscall.rs](../kernel/src/arch/syscall.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `arch/syscall.rs` 新增 `resolve_user_path` 规范化 `.`/`..`/`//` 路径，新增 `SYS_RENAME`(82)、`SYS_UNLINK`(87)、`SYS_READLINK`(89)、`SYS_CHMOD`(90)、`SYS_FCHMOD`(91)、`SYS_UNLINKAT`(263)、`SYS_READLINKAT`(267)、`SYS_FACCESSAT`(269) 与 `O_APPEND` 支持，并在 `stat`/`access` 中改用零磁盘 I/O 的 `fs::file_size()` 元数据检查。
  - `scripts/build-images.sh` 以纯 `x86-64-v1` `musl` 构建官方 TinyCC `/disk/bin/tcc.elf` 与 `libtcc1.a`，并用 `tcc.elf` 自举编译轻量零依赖 WMOS C99 运行库（`user/sdk/crt0.S` + `user/sdk/libwmos.c` + 16 份标准 C99 头文件覆盖 `stdio`/`stdlib`/`string`/`ctype`/`math`(SSE2)/`unistd`/`fcntl`/`time`/`wmos` -> `/disk/sdk/{crt0.o,libwmos.a,libtcc1.a,include/*.h}`）。
  - `user/cc.rs` 以 `Arc<Vec<u8>>` 缓存 `tcc.elf`，提供 `compile_file`、`compile_and_run` 与 `run_inline`；`fs/mod.rs` 预置 `/home/wmos/Code/{hello.c,fib_sort.c,math_io.c}`；`shell.rs` 扩充至 `150` 条命令（含 `mp3`/`music`/`cc`/`gcc`/`tcc`/`run` 与 `v26.0.0` 新增 `device`），且在命令回退分支自动检索并直接运行 `/disk/bin/<cmd>.elf`。

### 5.28 苹果全形态融合 OS（macOS Sequoia / iPadOS 18 / iOS 18）与零 Root 安卓真核启动套件（`v26.0.0`）

- **三形态自适应外壳引擎与实时多媒体联动（[gfx/plugin.rs](../kernel/src/gfx/plugin.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs), [gfx/player.rs](../kernel/src/gfx/player.rs), [gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `UiPluginId` 扩至 `6` 套外壳：`MacOs`（`macos`）、`IpadOs`（`ipados`）、`Ios`（`ios`）、`Classic`、`Terminal`、`Kiosk`；新增 `UiPluginId::detect_for_display(w, h)`，开机根据物理 GOP 帧缓冲尺寸自动选择形态（竖屏 `h > w` 或窄屏 `w <= 640` 自动进入 `iOS 18`，平板区间 `w <= 960` 进入 `iPadOS 18`，桌面宽屏进入 `macOS Sequoia`）并输出 `[wmos] device form_factor=<phone|tablet|desktop> display=<w>x<h> auto_ui=<id>`（必检启动标记扩至 `43` 项）。
  - **iPadOS 18（`IpadOsPlugin`）**：顶部精简状态栏（时间/日期/`iPadOS 18` 徽章/居中 `••• 分屏` 胶囊/Wi-Fi/语言/搜索/控制中心/100% 电池图标）+ 左侧 `108px` **台前调度（Stage Manager）** 4 槽毛玻璃最近应用栏与 `[双屏分屏]` 按钮 + 大尺寸触控悬浮 Dock + 底部 Home 指示条；支持 `split_view_ipados()`（50/50 左右分屏，`[wmos] ipados split ok`）。
  - **iOS 18（`IosPlugin`）**：竖屏移动设备（如 `640×960`）全幅满铺原生渲染，横屏 PC 预览时自动套用居中钛金属 iPhone 16 Pro 边框与左上角 `Mac | iPad | iPhone` 快速切换胶囊；顶部集成交互式 **灵动岛（Dynamic Island）**（紧凑胶囊实时联动 `MediaPlayerApp::now_playing()` 显示 MP3 曲名与跳动微频谱，点击展开 84px 实时活动卡片支持直接暂停/播放与跳转影音，输出 `[wmos] dynamic island expanded=true|false`）；主屏幕 **SpringBoard** 提供 2×2 **时钟/SMP 监控小组件** + **Apple Music 正在播放渐变小组件**、4 列×3 行 12 应用大图标网格、搜索胶囊、4 槽毛玻璃 Dock 与底部 Home 指示条；打开应用进入全屏单应用视图（`< 主屏幕` / 标题 / `多任务` 切换器覆盖层）。
  - **统一控制中心与 `device` CLI（`desktop.rs`、`apps.rs`、`shell.rs`）**：控制中心新增 `Mac | iPad | iPhone` 三态设备切换栏与真实 **Intel HDA 主音量滑块**（直接调用 `audio::mixer_state()`/`audio::set_volume()`）；`Settings` 扩展至 6 外壳热切换；终端新增 `device <info|auto|mac|ipad|iphone|split|island|home>`（共 `150` 条命令，`sw_vers` 升至 `26.0.0` / `26M2600`，`font_cjk.rs` 同步至 `969` 字模）。
- **零 Root 安卓手机启动器 APK 与移动脚本套件（[android/wmos-launcher/](../android/wmos-launcher/), [tools/android/wmos_android_launcher.sh](../tools/android/wmos_android_launcher.sh), [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md)）**：
  - 针对零售 ARM64 安卓机锁定 Bootloader 无法裸刷 `x86_64` 镜像的硬件现实，交付零外部依赖的原生 Android 应用工程 `com.wmos.launcher`（`minSdk 26`/`targetSdk 34`，支持 `iPhone`/`iPad`/`Mac` 形态选择、内存/核数配置、`DownloadManager` 拉取最新 `wmos.img`、本地 SAF 选择镜像、Termux `RUN_COMMAND` 一键拉起与 VNC/Termux:X11 桥接），CI 使用预装 Android SDK `aapt2`/`javac`/`d8`/`zipalign`/`apksigner` 直接签名构建 `dist/WMOS-Launcher.apk` 并同步打包 `dist/wmos-android-kit.tar.gz`。

### 5.29 物理 Windows PC 裸机实机驱动、GPT+FAT32 UEFI 安装器与安全写盘套件（`v27.0.0`）

- **xHCI USB HID Boot Protocol 键盘与鼠标实时轮询（[drivers/xhci.rs](../kernel/src/drivers/xhci.rs), [drivers/keyboard.rs](../kernel/src/drivers/keyboard.rs), [drivers/mouse.rs](../kernel/src/drivers/mouse.rs), [main.rs](../kernel/src/main.rs)）**：
  - `xhci.rs` 扩展 `Ep0Ring`（`GET_DESCRIPTOR(Config)` 解析 HID Class `0x03` Boot Keyboard/Mouse 接口与 Interrupt IN 端点、`SET_CONFIGURATION`、`SET_PROTOCOL(0)`、`SET_IDLE(0)`、`CONFIGURE_ENDPOINT (TRB_TYPE=12)`）并为每台 USB 键鼠分配独立 Interrupt IN Transfer Ring，初始化成功即输出 `[wmos] usb hid ok kind=keyboard|mouse slot=<n> ep=<n> max_pkt=<n>`；主事件循环调用非阻塞 `xhci::poll_hid()`（原子守卫 `XHCI_HAS_HID` 零开销），将实时 8 字节 Boot 键盘报告（Usage Page `0x07` + 6-key rollover 差分）与鼠标相对位移/滚轮报告分别注入 `keyboard::inject_usb_hid_report()` 与 `mouse::inject_relative()`，首次收到实时事件输出 `[wmos] usb hid active kind=keyboard|mouse`。
- **Realtek RTL8168/8111/8169/8125 + RTL8139 与扩展 Intel `e1000e` 主板有线网卡（[drivers/rtl8169.rs](../kernel/src/drivers/rtl8169.rs), [drivers/rtl8139.rs](../kernel/src/drivers/rtl8139.rs), [drivers/e1000.rs](../kernel/src/drivers/e1000.rs), [drivers/nic.rs](../kernel/src/drivers/nic.rs), [mem/pmm.rs](../kernel/src/mem/pmm.rs)）**：
  - `pmm.rs` 新增 `alloc_contiguous_frames(count)` 分配 4 GiB 以下连续物理 DMA 页帧；`rtl8169.rs` 支持常见 PC 主板 Realtek PCIe 千兆网卡（`0x10EC`: `8168`/`8111`/`8169`/`8136`/`8167`/`8161`/`8162`/`8125`，MMIO 映射至 `0xFFFF_B00A_0000_0000`，16 槽 64 位 DMA 收发环）；`rtl8139.rs` 支持经典 Realtek RTL8139（PCI I/O BAR0 + 12 KiB 连续 WRAP RX 环 + 4 TX 缓冲，并直接在 QEMU `-device rtl8139` 实机验证 DHCP 与 ICMP Ping）；`e1000.rs` 扩展至 Intel `I217/I218/I219/82577/82578/82579/I210/I211` 等 25 款 `e1000e` PCI ID 与 64 位 BAR0 读取；`nic.rs` 按 `E1000 -> Rtl8169 -> Rtl8139 -> VirtioNet` 统一路由。
- **高速批处理 FAT32、真实裸机 GPT+FAT32 UEFI 安装器与 `hwcheck` 硬件审计（[fs/fat32.rs](../kernel/src/fs/fat32.rs), [installer.rs](../kernel/src/installer.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `fat32.rs` 升级为总线感知（`Fat32Volume.bus`、`scan_bus(bus)`、`read_file_region_on(bus, ...)`），并优化 `alloc_chain_vec` 按 FAT 扇区批量合并写入（128x 提速）及 `write_path` 64 扇区（32 KiB）连续簇合并写与看门狗喂狗。
  - `installer.rs` 实现纯 `#![no_std]` IEEE 802.3 CRC32（`0xEDB88320`）、Protective MBR（并从源盘同步复制 Limine BIOS Boot `ef02` LBA `2048..4095`）、主/备 GPT 头与 128 项分区表、符合 UEFI 2.10/EDK2 规范（`>= 65,525` 簇）的 FAT32 EFI 系统分区（`ef00`）格式化，随后挂载目标盘完整复制全部 `/EFI/BOOT/*`、`/boot/*`、`/bin/*`、`/plugins/*`、`/sdk/*`、`/Media/*` 与安装回执 `/wmos-installed.txt`（输出 `[wmos] install ok target=<bus> files=<n> bytes=<total> ...`），默认拒绝覆盖当前活动引导盘（需二次盘或 `--force`）；`run_hwcheck()` 逐项审计 CPU/SMP、内存、GOP 显示、存储控制器、USB HID/PS2、有线网卡并诚实检测未内置驱动的 PCI Wi-Fi（`0x02:0x80`）输出 `[wmos] hwcheck ok score=<p>/<t> usb_hid=<n> nic=<drv> disks=<n>`。
  - `shell.rs` 扩至 `152` 条命令（新增 `hwcheck` 与 `install`，升级 `lsusb` 显示 HID 键盘/鼠标角色与实时报告计数，`sw_vers` 升至 `27.0.0` / `26M2700`，`font_cjk.rs` 同步至 `972` 字模）。
- **Windows 安全 U 盘写盘器与物理 PC 指南（[tools/wmos_flash_usb.ps1](../tools/wmos_flash_usb.ps1), [docs/PC_INSTALL_GUIDE.md](PC_INSTALL_GUIDE.md)）**：
  - 交付 PowerShell 安全写盘脚本（严格过滤 `BusType -eq 'USB'` 且非系统/启动盘，校验 `wmos.img` GPT `"EFI PART"` 与 `SHA256SUMS.txt`，要求管理员权限与大写 `YES` 确认，写入后回读校验 LBA 0/1），随 Release 打包为独立 `wmos_flash_usb.ps1` 与 `wmos-pc-installer-kit.tar.gz`（总计 `14` 项 Release 资产）。

### 5.30 苹果全形态生态精细打磨、触控虚拟键盘、多端接力与自适应设置（`v28.0.0`）

- **毛玻璃苹果触控虚拟软键盘（[gfx/vkb.rs](../kernel/src/gfx/vkb.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 全新 `VirtualKeyboard` 为触控手机（iOS 18）与平板（iPadOS 18）提供完整 QWERTY / `123` 符号页切换、Shift、Backspace、Space、Return、Hide 按键，点击任意按键直接向系统注入真实 `KeyEvent`（驱动 Chrome、QQ、终端、便签、Spotlight 与锁屏密码框），输出 `[wmos] vkb open=true|false` 与 `[wmos] vkb key ok`；iOS 单应用模式下自动通过 `reserved_ios_height()` 收缩应用高度避免遮挡输入框。
- **苹果多端接力（Continuity Handoff）、通知中心、全局亮度调节与触控锁屏（[gfx/desktop.rs](../kernel/src/gfx/desktop.rs), [gfx/plugin.rs](../kernel/src/gfx/plugin.rs)）**：
  - 在 `MacOs ↔ IpadOs ↔ Ios` 间热切换时自动触发 **Continuity Handoff**（输出 `[wmos] continuity handoff from=<old> to=<new> app=<app>`），将当前活跃应用上下文无缝接力并联动 iOS 18 灵动岛动态胶囊通知与通知历史；
  - 新增滑出式毛玻璃 **通知中心与小组件抽屉**（点击 macOS 右上角时钟、iPadOS/iOS 左上角时钟、控制中心 `[通知中心]` 或 `device notif` 呼出，内含实时时钟日期卡、SMP/内存/硬件状态卡与最近 6 条通知记录及 `[清空]` 按钮）；
  - 新增纯整数 **全局屏幕亮度调光（`40%..=100%`）**（`apply_brightness_dimmer()` 在合成器末尾全局叠层生效，支持控制中心滑块、设置面板滑块与 `device brightness <40..100>`）；
  - 升级 **触控友好毛玻璃锁屏**（允许锁屏态指针交互，新增 `[解锁屏幕]`、`[触控键盘]` 按钮及手机/平板一键 `[触控快捷解锁 (wmos)]` 胶囊）。
- **macOS / iPadOS 18 / iOS 18 视觉精修与窄屏自适应（[gfx/plugin.rs](../kernel/src/gfx/plugin.rs), [gfx/apps.rs](../kernel/src/gfx/apps.rs), [gfx/player.rs](../kernel/src/gfx/player.rs), [gfx/chat.rs](../kernel/src/gfx/chat.rs)）**：
  - **macOS Sequoia & iPadOS 18 Dock**：悬停图标上浮 `-6px` 并弹出居中毛玻璃应用名称气泡（`last_hovered_dock` 变更触发零冗余重绘）；
  - **iPadOS 18 台前调度与双屏分屏**：台前调度卡片升级为带红黄绿迷你交通灯与顶栏的拟真缩略窗口，分屏支持 **50/50 ↔ 65/35** 比例热切换（`[wmos] ipados split ok ... ratio=50/50|65/35`）并在双窗间绘制垂直白色毛玻璃分隔抓手胶囊，状态栏集成 `[键盘]` 按钮；
  - **iOS 18 SpringBoard 与第 2 页 App 资源库**：为全部 SpringBoard 图标文字增加高对比深色毛玻璃衬底胶囊彻底消除亮壁纸上的白字对比度不足；新增底部页面指示点（`• ◦`）与 **第 2 页 App 资源库（App Library）**（生产力/影音通信/系统硬件 3 张 2×2 分类文件夹卡 + 底部苹果多端接力 `Mac / iPad / iPhone` 切换卡）；单应用顶栏集成 `[键盘]` 胶囊；
  - **自适应苹果系统设置 & 窄屏排版**：`SettingsApp` 重构为 4 分类（外观形态/多端接力/声音显示/硬件装机）自适应侧栏（`cw >= 460`）或顶栏标签（`cw < 460`）+ 圆角分组卡片；终端 `render_terminal_content` 新增像素级软换行（`collect_wrapped_terminal_rows`）消除 iPadOS 50/50 分屏与窄屏手机下的文本截断；`MediaPlayerApp` 在窄窗/分屏（`<640px`）默认收起 202px 边栏留出全幅播放舞台（仍可按 `[库]` 手动开关）；`ChatApp` 窄窗自动紧凑化联系人列宽；`Launchpad` 自适应 3/4/5 列网格；
  - `device` CLI 扩展 `kb|notif|page <1|2>|brightness <40..100>|continuity <on|off>`，`sw_vers` 升至 `28.0.0` / `26M2800`，`font_cjk.rs` 同步至 `975` 字模，安卓启动器 APK 同步升级至 `v28.0.0`（`versionCode 2800`）。

### 5.31 全局中文拼音输入法、真·局域网超级终端（隔空投送/通用剪贴板/任务流转）与 iOS 智能交互（`v29.0.0`）

- **系统级全局中文拼音输入法与触控软键盘中文候选条（[gfx/ime.rs](../kernel/src/gfx/ime.rs), [gfx/vkb.rs](../kernel/src/gfx/vkb.rs), [gfx/chat.rs](../kernel/src/gfx/chat.rs), [gfx/browser.rs](../kernel/src/gfx/browser.rs), [gfx/apps.rs](../kernel/src/gfx/apps.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 将 `PinyinIme` 升级为系统级全局引擎（内置 76 组高频多字中文词组如 `nihao -> 你好`、`chaoji -> 超级终端`、`geikong -> 隔空投送` 及 350+ 完整 A–Z 单音节、前缀联想与翻页），字库 [font_cjk.rs](../kernel/src/gfx/font_cjk.rs) 同步扩展至 `1,266` 字模；
  - 任意界面按 `Ctrl+Space` 或点击触控软键盘 `[中/EN]` 键全局开关中文输入，在 `WMOS QQ`、`Google Chrome`、`TextEdit`、`Finder 重命名` 与 `Spotlight` 均支持直接输入中文并完整兼容 UTF-8 剪贴板粘贴；实体键盘输入时弹出毛玻璃浮动选词栏（支持 `1..6` / 空格 / `-` / `=` / 鼠标点选），开启虚拟软键盘时自动在键盘顶部挂载 30px iOS 风格中文候选条并点选上屏；macOS 顶栏同步亮起翡翠绿 `[拼]` 指示徽章。
- **真·局域网超级终端、隔空投送（WMOS Drop）、通用剪贴板与跨设备任务流转（[net/superdev.rs](../kernel/src/net/superdev.rs), [net/mod.rs](../kernel/src/net/mod.rs), [tools/wmos_superdevice.py](../tools/wmos_superdevice.py), [desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - 实现纯 Rust `#![no_std]` 双协议局域网互联总线：**UDP `:19996`** 承载 `WMOS-SD1` 设备发现（`HELLO`/`HERE`）、双向通用剪贴板（`CLIP`）与跨设备任务流转（`HANDOFF` 远程直开网址/影音/应用）；**TCP `:19997`** 承载 `WMOS-DROP1` 二进制文件双向隔空投送（主动发出 + 非阻塞后台监听直存 `/home/wmos/Downloads/` 并自动刷新 Finder 与弹窗提醒）；
  - 新增鸿蒙式毛玻璃 **超级终端雷达面板**（中心本机发光球体 + 附近设备在线卡片 + 一键 `[连接]`/`[推剪贴板]`/`[隔空投送]`/`[任务流转]` + `[扫描附近设备]`，可从控制中心、iOS 第 2 页或 `superdev open` 呼出）；
  - 交付零依赖跨平台伴侣端 [tools/wmos_superdevice.py](../tools/wmos_superdevice.py)（随 `wmos-android-kit.tar.gz` 与 `wmos-pc-installer-kit.tar.gz` 一并打包，Windows / macOS / Linux / Android Termux 开箱直连 WMOS）；新增 `superdev` / `airdrop` / `drop` / `ime` 命令（总计 `156` 条命令，`sw_vers` 升至 `29.0.0` / `26M2900`）。
- **iOS 18 智能叠放小组件、触摸滑动手势与图标编辑模式（[gfx/plugin.rs](../kernel/src/gfx/plugin.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - iOS 18 左上角 2×2 小组件升级为 **3 卡片交互式智能叠放（Smart Stack）**：点击依次切换「时钟 & SMP 监控」→「晴朗天气 22°C & 日历」→「超级终端实时在线设备雷达」（右侧附 3 点竖向指示器）；
  - 支持主屏左右滑动手势切换「第 1 页 SpringBoard ↔ 第 2 页 App 资源库」、顶栏右/左边缘下拉手势分别呼出控制中心与通知中心、底部上滑回主屏；支持右键或 `device edit` 进入主屏图标编辑重排模式（点击两个图标即可互换位置）。

### 5.32 PCIe USB 3.0 U 盘直读直写（`/usb/`）、Chrome v2 交互式网页引擎、原生日历提醒与 ACPI FADT 电源控制（`v30.0.0`）

- **真实 PCIe xHCI USB 3.0 Mass Storage（BOT/SCSI）与即插即用 `/usb/` FAT32 优盘（[drivers/xhci.rs](../kernel/src/drivers/xhci.rs), [drivers/block.rs](../kernel/src/drivers/block.rs), [fs/fat32.rs](../kernel/src/fs/fat32.rs), [fs/mod.rs](../kernel/src/fs/mod.rs), [gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `xhci.rs` 扩展配置描述符解析识别 USB Mass Storage Class（`0x08/0x06/0x50`），为 Bulk OUT（`EP Type=2`）与 Bulk IN（`EP Type=6`）分配独立传输环与 4 KiB DMA 缓冲并下发 `CONFIGURE_ENDPOINT`，完整实现同步 Bulk-Only Transport（31B CBW -> Data -> 13B CSW，等待期间无缝分发共享事件环中的并发 USB HID 键鼠事件）与 SCSI `INQUIRY`、`TEST UNIT READY`/`REQUEST SENSE`、`READ CAPACITY(10)`、`READ(10)`、`WRITE(10)`（输出 `[wmos] usb msc ok slot=... ep_in=... ep_out=... sectors=... model=...`）。
  - `block.rs` 新增 `BlockBus::Usb` 与 `register_usb_disk()`；`fat32.rs` 补齐标准 MBR 分区表（`0x0B/0x0C/0x0E`）与 GPT Microsoft Basic Data GUID 识别，支持多挂载前缀（`disk` / `usb`）；`fs/mod.rs` 新增 `USBFS` 并打通 `/usb/` 全套读/写/创建目录/删除，开机自动挂载并输出 `[wmos] usb fat32 ok files=...`，Finder 左侧栏新增 `USB 优盘`（`FINDER_SIDEBAR_ITEMS = 11`），终端新增 `usb [info|ls|cat]` 及 `blktest usb`、`ls /usb`、`df`。
- **真实 ACPI FADT（`"FACP"`）与 DSDT `_S5` 硬件电源管理（[arch/acpi.rs](../kernel/src/arch/acpi.rs), [arch/cpu.rs](../kernel/src/arch/cpu.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `acpi.rs` 同步解析 XSDT/RSDT 中的 FADT（提取 `PM1a_CNT_BLK`、`PM1b_CNT_BLK`、`X_DSDT`/`DSDT` 与 `RESET_REG`）并扫描 DSDT AML `_S5_` 包解码 `SLP_TYPa`，开机输出 `[wmos] acpi fadt ok pm1a=... slp5=... s5=... reset=...`；`cpu::shutdown()` 与 `cpu::reboot()` 统一委托给 `acpi::shutdown()`/`acpi::reboot()`（优先写入 FADT `PM1a_CNT_BLK` / `RESET_REG`，并保留 PCI `0xCF9`、8042 `0x64` 与 QEMU/Bochs 端口回退）；终端新增 `acpi` 诊断命令。
- **苹果原生 `日历与提醒 Calendar`（Dock #13，`Calendar.app`）与灵动岛实时倒计时（[gfx/calendar.rs](../kernel/src/gfx/calendar.rs), [gfx/icons.rs](../kernel/src/gfx/icons.rs), [gfx/plugin.rs](../kernel/src/gfx/plugin.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs), [pkg/mod.rs](../kernel/src/pkg/mod.rs)）**：
  - `APP_COUNT` 扩至 `13`（`CATALOG = 13`），`icons.rs` 新增动态展示当日 CMOS RTC 日期数字的红顶白底苹果日历 Squircle 图标；`calendar.rs` 基于纯整数 Gregorian/Sakamoto 日历算法提供月历网格、今天高亮、待办事件圆点、支持全局中文拼音输入且持久化至 `/disk/reminders.cfg` 的提醒清单，以及 `25m`/`5m` 专注番茄计时器；
  - 实时双向联动系统外壳：专注计时运行期间 **iOS 18 灵动岛** 自动切换为琥珀色实时倒计时胶囊（结束自动响铃并弹窗），**iOS 18 智能叠放卡 2** 与 **通知中心** 实时展示下一条未完成待办；iOS 18 主屏保持 4×3 12 格无溢出（默认把日历放在第 1 屏，全部 13 应用可在第 2 页 App 资源库访问）；新增 `calendar`、`remind [list|add|done|del]`、`timer [start|toggle|stop|status]` 命令（共 `161` 条命令，`sw_vers` 升至 `30.0.0` / `26M3000`，字库 `1,268` 字模）。
- **Chrome 浏览器 v2 引擎：CSS 样式卡片、远程 `<img>`、交互式表单/QuickJS DOM 事件、HTTP/HTTPS `POST` 与网页下载（[gfx/browser.rs](../kernel/src/gfx/browser.rs), [net/tcp.rs](../kernel/src/net/tcp.rs), [net/tls.rs](../kernel/src/net/tls.rs)）**：
  - `net/tcp.rs` 新增 `http_post_body_host`，`net/tls.rs` 新增 `https_post_with_meta`；`browser.rs` 扩展 `PageBlock::{StyledCard, FormInput, ActionButton}` 与内联 CSS 颜色解析（`#RRGGBB`/`#RGB`/颜色名），支持拉取并内联渲染远程 HTTP/HTTPS `<img src="...">`（`[wmos] chrome img ok`），支持点击网页 `<input>` 输入（含全局中文拼音 IME）、`<button onclick="...">` 注入实时 `document.getElementById(id).value` 至 Ring-3 QuickJS 执行（`[wmos] chrome dom click ok`）、`<form method="post|get">` 真实提交（`[wmos] chrome form post ok`）以及 `chrome download <url>` 直存 `/home/wmos/Downloads/`（`[wmos] chrome download ok`）。

### 5.33 全算法 WebPKI TLS 1.3（RSA-2048/4096 + NIST P-256 ECDSA）、macOS 虚拟桌面调度中心、音量 HUD、相册网格/投送与优盘备份还原（`v31.0.0`）

- **纯 Rust `#![no_std]` RSA-2048/4096（PKCS#1 v1.5 + RSASSA-PSS-SHA256）与 NIST P-256 ECDSA-SHA256 全栈 WebPKI 验签（[crypto/rsa.rs](../kernel/src/crypto/rsa.rs), [crypto/p256.rs](../kernel/src/crypto/p256.rs), [crypto/x509.rs](../kernel/src/crypto/x509.rs), [crypto/ca.rs](../kernel/src/crypto/ca.rs), [net/tls.rs](../kernel/src/net/tls.rs)）**：
  - `rsa.rs` 采用零浮点 64-bit limb CIOS 蒙哥马利模幂实现 `modpow_be`、`verify_pkcs1v15_sha256`（X.509 `1.2.840.113549.1.1.11` 与 TLS `0x0401`）及 `verify_pss_sha256`（MGF1-SHA256，`saltLen=32`，对应 TLS 1.3 `rsa_pss_rsae_sha256` `0x0804`），开机通过真实 RSA-2048 验签与篡改拒收自检（`[wmos] crypto rsa selftest ok`）；
  - `p256.rs` 实现 NIST `secp256r1` 4-limb CIOS 蒙哥马利 `Fp`/`Fn` 运算、曲线点验证、Jacobian 射影坐标倍点/加点与 Shamir `u1*G + u2*Q` 同步标量乘、ASN.1 DER `(r, s)` 解析及 `verify_ecdsa_sha256`（X.509 `1.2.840.10045.4.3.2` 与 TLS 1.3 `ecdsa_secp256r1_sha256` `0x0403`），开机通过 P-256 验签与篡改拒收自检（`[wmos] crypto p256 selftest ok`）；
  - `x509.rs` 扩展解析 `CertSigAlg`、RSA SPKI `(n, e)` 与 P-256 `65B` 非压缩公钥；`ca.rs` `verify_chain` 现对 Ed25519、RSA-PKCS1/PSS-SHA256 与 ECDSA-P256-SHA256 全算法执行链式密码学验签并在验签失败时强制拒绝；`tls.rs` `verify_tls13_cert_verify` 完整覆盖 `0x0807` / `0x0804` / `0x0809` / `0x0401` / `0x0403` 并在串口输出追加 `ca_sig=... cv_sig=... sig_alg=...`。
- **macOS Sequoia 调度中心（Mission Control 虚拟桌面 Spaces 1..4）与实时苹果音量 HUD 胶囊（[gfx/desktop.rs](../kernel/src/gfx/desktop.rs), [gfx/plugin.rs](../kernel/src/gfx/plugin.rs), [drivers/keyboard.rs](../kernel/src/drivers/keyboard.rs)）**：
  - 新增 4 组独立虚拟桌面窗口可见态（`active_space` / `space_vis`），支持 `F6`、顶栏紧凑毛玻璃 `[桌1..桌4]`/`[S1..S4]` 徽章、快捷键 `Ctrl+1..4` 或终端 `space <1..4|overview>` 实时切换桌面与打开全屏调度中心概览（`[wmos] space switch id=<1..4>`、`[wmos] mission control open=true|false`）；
  - 音量调节（控制中心、系统设置、`audio vol|mute|unmute`）实时在底栏上方弹出 16 格毛玻璃苹果音量 HUD 胶囊并在 ~1.6s 后自动淡出。
- **影音播放器相册网格（`Photos`）、一键隔空投送（`AirDrop`）与优盘备份还原/安全弹出（[gfx/player.rs](../kernel/src/gfx/player.rs), [fs/mod.rs](../kernel/src/fs/mod.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `player.rs` 顶栏新增 `[相册]` 3 列卡片式照片网格视图（`play gallery` -> `[wmos] player gallery open=true`）与 `[投送]` 一键经局域网超级终端向最近设备隔空投送当前影音/照片（`[wmos] player airdrop ok`）；
  - `fs/mod.rs` 新增 `unmount_usb_fat32()`，终端扩展 `usb eject`（`[wmos] usb eject ok`）与 `usb mount`（`[wmos] usb mount ok files=...`），并新增 `backup save|restore [/usb/wmos-backup.cfg]` 一键将主机名、语言、主题、日历提醒与企业根 CA 备份至优盘/硬盘并可随时还原（`[wmos] backup save ok` / `[wmos] backup restore ok`）；Shell 命令数增至 `163` 条（`sw_vers` 升至 `31.0.0` / `26M3100`）。

### 5.34 长视频分块连续流式播控、多文件 C99 `make` 工程构建与安卓原生超级终端伴侣（`v32.0.0`）

- **突破 32 帧上限的长视频分块连续流式播控与任意时间轴跳转（[user/wmos_ffdec.c](../user/wmos_ffdec.c), [gfx/player.rs](../kernel/src/gfx/player.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `wmos_ffdec.c` 在 `av_seek_frame` 后新增视频/音频帧级精确 PTS 过滤（跳过 `< start_ms` 的关键帧前置帧），确保对任意长 MP4/MKV/WebM 按毫秒 `start_ms` 切块无缝衔接；
  - `MediaPlayerApp` 新增 `window_start_ms`/`window_end_ms`/`stream_chunk` 流式窗口状态与 `load_video_window()`：在 `tick()` 播完当前 16 帧窗口时若 `window_end_ms + 80 < probe.duration_ms` 即自动解码并无缝切换至下一时间窗（输出 `[wmos] media stream window path=... start_ms=... end_ms=... total_ms=... frames=... chunk=...`），时间轴进度条与拖动跳转均基于全局总时长实时寻址；终端新增 `play --stream <path>`（输出 `[wmos] media stream ok path=... chunks=... frames=... total_ms=...`）。
- **多文件 C99 工程编译与原生 `make` 构建工具（[user/cc.rs](../kernel/src/user/cc.rs), [fs/mod.rs](../kernel/src/fs/mod.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `cc.rs` 新增 `compile_multi()`（自动附加源码目录 `-I<dir>` 并将多份 `.c` 文件一并交给 Ring-3 TinyCC 静态链接为独立 ELF64，输出 `[wmos] cc multi ok files=... out=... bytes=...`）与 `run_makefile()`（解析 `TARGET`/`SRCS`/`CFLAGS` 及 `make clean`，输出 `[wmos] make ok dir=... target=... files=... bytes=...`）；
  - `fs/mod.rs` 预置完整多文件 C99 示例工程 `/home/wmos/Code/project/{Makefile,math_util.h,math_util.c,main.c}`，`shell.rs` 扩展 `cc`/`gcc`/`tcc` 支持多源文件并新增 `make` 命令（总计 `164` 条命令，`sw_vers` 升至 `32.0.0` / `26M3200`）。
- **安卓 `WMOS-Launcher.apk v32.0.0` 原生内置超级终端 LAN 伴侣面板（[MainActivity.java](../android/wmos-launcher/src/com/wmos/launcher/MainActivity.java), [AndroidManifest.xml](../android/wmos-launcher/AndroidManifest.xml)）**：
  - 在零外部依赖纯 Android SDK 启动器内直接集成「超级终端局域网伴侣」卡片（目标 IP 输入框 + `[发现 WMOS]` UDP `:19996` `HELLO`/`HERE` 自动探测 + `[推剪贴板]` UDP `:19996` `CLIP` 实时推送 + `[隔空投送]` SAF 文件选择器直连 TCP `:19997` `WMOS-DROP1` 二进制上传），无需额外脚本即可在零售安卓手机上与 PC 端 WMOS 无线互联。

### 5.35 Phase A 商用日用核心打磨：GB2312 一级全字库、连续整句拼音、Browser v3、TCP 滑动窗口、4 通道软件混音与视频流预取（`v33.0.0`）

- **全 GB2312 一级常用汉字字库与动态规划连续整句拼音 IME（[tools/gen_cjk_font.ps1](../tools/gen_cjk_font.ps1), [gfx/font_cjk.rs](../kernel/src/gfx/font_cjk.rs), [gfx/ime.rs](../kernel/src/gfx/ime.rs)）**：
  - `gen_cjk_font.ps1` 自动枚举全部 GB2312 一级区位（`0xB0..=0xD7`、`0xA1..=0xFE`）及源码扫描字符，生成 **`3,785`** 枚中文点阵字模（覆盖 99%+ 日常中文阅读与输入需求）；
  - `PinyinIme` 词库扩充至 `140` 组多字词组、缓冲上限增至 `32` 字母，新增动态规划多音节连续整句切分 `segment_sentence()`（如 `woshizhongguoren -> 我是中国人`）与内存自学习词频提升（`user_freq`），`ime test <query>` 串口输出 `[wmos] ime test query=... matches=... top=...`。
- **Chrome v3 浏览器引擎：持久化 Cookie Jar、RFC 1952 GZIP/Chunked、3xx 重定向与 QuickJS `fetch()` 网络桥接（[net/cookie.rs](../kernel/src/net/cookie.rs), [gfx/png.rs](../kernel/src/gfx/png.rs), [net/tcp.rs](../kernel/src/net/tcp.rs), [net/tls.rs](../kernel/src/net/tls.rs), [gfx/browser.rs](../kernel/src/gfx/browser.rs)）**：
  - 新增 IRQ 安全持久化 Cookie 罐 `net/cookie.rs`（落盘 `/disk/cookies.cfg`，开机由 `kmain` 自动加载；支持 `Set-Cookie` 解析、`Cookie` 请求头注入及终端 `chrome cookies [clear]`，串口输出 `[wmos] cookie set host=... name=...`、`[wmos] chrome cookies count=...`）；
  - `gfx/png.rs` 导出 `inflate_raw()` 与 `decompress_gzip()`（RFC 1952 GZIP 头校验 + DEFLATE + IEEE CRC32）；`tcp.rs` / `tls.rs` 全面支持 `Accept-Encoding: gzip, identity`、`Transfer-Encoding: chunked`、`Content-Encoding: gzip`（`[wmos] http gzip ok raw=... plain=...`）与 `301/302/303/307/308` 自动重定向；
  - `browser.rs` 新增双通道 QuickJS `fetch(url)` 实时网络桥接（Pass 1 采集脚本请求、内核执行真实 HTTP/HTTPS 抓取并自动携带 Cookie/GZIP 解码、Pass 2 注入 `__WMOS_FETCH__` 输出实时 DOM，串口输出 `[wmos] chrome fetch ok url=... bytes=...` 与 `[wmos] chrome fetch dom ok len=...`）及 CSS `border`/`border-color` 样式卡解析。
- **TCP 4 段滑动窗口流水线 + RTO 重传、4 通道 16-bit 软件混音器与双缓冲视频流预取（[net/tcp.rs](../kernel/src/net/tcp.rs), [drivers/audio.rs](../kernel/src/drivers/audio.rs), [gfx/player.rs](../kernel/src/gfx/player.rs)）**：
  - `TcpStream::send_all` 升级为 4 段并发滑动窗口流水线（`MSS = 1440`、`WIN_SEGS = 4`）+ Go-Back-N `60`-tick RTO 自动重传；
  - `drivers/audio.rs` 新增 IRQ 安全 4 通道 16-bit 饱和 PCM 软件混音器（`MIXER` 在 `push_dma_chunk` 中与主音轨同步重采样叠加防削波）及 `audio mixtest` 诊断自测（混音 440 Hz + 659 Hz 双声道，输出 `[wmos] audio mixer ok channels=2 active=... samples=2048 peak=...`）；
  - `MediaPlayerApp` 新增 `prefetched_window` 双缓冲视频预取机制：播至当前 16 帧窗口中点时预解码下一时间窗（`[wmos] media prefetch ok`），窗口切换时零等待瞬间切换（`[wmos] media prefetch swap`）。

### 5.36 Phase B 多任务应用生态基建：POSIX `AF_UNIX`/`poll`/`epoll`/`clone`/`futex`、异步后台进程与原生 Ring-3 WindowServer 图形合成 IPC（`v34.0.0`）

- **真实 POSIX IPC、事件循环、共享地址空间线程与异步后台进程（[arch/syscall.rs](../kernel/src/arch/syscall.rs), [user/proc.rs](../kernel/src/user/proc.rs), [user/ipc_test.c](../user/ipc_test.c), [shell.rs](../kernel/src/shell.rs)）**：
  - `syscall.rs` 补齐 Linux x86_64 高级 IPC 与并发系统调用：`SYS_SOCKET (41)` / `SYS_CONNECT (42)` / `SYS_ACCEPT (43)` / `SYS_ACCEPT4 (288)` / `SYS_SENDTO (44)` / `SYS_RECVFROM (45)` / `SYS_BIND (49)` / `SYS_LISTEN (50)` / `SYS_SOCKETPAIR (53)`（完整 `AF_UNIX` 命名本地套接字与双向配对通道）、`SYS_POLL (7)` / `SYS_PPOLL (271)`、`SYS_EPOLL_CREATE (213)` / `SYS_EPOLL_CREATE1 (291)` / `SYS_EPOLL_CTL (233)` / `SYS_EPOLL_WAIT (232)` / `SYS_EPOLL_PWAIT (281)`、`SYS_FUTEX (202)`（真实内存字比较 `FUTEX_WAIT`/`FUTEX_WAKE`）以及共享 `CR3` 页表的真实 Ring-3 线程入口 `SYS_CLONE (56)`（`enter_user_thread_trampoline`）；
  - `user/proc.rs` 新增非阻塞后台作业队列 `BG_JOBS`（`spawn_bg()` / `poll_bg_jobs()`），终端 `spawn <elf> [args...] &` 立即返回 PID 并由桌面主循环异步调度执行（串口输出 `[wmos] proc bg start pid=...` 与 `[wmos] proc bg done pid=... exit=...`）；
  - 随镜像构建纯 `x86-64-v1` `musl` 实测程序 `/disk/bin/ipc_test.elf`（`ipctest` 命令）端到端校验上述全部 POSIX IPC 与多线程原语。
- **原生 Ring-3 WindowServer 图形合成 IPC 与 C99 GUI App SDK（[gfx/winsrv.rs](../kernel/src/gfx/winsrv.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs), [user/sdk/include/wmos_gui.h](../user/sdk/include/wmos_gui.h), [user/demos/gui_demo.c](../user/demos/gui_demo.c)）**：
  - 新增 `kernel/src/gfx/winsrv.rs` 合成服务（最多同时托管 8 个 Ring-3 独立图形窗口，支持 macOS Sequoia 抗锯齿圆角标题栏、交通灯关闭按钮、拖拽移动、聚焦置顶、RGB32 表面直接光栅化与鼠标/键盘事件队列），对应新增 `SYS_WMOS_WIN_OPEN (510)`、`SYS_WMOS_WIN_PRESENT (511)`、`SYS_WMOS_WIN_POLL (512)`、`SYS_WMOS_WIN_CLOSE (513)` 系统调用；
  - 随 `/disk/sdk/include/wmos_gui.h` 发布零依赖 C99 GUI SDK，并在 `/home/wmos/Code/gui_demo.c` 预置完整图形演示程序（支持本机 TinyCC 直接 `cc /home/wmos/Code/gui_demo.c -o /disk/bin/gui_demo.elf` 编译后直接运行创建真实桌面窗口），终端新增 `winsrv [list|close <id>|clear]` 与 `ipctest` 命令（总计 `166` 条命令，`sw_vers` 升至 `34.0.0` / `26M3400`）。

### 5.37 Phase C 现代硬件与原生 ARM64 架构飞跃：Linux `ext4` 读写、`VirtIO-GPU` 2D、ACPI/CPUID 电源与原生 `aarch64-unknown-none` 内核（`v35.0.0`）

- **纯 Rust `#![no_std]` 原生 Linux `ext4` 读写文件系统（[fs/ext4.rs](../kernel/src/fs/ext4.rs), [fs/mod.rs](../kernel/src/fs/mod.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 完整解析 `ext4` Superblock（魔数 `0xEF53`）、块组描述符表（BGDT）、Inode 表、Extent Tree（`EXT4_EXTENTS_FL` `0x80000` / 魔数 `0xF30A`）及直接块与 `ext4_dir_entry_2` 目录项；支持真实文件创建与改写（Group 0 Inode/Block 位图分配、Extent 写入、目录尾记录切分插入及 BGDT/Superblock 空闲计数同步）；
  - 开机自动扫描非 FAT32 块设备挂载至 `/ext4/`（输出 `[wmos] ext4 ok bus=... label=... blocks=... block_size=... files=...`），打通 `ls /ext4`、`cat /ext4/...`、`write /ext4/...` 与 `ext4 [info|ls|cat <file>]` 命令。
- **VirtIO 1.0 Modern PCI `VirtIO-GPU` (`0x1AF4:0x1050`) 2D 硬件显示驱动（[drivers/virtio_gpu.rs](../kernel/src/drivers/virtio_gpu.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 复用 `VirtioTransport` 与 `SplitVirtqueue` 控制队列（Queue 0），完整执行 `GET_DISPLAY_INFO (0x0100)` → `RESOURCE_CREATE_2D (0x0101)` → `RESOURCE_ATTACH_BACKING (0x0106)` → `SET_SCANOUT (0x0103)` → `TRANSFER_TO_HOST_2D (0x0105)` → `RESOURCE_FLUSH (0x0104)` 硬件显存提交链路，开机输出 `[wmos] virtio-gpu ok scanout=... res_id=1 flush=ok`，终端新增 `gpu [info|flush]`（`[wmos] virtio-gpu flush ok=true`）。
- **真实 CPUID/ACPI 电源与性能档位管理（[arch/power.rs](../kernel/src/arch/power.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 实时读取 CPUID `0x06`（DTS/Turbo/HWP）、CPUID `0x16`（CPU 基准/睿频 MHz）与 ACPI FADT 状态，支持 `power [status|perf|balanced|eco]` 动态切换系统性能/均衡/省电档位（`[wmos] power ok`、`[wmos] power status`、`[wmos] power profile=...`）。
- **真实原生 `aarch64-unknown-none` ARM64 微内核移植（[kernel-aarch64/](../kernel-aarch64/)）**：
  - 独立 100% Rust Stable `#![no_std]` ARM64 微内核 crate（入口加载地址 `0x40080000`），内置 ARM64 启动汇编、PL011 UART (`0x0900_0000`) 双向串口、ARM64 系统寄存器探测（`CurrentEL`/`MIDR_EL1`/`CNTFRQ_EL0`/`CNTVCT_EL0`）、VirtIO-MMIO 总线扫描（`0x0A00_0000`）、纯 Rust SHA-256 自检、交互式 `wsh-arm64` 命令行（`help`/`uname`/`cpuinfo`/`timer`/`virtio`/`sha256`/`poweroff`）及真实 ARM PSCI `HVC #0` `SYSTEM_OFF (0x8400_0008)` 关机；
  - 由 CI 自动交叉编译产出 **`dist/wmos-aarch64.bin`** 与 **`dist/wmos-aarch64-avf.tar.gz`**（面向 Android 13–15 AVF/pKVM、QEMU ARM64 与 Apple Silicon 虚拟机），并纳入 **Stage 7 (`qemu-system-aarch64 -M virt -cpu cortex-a72`)** 自动化实机启动验证；x86_64 Shell 命令数增至 `169` 条（`sw_vers` 升至 `35.0.0` / `26M3500`）。

### 5.38 Phase D 终极商用收官：802.11 WPA2-PSK / USB 蓝牙 HCI、零知识 E2EE 云同步、TCC + 系统钥匙串、WebAssembly 1.0 + `<canvas>` 2D 与安卓双架构 APK（`v36.0.0`）

- **IEEE 802.11i WPA2-PSK 4 次握手加密栈与 USB Bluetooth HCI/BLE 框架（[drivers/wifi.rs](../kernel/src/drivers/wifi.rs), [drivers/bt.rs](../kernel/src/drivers/bt.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `drivers/wifi.rs` 探测 PCI 802.11 无线网卡（`0x02:0x80`），并纯 Rust `#![no_std]` 实现 FIPS 180-4 SHA-1、HMAC-SHA1、RFC 2898 PBKDF2-HMAC-SHA1（4096 轮 IEEE 802.11i 官方向量校验 PMK `f42c6fc52df0ebef...`）、PRF-384 推导 48 字节 PTK（`KCK||KEK||TK`）与 EAPOL-Key Msg2 HMAC-SHA1-128 MIC 构造/验签/防篡改自检（`[wmos] wifi wpa2 selftest ok`），提供 `wifi [status|scan|selftest|connect <ssid> <pass>]`；
  - `drivers/bt.rs` 探测 xHCI USB 蓝牙 HCI 控制器（`Class 0xE0/0x01/0x01`），实现蓝牙 Core Spec v5.x HCI 命令封包（`HCI_Reset`/`Read_BD_ADDR`/`LE_Set_Scan_Enable`）与 `HCI_LE_Advertising_Report (0x3E/0x02)` BLE 邻近广播解析自检（`[wmos] bt hci ok cmds=3 ble_adv_parsed=true`），提供 `bt [info|scan|selftest]`。
- **端到端零知识加密云同步（[net/cloud.rs](../kernel/src/net/cloud.rs), [tools/wmos_cloud_sync.py](../tools/wmos_cloud_sync.py), [shell.rs](../kernel/src/shell.rs)）**：
  - `cloud login <url> <user> <pass>` 本地以 PBKDF2-HMAC-SHA256 派生 256 位主密钥（永不离开终端）；`cloud push` 将本地文档、日历提醒与 Cookie 打包并以随机 Nonce 的 RFC 8439 ChaCha20-Poly1305 加密为 `WMOS-CLOUD1:<hex>` 密文信封上传（`POST /cloud/vault/<user>`）；`cloud pull` 拉取密文本地鉴权解密并完整还原；配套交付零依赖 Python 3 自托管零知识同步服务端 `tools/wmos_cloud_sync.py`。
- **苹果式 TCC 应用隐私权限数据库与 ChaCha20-Poly1305 系统钥匙串（[auth/keychain.rs](../kernel/src/auth/keychain.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 系统钥匙串将 `(service, account, secret)` 以 ChaCha20-Poly1305 加密落盘 `/disk/keychain.enc`（`WMOS-KC1:<hex>`，磁盘严禁出现明文），提供 `keychain [list|set|get|del]`；
  - TCC 隐私框架按应用与能力（`files`/`network`/`audio`/`usb`/`clipboard`）持久化授权策略至 `/disk/tcc.cfg`，提供 `privacy [list|grant|revoke|check]`（别名 `tccdb`，不与 TinyCC `tcc` 冲突）。
- **纯 Rust WebAssembly 1.0 MVP 解释器与 Chrome HTML `<canvas>` 2D 引擎（[user/wasm.rs](../kernel/src/user/wasm.rs), [gfx/browser.rs](../kernel/src/gfx/browser.rs), [fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - `user/wasm.rs` 完整解码标准 `\0asm` v1 `.wasm` 模块（Type/Function/Memory/Export/Code 段）与纯整数字节码虚拟机（`local.*`/`i32.*`/`i64.*`/`block`/`loop`/`if`/`else`/`br`/`br_if`/`call`/`return`/`i32.load`/`i32.store`），开机自检 `add(17,25)=42` 与 `fib(10)=55`（`[wmos] wasm selftest ok`），预置 `/home/wmos/Code/fib.wasm` 支持 `wasm run /home/wmos/Code/fib.wasm fib 12`（输出 `144`）；
  - `browser.rs` 新增 `<canvas width="W" height="H">` 与 QuickJS `getContext('2d')`（`fillStyle`/`fillRect`/`clearRect`）实时离屏光栅化渲染（`[wmos] chrome canvas ok w=... h=... ops=...`）；Shell 命令总计增至 `175` 条（`sw_vers` 升至 `36.0.0` / `26M3600`）。
- **安卓 `WMOS-Launcher.apk v36.0.0` 双架构（`x86_64` / 原生 `ARM64`）启动切换（[MainActivity.java](../android/wmos-launcher/src/com/wmos/launcher/MainActivity.java), [AndroidManifest.xml](../android/wmos-launcher/AndroidManifest.xml)）**：
  - 新增「`x86_64 完整苹果桌面 (wmos.img)` ↔ `ARM64 原生微内核 (wmos-aarch64 / AVF)`」架构一键切换按钮，自动联动下载源、Termux 初始化命令与 `qemu-system-aarch64` 启动指令。

### 5.39 核心架构升级 Wave 1：硬件定时器硬抢占 Ring-3 并发调度、ELF64 `.so` 动态链接器、硬件 `#PF` 按需分页/文件 `mmap` 与 `NX`/`SMEP`/`W^X`/`ASLR`（`v37.0.0`）

- **定时器硬抢占 Ring-3 多进程并发调度器（[user/r3sched.rs](../kernel/src/user/r3sched.rs), [arch/idt.rs](../kernel/src/arch/idt.rs), [arch/syscall.rs](../kernel/src/arch/syscall.rs), [user/preempt_worker.c](../user/preempt_worker.c)）**：
  - `r3sched.rs` 为每个并发 Ring-3 进程维护独立 `UserAddressSpace`（`CR3`）、`UserRuntime`、15 个 GPR + `RIP`/`RSP`/`RFLAGS` 与 16 字节对齐的 512 字节 `FXSAVE`/`FXRSTOR` SSE/x87 状态块；
  - `idt.rs` 升级 `isr_dispatch(frame: &mut InterruptFrame)`，在 100 Hz PIT IRQ0（Vector 32）命中 CPL=3 时调用 `r3sched::on_timer_irq(frame)`，在 20 ms 时间片耗尽时**无需进程主动 `yield` 即直接切换 `CR3`、`IA32_FS_BASE`、`FXRSTOR` 与中断栈帧**，由 `iretq` 无缝跳入另一进程指令流；
  - 新增 `/disk/bin/preempt_worker.elf` 与 `preempttest` 命令并发拉起 2 个纯 CPU 运算 + SSE2 浮点累加进程，验证真实非自愿硬件抢占切换与 XMM 寄存器零污染（`PREEMPT_DONE A/B sse=27.50 ok=1`、`[wmos] preempttest ok tasks=2 switches=... all_ok=true`）。
- **原生 ELF64 动态链接器与共享库 `.so` 加载（[user/elf.rs](../kernel/src/user/elf.rs), [user/libwmos_math.c](../user/libwmos_math.c), [user/dyn_demo.c](../user/dyn_demo.c)）**：
  - `elf.rs` 扩展支持 `ET_DYN`（PIE 可执行文件与共享对象 `.so`）、`PT_DYNAMIC` 解析（`DT_NEEDED`/`DT_SYMTAB`/`DT_STRTAB`/`DT_HASH`/`DT_GNU_HASH`/`DT_RELA`/`DT_JMPREL`），自动从 `/disk/lib/` 加载依赖 `.so` 并完成 `R_X86_64_RELATIVE`、`R_X86_64_GLOB_DAT`、`R_X86_64_JUMP_SLOT`、`R_X86_64_64` 与 `R_X86_64_COPY` 符号重定位；
  - 随镜像交付纯 `x86-64-v1` 共享库 `/disk/lib/libwmos_math.so` 与动态链接 PIE 程序 `/disk/bin/dyn_demo.elf`，新增 `ldd <elf>` 与 `dyntest` 命令（实测 `DYN_SO_PASS lib=libwmos_math.so.1 add=42 mul=144 fib10=55`）。
- **真硬件 `#PF` 按需分页（Demand Paging）、文件 `mmap(fd)` 与 `NX`/`SMEP`/`W^X`/`ASLR` 硬件防提权（[arch/cpu.rs](../kernel/src/arch/cpu.rs), [mem/vmm.rs](../kernel/src/mem/vmm.rs), [arch/syscall.rs](../kernel/src/arch/syscall.rs), [user/vm_test.c](../user/vm_test.c)）**：
  - `cpu::init_hardening()`（及 AP 核 `init_ap_hardening()`）通过 CPUID 探测并开启 `IA32_EFER.NXE` 与 `CR4.SMEP`（输出 `[wmos] cpu harden nx=... smep=... wx=true aslr=true`）；`vmm.rs` 按 `PF_W`/`PF_X` 严格执行 W^X（代码页只读可执行，数据/栈/`mmap` 置 `NO_EXECUTE`），并新增 `protect_user_page`（`SYS_MPROTECT`）与 `unmap_user_page`（`SYS_MUNMAP`）；
  - `elf.rs` 与 `syscall.rs` 基于 CSPRNG 随机化 PIE 基址、`.so` 基址、栈偏移、`AT_RANDOM` 与 `mmap` 起始地址；
  - `SYS_MMAP` 全面支持文件映射 `mmap(fd, offset)`（`[wmos] mmap file ok`）与匿名大块懒分配（`UserVma`），用户态首次读写触发 CPU Vector 14 `#PF` 由 `syscall::try_handle_user_page_fault` 按需分配物理页并透明续跑；新增 `/disk/bin/vm_test.elf` 与 `vmtest` 命令（Shell 总计 `179` 条命令，`sw_vers` 升至 `37.0.0` / `26M3700`）。

### 5.40 核心架构升级 Wave 2：纯 Rust TrueType (`.ttf`) 矢量字体、商用 UI 组件库 SDK、Ed25519 `.wapp` 签名应用包与 TCC 内核强拦截（`v38.0.0`）

- **纯 Rust `#![no_std]` 零浮点 TrueType (`.ttf`) 矢量字体与 4×4 抗锯齿光栅化引擎（[gfx/ttf.rs](../kernel/src/gfx/ttf.rs), [gfx/winsrv.rs](../kernel/src/gfx/winsrv.rs)）**：
  - 完整解析标准 `sfnt` 表（`head`/`maxp`/`hhea`/`hmtx`/`cmap` Format 4/12、`loca` short/long、`glyf` 简单与复合字形轮廓），纯 64 位整数定点细分二次 Bézier 曲线并通过 4×4 超采样非零环绕扫描线算法输出 17 级平滑抗锯齿 Alpha 字模（`12px..=64px` 任意字号 + 256 项缓存）；
  - 镜像内嵌开源 TrueType 字体 `/disk/fonts/system.ttf`（`DejaVuSans.ttf`），开机自动加载（`[wmos] ttf ok file=/disk/fonts/system.ttf glyphs=... upem=...`）并直接用于 Ring-3 WindowServer 窗口标题矢量渲染；终端新增 `font [info|render <px> <text>]`。
- **商用 Ring-3 GUI 组件库 SDK 与系统剪贴板/IME IPC（[user/sdk/include/wmos_ui.h](../user/sdk/include/wmos_ui.h), [user/demos/ui_kit_demo.c](../user/demos/ui_kit_demo.c), [arch/syscall.rs](../kernel/src/arch/syscall.rs), [gfx/winsrv.rs](../kernel/src/gfx/winsrv.rs)）**：
  - 新增 `SYS_WMOS_CLIPBOARD (514)`（Ring-3 直接读写系统全局剪贴板，受 TCC `clipboard` 约束）与 `SYS_WMOS_WIN_IME (515)`（向聚焦 Ring-3 窗口投递中文拼音 IME UTF-8 上屏文本）；
  - 随 `/disk/sdk/include/wmos_ui.h` 发布 Sequoia 风格 C99 组件库（圆角卡片、按钮、滑块、进度条、标签栏、文本输入框、列表与内置 5×7 文本绘制），预置 `/home/wmos/Code/ui_kit_demo.c` 支持本机 TinyCC 一键编译运行（`UI_KIT_PASS win_id=... widgets=6 clip=ok`）。
- **Ed25519 数字签名 `.wapp` 商业应用包与内核级 TCC `syscall` 强制权限拦截（[pkg/wapp.rs](../kernel/src/pkg/wapp.rs), [auth/keychain.rs](../kernel/src/auth/keychain.rs), [arch/syscall.rs](../kernel/src/arch/syscall.rs), [user/tcc_test.c](../user/tcc_test.c)）**：
  - 定义 `WMOSWAPP`（`WMOS-WAPP1`）签名应用包格式（80 字节头 + RFC 8032 Ed25519 签名 + UTF-8 清单声明 `id`/`name`/`version`/`runtime=elf|wasm`/`permissions` + ELF64/Wasm 载荷），终端新增 `wapp [pack|verify|install|run|list]`（安装时自动验签并向 `/disk/tcc.cfg` 注册应用能力策略，启动时二次验签并以 `app_id` 进入沙箱）；
  - 将 `keychain::tcc_enforce(&rt.app_id, cap)` 强制织入内核 `SYS_OPEN`/`SYS_OPENAT`/`SYS_UNLINK`/`SYS_RENAME`/`SYS_WMOS_WIN_OPEN`/`SYS_WMOS_CLIPBOARD` 热路径，未授权即返回真实 POSIX **`-EACCES (-13)`** 并输出 `[wmos] tcc enforce DENY app=... cap=...`（Shell 命令总计增至 `181` 条，`sw_vers` 升至 `38.0.0` / `26M3800`）。

### 5.41 核心架构升级 Wave 3（收官）：`VirtIO-GPU` 硬件 Blit & 光标、Wi-Fi 固件/802.11 MAC、TCP RFC 5681 拥塞控制、`ext4` JBD2 日志与系统级 A/B 原子 OTA（`v39.0.0`）

- **`VirtIO-GPU` 连续 DMA 硬件 Blit、Queue 1 硬件光标与 Virgl 3D 探测（[drivers/virtio_gpu.rs](../kernel/src/drivers/virtio_gpu.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 通过 `pmm::alloc_contiguous_frames(64)` 分配 320×200（256 KiB）连续 DMA 硬件表面并支持脏矩形 `blit_rect()` 硬件提交（`TRANSFER_TO_HOST_2D` + `RESOURCE_FLUSH`）；
  - 配置 VirtIO-GPU Queue 1（`cursorq`）并创建 64×64 BGRA 苹果指针硬件光标资源（`res_id=2`），支持 `UPDATE_CURSOR (0x0300)` 与 `MOVE_CURSOR (0x0301)`，同时协商探测 `VIRTIO_GPU_F_VIRGL (1<<0)` 3D 特性位；终端升级 `gpu [info|flush|blit|cursor <x> <y>]`。
- **Wi-Fi `/disk/firmware/` SHA-256 固件加载器与 6 状态 IEEE 802.11 MAC 关联状态机（[drivers/wifi.rs](../kernel/src/drivers/wifi.rs), [scripts/build-images.sh](../scripts/build-images.sh)）**：
  - 支持扫描并 SHA-256 校验 `/disk/firmware/` 下标准 `WMOSFW1\0` TLV 无线微码固件包（随镜像预置 `/disk/firmware/wmos-wifi-ref.fw`）；
  - 实现 6 阶段 IEEE 802.11 MAC 状态机（`Idle → Scanning → Authenticating → Associated → Eapol4Way → Connected`），含 Beacon/ProbeResp RSN IE (`0x30` CCMP-128+PSK) 解码与 802.11 Auth (`0x00B0`) / AssocReq (`0x0000`) 管理帧构造；终端扩展 `wifi mac` 与 `wifi fw`。
- **TCP RFC 5681 拥塞控制与 Jacobson/Karels SRTT/RTO（[net/tcp.rs](../kernel/src/net/tcp.rs)）**：
  - `TcpStream::send_all` 升级为动态拥塞窗口（`IW=4*MSS`，`MAX_CWND=24*MSS`）、慢启动（Slow Start）、拥塞避免（Congestion Avoidance）、3 重复 ACK 快速重传/快速恢复与纯整数 SRTT/RTTVAR 动态 RTO 估算；新增 `tcpstats` 遥测命令。
- **`ext4` JBD2 日志超级块审计 + `e2fsck -fn` 零错误检验与系统级 A/B 双槽位原子 OTA（[fs/ext4.rs](../kernel/src/fs/ext4.rs), [ota/ab.rs](../kernel/src/ota/ab.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - `ext4.rs` 新增 Inode 8 JBD2 日志超级块解析（魔数 `0xC03B3998`、序列号、总块数、干净态审计）、BGDT `bg_itable_unused` 同步、CRC-16 `GDT_CSUM` 校验和更新与 256B `i_extra_isize` 写入，写入后通过宿主机 `e2fsck -fn` 零错误体检（`ext4 journal`）；
  - 新增 `ota/ab.rs` 系统级 A/B 双槽位原子 OTA 引擎（持久化 `/disk/boot_ab.cfg`，并在受保护 `/disk/boot/` 之外的 `/disk/ota/wmos-slot-{a,b}.bin` 槽位目录原子写入），完整支持 `sysota [status|stage <url>|switch|confirm|rollback]`，校验 SHA-256 + Ed25519 后原子写入非活动槽位并支持健康确认与一键回滚（Shell 命令总计增至 `183` 条，`sw_vers` 升至 `39.0.0` / `26M3900`）。

### 5.42 商业化 Milestone 1：A/B 真实启动切槽与回滚、全功能 `ext4` + JBD2 事务、权威 Root CA/CRL、崩溃转储与透明块加密 FDE（`v40.0.0`）

- **A/B OTA 真实引导切槽与失败自动回滚（[ota/ab.rs](../kernel/src/ota/ab.rs), [fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - 在 `fs/mod.rs` 新增内核内部严格白名单接口 `write_bootloader_cfg("boot/limine/limine.conf", ...)`（外部 Shell/Ring-3 写入 `/disk/boot/` 与 `/disk/EFI/` 仍严格拦截），`sysota switch|confirm|rollback` 实时同步双槽位 `limine.conf`（`default_entry: 1|2`）；
  - 启动早期 `ota::ab::load_from_disk()` 与 `sysota simfail` 驱动 `apply_boot_watchdog_locked()`，未确认槽位启动计数递减至 0 自动回滚至健康槽位并重写 `limine.conf`。
- **生产级 `ext4` 全功能读写与 JBD2 事务提交（[fs/ext4.rs](../kernel/src/fs/ext4.rs), [fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - 实现多级嵌套路径解析与目录创建（`mkdir` 维护 `.` / `..`、父目录 `i_links_count` 与 `bg_used_dirs_count_lo`）、4-Extent 大文件写入（支持至 512 KiB）、真实文件删除（`unlink` 回收数据块与 inode 位图）、无拷贝重命名（`rename`），以及 Inode 8 JBD2 Descriptor/Commit 块事务写入与 `s_sequence` 推进（`ext4 tx`），全程通过宿主机 `e2fsck -fn` 零错误检验。
- **内置全量 Mozilla NSS 权威 Root CA 库 + PEM 解析 + CRL 吊销（[crypto/ca.rs](../kernel/src/crypto/ca.rs), [scripts/build-images.sh](../scripts/build-images.sh)）**：
  - 镜像构建时自动从宿主机提取全部权威 Mozilla NSS Root CA 至 `/disk/certs/roots.idx` 与 `/disk/certs/roots.pem`，开机自动加载百余张公网根证书；新增 Base64 PEM 证书包解析（`ca load-pem`）、持久化 CRL 吊销清单（`/disk/ca_crl.cfg`，`ca crl add|rm|list`）以及 `verify_chain()` 中的强制吊销与 RTC 有效期校验。
- **Kernel Panic `WMOSDUMP1` 崩溃转储 + 16 KiB 黑匣子缓冲与透明块加密 FDE（[arch/serial.rs](../kernel/src/arch/serial.rs), [arch/crash.rs](../kernel/src/arch/crash.rs), [drivers/fde.rs](../kernel/src/drivers/fde.rs)）**：
  - COM1 串口新增零堆分配 16 KiB 环形黑匣子缓冲；`arch/crash.rs` 接入 `#[panic_handler]` 与 `crash [status|test|show|clear]`，捕获 `RIP`/`RSP`/`RBP`/`CR2`/`CR3`/`RFLAGS`、帧指针调用栈与最后 4 KiB 黑匣子日志落盘 `/disk/crash/last.dmp` 并在下次冷重启自动检出；
  - 新增 `drivers/fde.rs`（`fde [status|init|unlock|lock|write|read]`），实现 `WMOSFDE1` PBKDF2-HMAC-SHA256 + 逐扇区 RFC 8439 ChaCha20-Poly1305 AEAD 认证块加密卷（`/disk/fde_vault.img` 零明文落盘），Shell 命令增至 `185` 条，`sw_vers` 升至 `40.0.0` / `26M4000`。

### 5.43 商业化 Milestone 2：真多核 SMP 细粒度锁、CoW `fork()`、Pthread/Futex、POSIX 信号/PTY 与磁盘 Swap/OOM（`v41.0.0`）

- **SMP Per-CPU 调度、IPI `0xF1` 工作窃取与细粒度无死锁原语（[arch/sync.rs](../kernel/src/arch/sync.rs), [arch/smp.rs](../kernel/src/arch/smp.rs), [arch/apic.rs](../kernel/src/arch/apic.rs), [arch/idt.rs](../kernel/src/arch/idt.rs)）**：
  - `arch/sync.rs` 实现 FIFO 公平 `TicketSpinLock<T>` 与多读单写 `RwSpinLock<T>`、每核 IRQ 嵌套安全 `!Send` 守卫以及 8 级锁序死锁检测器（`LOCK_LEVEL_UNORDERED..LEAF`）；
  - `arch/apic.rs` 与 `arch/idt.rs` 接入重调度 IPI 向量 `0xF1`（Vector 241，`isr_stub_table[52]`），`arch/smp.rs` 维护 64B 缓存行对齐的 `PerCpuData` 描述符数组与跨核工作窃取压测 `smp_stress_bench()`；终端新增 `lockstats` 与 `stresstest [iters]`。
- **物理页帧引用计数与真 Copy-on-Write `fork()`（[mem/pmm.rs](../kernel/src/mem/pmm.rs), [mem/vmm.rs](../kernel/src/mem/vmm.rs), [arch/syscall.rs](../kernel/src/arch/syscall.rs), [user/fork_test.c](../user/fork_test.c)）**：
  - `mem/pmm.rs` 为全部物理页帧提供静态 `.bss` `AtomicU16` 引用计数（`ref_count`/`inc_ref`/`dec_ref`）；`mem/vmm.rs` 定义 `PTE_COW = 1 << 9`，实现 `UserAddressSpace::clone_cow()` 共享映射与 `handle_cow_fault()`（`ref_count > 1` 分配拷贝 + 减引用，`ref_count == 1` 就地提权可写）；
  - `arch/syscall.rs` 新增 `SYS_FORK (57)`、`enter_user_fork_trampoline`、硬件 `#PF` CoW 处理与 Ring-0 写入前 `verify_user_write_range()` CoW 分裂，随镜像内置 `/disk/bin/fork_test.elf` 与 `forktest` 命令。
- **内核 Futex 等待队列、`<pthread.h>`、POSIX 信号与 PTY 伪终端（[user/futex.rs](../kernel/src/user/futex.rs), [user/signal.rs](../kernel/src/user/signal.rs), [user/sdk/include/pthread.h](../user/sdk/include/pthread.h), [user/thread_test.c](../user/thread_test.c), [user/sig_test.c](../user/sig_test.c)）**：
  - `user/futex.rs` 实现零堆 64 桶 `(cr3, uaddr)` Futex 等待表并接入 `SYS_FUTEX (202)`；`SYS_CLONE (56)` 新增 `CLONE_SETTLS (0x80000)` `IA32_FS_BASE` 保存/恢复；随 SDK 发布 freestanding `<pthread.h>` 及 `/disk/bin/thread_test.elf`（`threadtest`）；
  - `user/signal.rs` 与 `arch/syscall.rs` 实现完整 Linux x86_64 ABI `SYS_RT_SIGACTION (13)` / `SYS_RT_SIGPROCMASK (14)` / `SYS_RT_SIGRETURN (15)` / `SYS_KILL (62)` 用户栈帧 `SigTrampolineFrame` 投递与恢复，以及 1024B 双向环形 `PtyPair`（`/disk/bin/sig_test.elf`、`sigtest`）。
- **磁盘 Swap 交换引擎、LRU 回收与平滑 OOM 评分器（[mem/swap.rs](../kernel/src/mem/swap.rs), [fs/fat32.rs](../kernel/src/fs/fat32.rs), [shell.rs](../kernel/src/shell.rs)）**：
  - 优先在 `/disk/swapfile.bin`（64 × 4 KiB = 256 KiB，只读/无盘环境自动降级 RAMFS `/tmp/swapfile.bin`）按需换出/换入 4 KiB 页面，换入前校验 8 字节 SHA-256 摘要，提供 LRU 淘汰候选与防杀关键系统进程的 `oom_select_victim()` 评分器；同步修复 `fat32::find_or_alloc_dir_slots` 跨簇扩容目录时将旧簇尾部 `0x00` 空闲槽位改写为 `0xE5` 避免后续簇目录项被截断；终端新增 `swap [status|test]`（Shell 命令增至 `191` 条，`sw_vers` 升至 `41.0.0` / `26M4100`）。

### 5.44 商业化 Milestone 3：CJK 矢量字体、词库双拼输入法、异步 Socket/IPv6/HTTP2/WireGuard VPN、TPM 2.0/Secure Boot 与 SMAP/POSIX 权限（`v42.0.0`）

- **CJK TrueType 矢量字体与词库级中文拼音输入法（[gfx/ttf.rs](../kernel/src/gfx/ttf.rs), [gfx/ime.rs](../kernel/src/gfx/ime.rs)）**：
  - `ttf.rs` 升级双字体槽（主 `system.ttf` + 可选 `/disk/fonts/cjk.ttf`）、大表 `cmap` Format 12 二分查找与 64 位纯整数 `F2Dot14` `Affine2x3` 复合字形变换，支持 CJK 字形自动回退与 512 项缓存；
  - `ime.rs` 内置词库扩至 238 词条并支持叠加外部词库 `/disk/ime/pinyin.dict`，新增自然码双拼解码、7 组模糊音匹配、`/disk/ime/user_freq.cfg` 自学习词频持久化与多页翻页（`font cjk`、`ime selftest`）。
- **异步非阻塞 Socket/TCP OOO 重组 + IPv6/HTTP2/WireGuard VPN（[net/sock.rs](../kernel/src/net/sock.rs), [net/tcp.rs](../kernel/src/net/tcp.rs), [net/ipv6.rs](../kernel/src/net/ipv6.rs), [net/http2.rs](../kernel/src/net/http2.rs), [net/wireguard.rs](../kernel/src/net/wireguard.rs)）**：
  - `net/tcp.rs` 与 `net/sock.rs` 实现 RFC 7323 Window Scale、RFC 2018 SACK、16 段 / 32 KiB 乱序重组器 `OooReassembler` 及 32 槽非阻塞 `AF_INET` 事件就绪表（`socktest`）；
  - `net/ipv6.rs` 实现 EUI-64 链路本地地址推导、ICMPv6 校验和与 NDP RS/RA/NS/NA SLAAC（`ipv6`）；`net/http2.rs` 实现 RFC 7540/7541 HTTP/2 二进制帧/HPACK 与系统代理（`h2test`）；`net/wireguard.rs` 实现纯 Rust RFC 7693 BLAKE2s-256、`Noise_IKpsk2` 握手与 64 位防重放窗口的 `wg0` 内核 VPN 隧道（`wg`）。
- **TPM 2.0 + UEFI Secure Boot 签名工具 + `CR4.SMAP`/KASLR + POSIX 权限审计（[drivers/tpm2.rs](../kernel/src/drivers/tpm2.rs), [tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py), [arch/cpu.rs](../kernel/src/arch/cpu.rs), [auth/mod.rs](../kernel/src/auth/mod.rs)）**：
  - `drivers/tpm2.rs` 探测 `0xFED4_0000` TIS/CRB MMIO（无硬件时透明降级 24 槽 SHA-256 vTPM PCR 链）并支持 Ed25519 Quote 远程证明（`tpm status|extend|quote`）；`tools/wmos_secureboot_sign.py` 在构建流水线直接对 `BOOTX64.EFI` 执行 PE32+ Authenticode MOK 签名与验签；
  - `arch/cpu.rs` 新增 `stac()`/`clac()`/`with_user_access()` SMAP 守卫与 28-bit KASLR 熵偏移；`auth/mod.rs` 新增持久化 `/disk/perms.cfg` 多用户 POSIX `rwx` 权限与审计（`chmod`/`chown`，Shell 命令增至 `198` 条，`sw_vers` 升至 `42.0.0` / `26M4200`）。

### 5.45 商业化 Milestone 4：DRM/KMS + Virgl3D、Intel/Realtek Wi-Fi + WPA3-SAE、蓝牙 Profiles、ACPI EC/触控板/UVC/IPP/EDID/MSI-X 与原生 ARM64 图形桌面（`v43.0.0`）

- **DRM/KMS 统一显示抽象、Intel/AMD KMS 与 VirtIO-GPU Virgl 3D（[drivers/gpu/mod.rs](../kernel/src/drivers/gpu/mod.rs), [drivers/gpu/intel_kms.rs](../kernel/src/drivers/gpu/intel_kms.rs), [drivers/gpu/amd_kms.rs](../kernel/src/drivers/gpu/amd_kms.rs), [drivers/virtio_gpu.rs](../kernel/src/drivers/virtio_gpu.rs)）**：
  - 统一封装 VirtIO-GPU（2D/Virgl 3D）、Intel Gen9–Xe Display Engine、AMD GCN4–RDNA3 Display Core 与 UEFI GOP 兜底后端（CRTC/Connector/双缓冲 `request_page_flip` 与 `modeset`）；`virtio_gpu.rs` 新增 Virgl 3D 上下文创建与 3D 清除命令编码器（`drm [status|flip|modeset|selftest]`）。
- **消费级 Wi-Fi 硬件驱动矩阵、WPA3-SAE 与蓝牙高层协议（[drivers/wifi_hw.rs](../kernel/src/drivers/wifi_hw.rs), [drivers/wifi.rs](../kernel/src/drivers/wifi.rs), [drivers/bt.rs](../kernel/src/drivers/bt.rs)）**：
  - `wifi_hw.rs` 覆盖 12 款主流 Intel `iwlwifi`（AX200/AX201/AX210/BE200 等）与 Realtek `rtw88`/`rtw89` PCIe 网卡表、DMA 环形描述符校验与 `IWL\0` TLV 固件解析器（`wifihw`）；`wifi.rs` 新增 IEEE 802.11-2020 WPA3-SAE Dragonfly（NIST P-256 Hunt-and-Peck + Commit/Confirm，`wpa3`）；`bt.rs` 新增 L2CAP 信令、HID Boot 键鼠报告与 A2DP SBC 帧头/比特率编解码（`btprof`）。
- **笔记本电源/触控板/摄像头/音视频同步/AirPrint + EDID 1.4 & PCIe MSI-X（[drivers/acpi_ec.rs](../kernel/src/drivers/acpi_ec.rs), [drivers/i2c_hid.rs](../kernel/src/drivers/i2c_hid.rs), [drivers/uvc_cam.rs](../kernel/src/drivers/uvc_cam.rs), [gfx/player.rs](../kernel/src/gfx/player.rs), [net/ipp.rs](../kernel/src/net/ipp.rs), [drivers/edid.rs](../kernel/src/drivers/edid.rs), [drivers/msix.rs](../kernel/src/drivers/msix.rs)）**：
  - 实现带安全超时的 ACPI EC `0x62/0x66` 电池/背光/S3 休眠恢复（`ec`）、I2C-HID 多指滚动/捏合/轻扫手势识别（`touchpad`）、USB UVC YUY2→XRGB 与 PCM/WAV 采集环（`cam`）、音频主时钟 PTS 音画漂移同步（`avsync`）、mDNS `_ipp._tcp.local` 与 RFC 8011 IPP/2.0 无驱打印（`ipp`）、VESA E-EDID 1.4 物理尺寸/Retina 2x HiDPI 识别（`edid`）及 PCIe 能力链遍历与 `0x50..=0xDF` 144 向量 MSI/MSI-X 分配矩阵（`msix`；Shell 命令增至 `209` 条，`sw_vers` 升至 `43.0.0` / `26M4300`）。
- **原生 ARM64 VirtIO-GPU-MMIO 图形桌面（[kernel-aarch64/src/gpu.rs](../kernel-aarch64/src/gpu.rs), [kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs), [kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)）**：
  - 在 `aarch64-unknown-none` 零分配静态 `.bss` 中实现 VirtIO-MMIO v1/v2 `virtio-gpu-device` 驱动与 `640×480` Apple Sequoia/iPadOS 风格 ARM64 实时硬件遥测桌面（含灵动状态栏、6 张硬件遥测卡片与 6 图标 Dock）；CI 阶段 7 新增 `-device virtio-gpu-device` 并抓取第 5 张实机截图 `dist/arm64-preview.png`（Release 资产增至 `17` 项）。

### 5.46 商业化 Milestone 5：现代浏览器引擎 v5、`/proc`+Wayland 图形桥接、开发者 SDK/GDB、应用商店两级 PKI、崩溃恢复与 34-Syscall Linux ABI 压测（`v44.0.0`）

- **现代 Web 引擎 v5（[net/ws.rs](../kernel/src/net/ws.rs), [gfx/browser.rs](../kernel/src/gfx/browser.rs)）**：
  - `net/ws.rs` 实现 RFC 6455 WebSocket 握手（SHA-1 + Base64 `Sec-WebSocket-Accept`）、掩码与 Text/Binary/Ping/Pong/Close 二进制帧编解码（`wstest`）；
  - `gfx/browser.rs` 新增纯整数 CSS Flexbox/Grid 布局引擎、16.16 定点深度缓冲 WebGL 3D 软光栅渲染器与同源/内存隔离沙箱（`webv5`）。
- **动态 `/proc` `/sys` `/dev` 虚拟文件系统与 Wayland 1.x 合成器桥接（[fs/procfs.rs](../kernel/src/fs/procfs.rs), [fs/mod.rs](../kernel/src/fs/mod.rs), [gfx/wayland.rs](../kernel/src/gfx/wayland.rs), [user/wl_demo.c](../user/wl_demo.c)）**：
  - `fs/procfs.rs` 接入 `fs::read`/`fs::file_size`/`fs::is_dir`，实时合成 `/proc/{version,meminfo,cpuinfo,uptime,mounts,stat,loadavg,self/status}`、`/sys/kernel/osrelease` 与 `/dev/{null,zero,urandom}`；
  - `gfx/wayland.rs` 实现小端序 Wayland 1.x 二进制线协议并桥接至 `winsrv` 窗口合成器（`wltest`），内置 Ring-3 客户端 `/disk/bin/wl_demo.elf` 实测 `AF_UNIX socketpair` 完整握手提交。
- **开发者 SDK、GDB RSP 调试桩、两级 PKI 应用商店、崩溃隔离恢复与 Linux ABI 压测（[arch/gdbstub.rs](../kernel/src/arch/gdbstub.rs), [tools/wmos_sdk.py](../tools/wmos_sdk.py), [user/sdk/include/wmos_ui.h](../user/sdk/include/wmos_ui.h), [pkg/wapp.rs](../kernel/src/pkg/wapp.rs), [tools/wmos_appstore.py](../tools/wmos_appstore.py), [gfx/winsrv.rs](../kernel/src/gfx/winsrv.rs), [user/linux_abi_suite.c](../user/linux_abi_suite.c), [user/sdk_gui_stress.c](../user/sdk_gui_stress.c)）**：
  - `arch/gdbstub.rs` 实现标准 GDB RSP 报文校验、`g`/`G`/`m`/`M`/`Z0`/`z0`/`s`/`c` 远程调试协议（`gdbtest`）；`tools/wmos_sdk.py` 与扩展版 `wmos_ui.h`（深浅主题、菜单栏、下拉、滚动、对话框、Toast）支持一键开发打包；
  - `pkg/wapp.rs` 与 `tools/wmos_appstore.py` 实现两级 Ed25519（Root CA → Dev Cert）签名链与开发者吊销检查（`appstore`）；`gfx/winsrv.rs` 新增 Ring-3 异常崩溃窗口自动回收与恢复提示横幅（`crashrec`）；新增 `/disk/bin/linux_abi_suite.elf`（34 项 Linux x86_64 系统调用 / 22 项检查，`abitest`）与 `/disk/bin/sdk_gui_stress.elf`（16 帧 Alpha/CRC32 基准，`guistress`；Shell 命令增至 `217` 条，`sw_vers` 升至 `44.0.0` / `26M4400`）。

### 5.47 商业化 Milestone 6：无损双系统安装、6 步图形 OOBE、企业级 MDM 集群管控、内核 Fuzz/泄漏压测与 GA 1.0 合规文档（`v45.0.0` Commercial GA 1.0）

- **无损 GPT 双系统安装与 6 步图形 OOBE 向导（[installer.rs](../kernel/src/installer.rs), [gfx/oobe.rs](../kernel/src/gfx/oobe.rs)）**：
  - `installer.rs` 新增真实 GPT 分区表解析与无损共存规划器 `plan_dual_boot()`（保留已有 Windows NTFS/Linux 分区并复用 EFI ESP，输出安全写入计划，`dualboot`）；
  - `gfx/oobe.rs` 实现 6 步 Apple Setup Assistant 风格图形开机向导（欢迎/语言/外观/账户/隐私加密/完成，状态持久化至 `/disk/oobe.cfg`，`oobe`）。
- **企业级 MDM 集群管控与金丝雀灰度发布（[iot/mdm.rs](../kernel/src/iot/mdm.rs), [tools/wmos_mdm_server.py](../tools/wmos_mdm_server.py)）**：
  - 实现与宿主机 Python 字节级一致的 Ed25519 策略签名验签、基于设备 ID SHA-256 的 0..99 金丝雀分群路由与实时许可证吊销黑名单（`mdm`）。
- **内核/宿主机确定性 Fuzz 模糊测试与 PMM/Heap 零泄漏压测 + GA 法务合规矩阵（[user/fuzz.rs](../kernel/src/user/fuzz.rs), [tools/wmos_fuzz_suite.py](../tools/wmos_fuzz_suite.py), [HCL.md](HCL.md), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), [COMMERCIAL_RELEASE_GA.md](COMMERCIAL_RELEASE_GA.md)）**：
  - `user/fuzz.rs` 以 Xorshift64* 对 ELF64/PNG/JPEG/GIF/TCP/IPv6/HTTP2/X.509 解析器执行确定性变异测试并断言 0 崩溃、0 PMM 页帧泄漏与有界堆漂移（`fuzz [rounds]`）；`tools/wmos_fuzz_suite.py` 在 CI 跑通 755 项宿主机语料测试；正式发布商业化 GA 硬件兼容列表 `docs/HCL.md`、开源合规声明 `docs/THIRD_PARTY_NOTICES.md` 与 `docs/COMMERCIAL_RELEASE_GA.md`（Shell 命令增至 `221` 条，`sw_vers` 升至 `45.0.0` / `26M4500`）。

### 5.48 商业 2.0 与通用商用 OS 1.0 全场景对标（Liquid Glass/SVG、Passkeys/Cgroup v2、QUIC/H3/DoH、INT8 ML/Delta OTA、Time Machine/exFAT、CoreAudio/无障碍、SoftBus/AirPlay、WinPE32+/Spotlight/CoreLocation，`v46.0.0`）

- **商业 2.0 四大核心支柱（[gfx/svg.rs](../kernel/src/gfx/svg.rs), [gfx/blur.rs](../kernel/src/gfx/blur.rs), [auth/passkey.rs](../kernel/src/auth/passkey.rs), [sandbox/cgroup.rs](../kernel/src/sandbox/cgroup.rs), [net/quic.rs](../kernel/src/net/quic.rs), [net/doh.rs](../kernel/src/net/doh.rs), [user/ml.rs](../kernel/src/user/ml.rs), [ota/delta.rs](../kernel/src/ota/delta.rs)）**：
  - 交付纯整数矢量 SVG 光栅化与 3-pass 高斯 Liquid Glass 毛玻璃/软阴影引擎（`svgtest`/`blurtest`）；FIDO2/WebAuthn Ed25519 Passkeys 通行密钥与 Cgroup v2/命名空间容器配额（`passkey`/`cgroup`）；RFC 9000/9001 QUIC v1 / RFC 9114 HTTP/3 与 RFC 8484 DoH 加密 DNS 缓存（`quic`/`doh`）；纯整数 INT8 量化神经网络推理引擎与 `WMOSDLT1` 97% 省流量二进制差分 Delta OTA（`ml`/`deltaota`）。
- **通用商用 OS 1.0 全场景对标（[fs/snapshot.rs](../kernel/src/fs/snapshot.rs), [fs/exfat.rs](../kernel/src/fs/exfat.rs), [drivers/coreaudio.rs](../kernel/src/drivers/coreaudio.rs), [gfx/a11y.rs](../kernel/src/gfx/a11y.rs), [net/softbus.rs](../kernel/src/net/softbus.rs), [user/compat_win.rs](../kernel/src/user/compat_win.rs), [fs/spotlight.rs](../kernel/src/fs/spotlight.rs), [drivers/location.rs](../kernel/src/drivers/location.rs)）**：
  - 交付 Time Machine 内容寻址 4 KiB 去重快照与 Microsoft exFAT 跨系统 UTF-16LE 文件系统（`timemachine`/`exfat`）；CoreAudio 多应用空间音频混音/自动闪避/3段 EQ 与 VoiceOver 无障碍树/色盲滤镜/放大镜（`coreaudio`/`a11y`）；HarmonyOS 分布式软总线 X25519 + 通用控制跨屏 + AirPlay 2 增量 RLE 投屏（`softbus`）；Windows PE32+ / Win32 API 兼容分析层（`winpe`）、Spotlight 倒排全盘搜索（`mdfind`）以及 CoreLocation NMEA-0183 解析 + 显式 `is_mock=true` 开发者测试位置模拟与地理围栏（`location`；Shell 命令增至 `237` 条，`sw_vers` 升至 `46.0.0` / `26M4600`）。

### 5.49 Phase II 真机硬件点亮体检、真实开源软件生态、全功能 ARM64 内核与 3 大垂直商用 SKU（`v47.0.0`）

- **真机裸机点亮审计与 `WMOSFW01` 固件打包（[drivers/bringup.rs](../kernel/src/drivers/bringup.rs), [tools/wmos_fw_pack.py](../tools/wmos_fw_pack.py)）**：
  - 实现 10 项裸机子系统就绪度审计（PCIe/GOP/ACPI/存储/网卡/Wi-Fi 固件/USB HID/音频/TPM2/RTC）、`WMOSFW01` SHA-256 固件容器校验与宿主机无痛打包工具（`bringup [--save]`）。
- **真实开源软件生态与扩展 Linux ABI（[user/linux_ext.rs](../kernel/src/user/linux_ext.rs), [user/oss_lua_test.lua](../user/oss_lua_test.lua), [user/oss_busybox_sql.c](../user/oss_busybox_sql.c)）**：
  - 扩展 Linux x86_64 ABI（`getdents64`/`epoll`/`statx`/`eventfd2`/`getrandom`，`linuxext`）；`scripts/build-images.sh` 交叉编译真实上游 **Lua 5.4.7** 静态 `x86-64-v1` 解释器 `/disk/bin/lua.elf` 与纯整数关系型 SQL 引擎 `/disk/bin/wmos_sql.elf`，QEMU 实机运行 `luatest`（`LUA54_OSS_PASS fib20=6765 coro=3 meta=42`）与 `sqltest`（`WMOS_SQL_PASS rows=4 sum=1050 query=ok`）。
- **全功能 ARM64 统一内核与三形态 UI（[kernel-aarch64/src/{exc,gic,alloc_heap,vfs,virtio_blk,virtio_net,apps_ui,main}.rs](../kernel-aarch64/src/main.rs)）**：
  - 新增 2048B 对齐 `VBAR_EL1` 16 槽异常向量表、GICv2 分发器与 CNTV 虚拟定时器 PPI 27、4 MiB IRQ 安全全局堆 `LockedArm64Heap`、`BTreeMap` 内存 VFS + 实时 `/proc/{version,cpuinfo,meminfo,uptime}`、VirtIO-MMIO Blk/Net v1/v2 真机驱动以及 Desktop/Tablet/Phone 三形态 ARM64 图形引擎；CI Stage 7 挂载真实 `virtio-blk-device` 与 `virtio-net-device` 验证 `irq`/`heap`/`ls /proc`/`cat /proc/version`/`blk`/`net`/`ui desktop|tablet|phone`。
- **3 大垂直商用产品 SKU 与蓝图（[sandbox/agent_os.rs](../kernel/src/sandbox/agent_os.rs), [iot/edge_kiosk.rs](../kernel/src/iot/edge_kiosk.rs), [iot/devkit.rs](../kernel/src/iot/devkit.rs), [tools/wmos_agent_appliance.py](../tools/wmos_agent_appliance.py), [tools/wmos_signage_fleet.py](../tools/wmos_signage_fleet.py), [tools/wmos_devkit_sim.py](../tools/wmos_devkit_sim.py), [COMMERCIAL_PRODUCTS.md](COMMERCIAL_PRODUCTS.md)）**：
  - 交付 **AI Agent 安全沙箱专用 OS**（INT8 风险评估 + SHA-256 秒级快照回滚 + 哈希链审计，`agentos`）、**工业边缘/数字标牌 Kiosk 商用终端 OS**（`WMOSAB01` 抗掉电 A/B 存储 + 离线标牌调度 + 边缘规则，`edgekiosk`）以及 **商业化软硬一体开发套件**（`WMDK` CRC-16/CCITT 帧协议 + Q8 整数 PID 闭环控制 + 多节点集群，`devkit`；Shell 命令增至 `244` 条，`sw_vers` 升至 `47.0.0` / `26M4700`）。

### 5.50 Phase III 长期通用 OS 核心架构（统一页缓存、IRQ 异步多队列 I/O + EEVDF、扩展 Linux ABI、Web v6、跨架构 `wmos-core` 与 ARM64 4 级 MMU/EL0，`v48.0.0`）

- **统一页缓存与 2 MiB 大页池（[mem/pagecache.rs](../kernel/src/mem/pagecache.rs)）**：实现 `(inode_id, page_idx)` 4 KiB LRU 缓存、脏页追踪/按块写回与 2 MiB 透明大页分配器（`pagecache`）。
- **IRQ 驱动多队列异步 I/O 与 EEVDF 大小核调度器（[drivers/async_io.rs](../kernel/src/drivers/async_io.rs)）**：实现每核 SQ/CQ 异步 I/O 队列、MSI-X 完成分发与基于整数虚拟截止时间（EEVDF）的 P/E-Core 能效调度（`asyncio`）。
- **扩展 Linux ABI 深度兼容（[user/linux_abi_ext.rs](../kernel/src/user/linux_abi_ext.rs)）**：实现真实 `AF_UNIX SCM_RIGHTS` 文件描述符传递、`memfd_create` 共享内存密封、`inotify` 事件监控与 `seccomp-bpf` 内核态沙箱字节码虚拟机（`abiext`）。
- **现代 Web 引擎 v6（[gfx/web_engine.rs](../kernel/src/gfx/web_engine.rs)）**：实现 HTML5 DOM 树、CSS3 级联特异性解析、盒模型布局与点击命中测试、DisplayList 光栅化与 JS-DOM 双向桥接（`webv6`）。
- **跨架构共享核心库 `wmos-core` 与 ARM64 4 级 MMU / EL0 用户态（[wmos-core/src/lib.rs](../wmos-core/src/lib.rs), [kernel-aarch64/src/{mmu,el0_user}.rs](../kernel-aarch64/src/mmu.rs)）**：抽取 100% 安全 Rust（`#![forbid(unsafe_code)]`）跨架构共享 crate `wmos-core`（HAL Trait、无锁环形缓冲、RFC 网络编解码、ELF64 解析、USTAR VFS）并被 `kernel/` 与 `kernel-aarch64/` 共同依赖调用（`coretest`）；ARM64 落地 VMSAv8-64 4 级页表（`TTBR0_EL1`/`TTBR1_EL1` + 硬件 W^X `AP`/`PXN`/`UXN`）与 `EM_AARCH64` ELF64 + Linux AArch64 `SVC #0` EL0 用户态分发（`mmu`/`el0`；Shell 命令增至 `249` 条，`sw_vers` 升至 `48.0.0` / `26M4800`）。

### 5.51 Phase IV 全 6 大长期支柱与热路径串联（ACPI AML、GPU 3D/VA-API、VT-x/EPT、ext4 JBD2/fsck、ARM64 DTB/SoC、Cloud Ops/SDK/DAP/UI Designer 与 RichText/TTS→CoreAudio，`v49.0.0`）

- **支柱 1 — ACPI 6.4 AML 解释器与 GPU 3D/VA-API/多屏热插拔（[arch/aml.rs](../kernel/src/arch/aml.rs), [drivers/gpu_3d.rs](../kernel/src/drivers/gpu_3d.rs)）**：完整解析 DSDT/AML 命名空间（`_PRT`/`_HID`/`_STA`/`_BST`/`EISAID`、`aml`）；实现 GPU 3D 命令环、Shader IR 校验、VA-API 视频硬解帧提交与 DP-MST 多显示器 HiDPI 热插拔布局（`gpu3d`）。
- **支柱 2 — Intel VT-x/EPT 硬件虚拟化与 `ext4` JBD2 崩溃重放/`fsck`（[arch/vmx.rs](../kernel/src/arch/vmx.rs), [fs/fsck.rs](../kernel/src/fs/fsck.rs)）**：实现 VMCS 字段编解码、4 级 EPT 物理内存隔离与 Guest Exit 分发（`vmx`）；实现 `ext4` JBD2 日志重放与位图/超级块修复（`fsck`）。
- **支柱 3 — ARM64 IEEE 1275 FDT/DTB 与移动 SoC HAL（[kernel-aarch64/src/{dtb,soc}.rs](../kernel-aarch64/src/dtb.rs)）**：零分配解析大端 FDT v17 (`0xD00DFEED`) 识别 QEMU/AVF/RK3588/BCM2712/Apple Silicon，交付 PMIC/DVFS、MIPI-DSI、多点触控手势与 3GPP RIL AT 调制解调器状态机（`dtb`/`soc`）。
- **支柱 4 & 5 — 商业云运维/UEFI EV 提交包与跨平台 SDK/DAP/UI 设计器（[tools/wmos_cloud_ops.py](../tools/wmos_cloud_ops.py), [tools/wmos_uefi_submission.py](../tools/wmos_uefi_submission.py), [tools/wmos_dap_bridge.py](../tools/wmos_dap_bridge.py), [tools/wmos_ui_designer.py](../tools/wmos_ui_designer.py), `tools/sdk/*.json`）**：提供崩溃遥测符号化、CDN/MDM 运维与 Microsoft UEFI CA 提审包生成，以及 `x86_64/aarch64-unknown-wmos` 目标三元组、VS Code DAP↔GDB RSP 调试桥与可视化 `wmos_ui.h` 代码生成器。
- **支柱 6 — 国际富文本排版、Emoji、拖放剪贴板与端侧离线 TTS→CoreAudio 热路径（[gfx/richtext.rs](../kernel/src/gfx/richtext.rs), [drivers/tts.rs](../kernel/src/drivers/tts.rs)）**：实现字形塑形、BiDi、彩色 Emoji、可变字重、跨窗口 DnD 与剪贴板历史（`richtext`）；离线共振峰语音合成器 `synthesize_speech_pcm()` / `speak_a11y_announcement()` 实时推流至 `CoreAudioGraph::mix_frame_stereo()` 验证非零输出峰值（`tts`；Shell 命令增至 `255` 条，`sw_vers` 升至 `49.0.0` / `26M4900`）。

### 5.52 Phase V 压轴商用交付全栈（24 款商业应用套件、10/10 真实开源软件认证、红队安全审计/SBOM/云部署、72h PDU 老化架、一键图形制盘器与 OEM 产线烧录，`v50.0.0`）

- **24 款原生商业应用套件内核（[gfx/office_suite.rs](../kernel/src/gfx/office_suite.rs)）**：内置 24 款五大分类原生商业应用目录（`COMMERCIAL_APP_CATALOG`），提供纯整数固定精度公式表格引擎（`Spreadsheet`）、富文本编辑器（`DocsEditor`）、RFC 5322 邮件客户端（`MailBox`）、照片处理管线（`PhotoEditPipeline`）与语法高亮代码 IDE（`office`）。
- **真实 10 项开源软件认证与 POSIX 作业控制套（[user/oss_posix_cert.c](../user/oss_posix_cert.c), [tools/wmos_oss_certify.py](../tools/wmos_oss_certify.py)）**：Ring-3 `/disk/bin/oss_posix_cert.elf` 验证 5 项 POSIX `fork`/`pipe`/`poll`/`signal`/`waitpid` 契约（`posixcert` -> `OSS_POSIX_CERT_PASS checks=5 failed=0`）；CI Stage 8 在真实 `dist/qemu-uefi.log` 与 `dist/qemu-aarch64.log` 上自动跑通 10/10 开源软件 + ARM64 认证并产出 `dist/oss-cert-report.{json,md}`。
- **红队安全自审、CycloneDX 1.5 SBOM 与生产级云部署（[tools/wmos_redteam_audit.py](../tools/wmos_redteam_audit.py), `deploy/{Dockerfile.cloud-ops,docker-compose.prod.yml,nginx-cdn.conf}`, [SECURITY_AUDIT_AND_CVE_SLA.md](SECURITY_AUDIT_AND_CVE_SLA.md)）**：CI 自动执行 15 协议解析器硬化审查、零密钥泄漏审计并产出 `dist/wmos-sbom.cdx.json`，配套非 root 只读容器与 TLS 1.3 Nginx CDN 生产部署栈。
- **72 小时 PDU 抗掉电老化架、图形一键制盘器与 OEM 量产烧录（[tools/wmos_pdu_burnin.py](../tools/wmos_pdu_burnin.py), [tools/wmos_installer_gui.py](../tools/wmos_installer_gui.py), [tools/wmos_factory_provision.py](../tools/wmos_factory_provision.py), [SILICON_BRINGUP_LAB.md](SILICON_BRINGUP_LAB.md), [USER_MANUAL_ZH_EN.md](USER_MANUAL_ZH_EN.md)）**：支持 Shelly/Tasmota/APC/QEMU 硬断电老化测试、安装前 1 MiB MBR/GPT 自动备份与一键无损还原图形制盘助手，以及三大商用 SKU 批量序列号/Ed25519 MDM 引导/防篡改台账产线工具与完整中英双语手册（Shell 命令增至 `257` 条，`sw_vers` 升至 `50.0.0` / `26M5000`）。

### 5.53 Phase VI 全链路深度热路径活接线与 ARM64 硬件 Stage-1 MMU 实机启用（`v51.0.0`）

- **存储热路径活接线（[fs/hotpath.rs](../kernel/src/fs/hotpath.rs)）**：将 `PageCache`、`fsck`、`exfat` 与 `TimeMachineStore` 统一整合为全局 IRQ 安全 `StorageHotPath`，支持真实读缓存/脏页写回、挂载前 `ext4` 日志检查、USB `exFAT` 探测与实盘 VFS 去重快照（`hotstorage`）。
- **中断/EEVDF 与网络热路径（[drivers/irq_hotpath.rs](../kernel/src/drivers/irq_hotpath.rs), [net/net_hotpath.rs](../kernel/src/net/net_hotpath.rs)）**：将 MSI-X 向量 `0x50..=0x5F` 绑定至多队列异步 I/O 与 EEVDF 大小核调度（`hotirq`）；统一 `DoH`、`WireGuard wg0`、`Alt-Svc HTTP/3` 粘性升级与 RFC 8305 IPv6 Happy Eyeballs v2（`hotnet`）。
- **桌面脏矩形合成、6 应用交互窗口与 48 kHz HDA 音频管线（[gfx/desktop_hotpath.rs](../kernel/src/gfx/desktop_hotpath.rs)）**：交付 32×32 脏矩形瓦片合成器（增量更新节省 >93% 像素）、Docs/Sheets/Mail/Photo/IDE/WebV6 实时交互窗口托管与 VoiceOver→TTS→16kHz-to-48kHz 线性重采样→CoreAudio 立体声 HDA 管线（`hotdesk`）。
- **ARM64 真机开启硬件 Stage-1 MMU 与物理 DTB 探测（[kernel-aarch64/src/mmu_live.rs](../kernel-aarch64/src/mmu_live.rs)）**：以 8 KiB `.bss` 静态页表（`L1[0]` 1 GiB Device-nGnRnE 映射 GIC/PL011/VirtIO，`L1[1]` 1 GiB Normal WB-RA-WA `PXN=0` 映射 RAM/内核）在 `qemu-system-aarch64` 真实写入 `MAIR_EL1`/`TCR_EL1`/`TTBR0_EL1` 并置位 `SCTLR_EL1.M=1|C=1|I=1`，同时解析 QEMU `0x4000_0000` / `0x4400_0000` 物理硬件设备树（`mmulive`；Shell 命令增至 `261` 条，`sw_vers` 升至 `51.0.0` / `26M5100`）。

### 5.54 日常主力桌面应用升级、键盘/滚轮路由修复、Linux ABI v2、安全加固与 CoW 文件系统（`v52.0.0`）

- **Linux ABI v2 与 10 工具 Ring-3 POSIX 套件（[user/linux_abi_v2.rs](../kernel/src/user/linux_abi_v2.rs), [user/oss_unix_utils.c](../user/oss_unix_utils.c)）**：实现 POSIX 作业控制（`setsid`/`setpgid`/`tcsetpgrp`/`SIGTSTP`/`SIGCONT`）、`io_uring`、Netlink、扩展属性 `xattr` 与 `dlopen`/`dlsym`/Variant-II TLS 重定位（`abiv2`）；交叉编译静态 x86-64-v1 `/disk/bin/oss_unix_utils.elf` 并在宿主与 Ring-3 验证 10 项 UNIX 核心工具（`unixutils` -> `WMOS_UNIX_UTILS_PASS tools=10 failed=0`）。
- **安全加固子系统（[sandbox/hardening.rs](../kernel/src/sandbox/hardening.rs)）**：提供 `MandatorySecurityGate`（资源配额、命名空间隔离与 seccomp-bpf 拒绝计数）、`ZramSwapPool` 压缩交换与位翻转校验、TPM 2.0 PCR 封印 FDE、`DmVerityTree` Merkle 校验树及 `RcuDomain` 多核延迟回收（`hardening`）。
- **写时拷贝文件系统（[fs/cowfs.rs](../kernel/src/fs/cowfs.rs)）**：实现 O(1) 零拷贝 `clone_file`、块级 CoW 写隔离、快照创建与原子回滚、双槽 CRC-32 原子超级块翻转与静默位翻转检测 `scrub_and_detect_bitrot`（`cowfs`）。
- **日常主力 GUI 应用升级与桌面输入路由修复（[gfx/apps.rs](../kernel/src/gfx/apps.rs), [gfx/player.rs](../kernel/src/gfx/player.rs), [gfx/browser.rs](../kernel/src/gfx/browser.rs), [gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：升级 Browser（智能地址栏、页内查找、书签、下载与快捷键）、Media Player（倍速、SRT 字幕、模式循环、音量静音与曲目导航）与 Document Editor（光标编辑、Markdown 预览、查找、撤销/重做、剪贴板与 PDF 导出，`dailyapps`）；移除 `desktop.rs` 对激活 Browser (`vis[9]`) 与 Media Player (`vis[11]`) 的 `wants_keyboard()` 门控并在 `player.rs` 中移除已冗余的 `kbd_focused`/`set_kbd_focused`/`wants_keyboard`，以消除误抢焦点到终端，同时为 Document Editor (`idx 3`) 接入鼠标滚轮 `notepad.scroll_by(wheel)`；开机输出 `[wmos] h6_v52 selftest ok abi_v2=ok hardening=ok cowfs=ok daily_apps=ok`，Shell 命令增至 `266` 条，`sw_vers` 升至 `52.0.0` / `26M5200`。

### 5.55 端侧 Q8_0 GGUF v3 LLM 引擎、合规 Agentic 无障碍协议与硅片/电源 HAL（`v53.0.0`）

- **端侧纯整数 Q8_0 GGUF v3 Transformer LLM 引擎（[user/llm.rs](../kernel/src/user/llm.rs)）**：100% `#![no_std]` 零浮点实现严格边界校验的 `parse_gguf_v3` / `build_gguf_v3` 容器解析与构造器、34 字节 Q8_0 块量化（2B Q15 scale + 32 `i8` quants）与 `dot_q8_i16`、整数平方根 `isqrt_u64`/`isqrt_u128` 与 `rmsnorm_q15`、256 项 Q15 sin/cos 查表 `apply_rope_q15`、带持久化 `KvCache` 的 `GroupedQueryAttention`、`SwiGluFfn`（`silu_q15`/`swiglu_q15`）、字节回退 + BPE 合并分词器 `LlmTokenizer`、贪心与确定性 `sample_top_k` 采样及 `cosine_sim_q15` 语义相似度；`llm_selftest()` 验证 GGUF 畸形拒绝、6 步自回归 KV 缓存与无缓存逐位一致及语义排序（Shell 命令 `llm`）。
- **透明、用户授权、可审计的 Agentic 无障碍协议（[sandbox/agent_a11y.rs](../kernel/src/sandbox/agent_a11y.rs)）**：强制三条不可违背不变量——① `IS_AUTOMATED_INVARIANT = true`（所有 `AgentUiEvent` 与 `AgentA11yAuditEntry` 标注 `is_automated = true`，拒绝伪造事件）；② 显式 TCC 授权 `ConsentGrant`（按 `agent_id`、`target_app`、`allowed_actions_mask` 与过期 tick 校验，缺失/撤销/越权统一返回 `Err("TCC_CONSENT_DENIED")`）；③ 变更前 SHA-256 校验 `PreActionSnapshot`（覆盖 `A11yTree` 与工作区文件映射，支持一键回滚）及防篡改 SHA-256 哈希链审计日志（`agent_a11y_selftest()`，Shell 命令 `agenta11y`）。
- **裸机硅片驱动与移动电源 HAL（[drivers/silicon_hal.rs](../kernel/src/drivers/silicon_hal.rs)）**：包含 4 个纯整数 `#![no_std]` 硬件抽象子系统——`GttVramAllocator`（4 KiB 粒度 Intel Gen9-Xe / AMD RDNA / VirtIO Virgl GTT/TTM aperture 分配与基于 fence 的延迟回收）、`S3SleepManager`（ACPI S3 挂起/恢复上下文保存与 SHA-256 校验，覆盖 PCI/LAPIC/GOP/NIC/xHCI）、`Usb4Topology`（USB4/Thunderbolt 4 深度 `0..=6` 路由树、`40_000 Mbps` 隧道带宽预算与最深优先热拔出回收）以及 `TouchGestureTracker` / `AppNapManager`（Q8 双指捏合缩放/惯性滑动阻尼与后台进程墓碑冻结及 IPC 唤醒解冻）；开机输出 `[wmos] h6_v53 selftest ok llm_q8=ok agent_a11y=ok silicon_hal=ok`，Shell 命令增至 `269` 条，`sw_vers` 升至 `53.0.0` / `26M5300`（`siliconhal`）。

### 5.56 真实上游 SQLite3 认证套件、签名在线包仓库与无损双系统重调助手（`v54.0.0`）

- **真实上游 SQLite3 静态 Ring-3 认证（[user/oss_sqlite3_test.c](../user/oss_sqlite3_test.c)、[scripts/build-images.sh](../scripts/build-images.sh)、Shell 命令 `sqlite3test`）**：纯 ISO C99（零浮点）直接链接官方上游 SQLite3 amalgamation（`sqlite-amalgamation-3470200.zip` 主源，`3490100` 备源；构建选项 `-DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_OMIT_SHARED_CACHE -DSQLITE_OMIT_WAL -DSQLITE_TEMP_STORE=3 -DSQLITE_DQS=0`），经 baseline `x86-64-v1` `musl-gcc -static -no-pie` 交叉编译、反汇编 ISA 门禁校验与 `strip` 后生成 `dist/sqlite3_cert.elf`，同时打入 `iso_root/bin/sqlite3_cert.elf` 与 `wmos.img` `::/bin/sqlite3_cert.elf`。测试覆盖 `:memory:` 与 `/tmp/wmos_sqlite3_cert.db`（只读或不可用时自动回退 `:memory:`），验证 `PRAGMA foreign_keys = ON`、主键/唯一索引/CHECK/外键约束、`BEGIN`/`SAVEPOINT`/`ROLLBACK TO SAVEPOINT`/`RELEASE`/`COMMIT`/完整 `ROLLBACK`、参数化 `INNER JOIN + GROUP BY + SUM/COUNT + ORDER BY` 与 `AFTER INSERT` 触发器审计日志，输出 `SQLITE3_OSS_PASS version=<ver> rows=3 total=900 acid=ok trigger=ok`；Shell 命令增至 `270` 条，`sw_vers` 升至 `54.0.0` / `26M5400`，`verify-qemu.sh` 在 UEFI Boot #1 增发 `sqlite3test`（`timeout=30.0`）并断言 `SQLITE3_OSS_PASS`、`rows=3 total=900 acid=ok trigger=ok` 与 `[wmos] sqlite3test ok exit=0`。
- **Ed25519 签名在线软件仓库与统一依赖解析器（[tools/wmos_pkg_repo.py](../tools/wmos_pkg_repo.py)）**：纯 Python 3 标准库实现，统一 `wapp`/`brew`/`apt` 三类后端的签名仓库格式（`wmos-pkg-repo-index-v1`、`wmos-pkg-repo-sig-v1`、`wmos-pkg-repo-delta-v1`）、纯 Python RFC 8032 Ed25519 签名验签、`WMOSWAPP` 二进制 `.wapp` 打包与 SHA-256 校验、SemVer 区间解析（`SemVer` / `VersionRange`）、回溯依赖与冲突求解（`resolve_install_plan`，检测 `CircularDependencyError`、`VersionConflictError`、`PackageConflictError` 并拓扑排序）、增量 delta 同步及 `ThreadingHTTPServer` 服务端点（`/v1/repo/index.json`、`/v1/repo/index.sig`、`/v1/repo/delta.json`、`/v1/repo/pkg/<name>/<ver>.wapp`、`/v1/repo/health`）；自检断言 `WMOS_PKG_REPO_SELFTEST_PASS`。
- **安全无损双系统分区重调与 ESP 引导管理器（[tools/wmos_dualboot_assistant.py](../tools/wmos_dualboot_assistant.py)）**：纯 Python 3 标准库实现，校验 Protective MBR（`0xEE` / `0x55AA`）及主/备 GPT（`EFI PART` 与 IEEE 802.3 CRC32），识别 Windows Basic Data/NTFS、Linux Filesystem/ext4 与 FAT16/FAT32 ESP，按 1 MiB 对齐计算缩小方案（`plan_dualboot_shrink`，强制保留 `MIN_HEADROOM_RATIO = 0.20` 宿主机余量并抛出 `UnsafeShrinkError` 拒绝不安全操作），在修改任何磁盘元数据前生成 SHA-256 封存回滚包（`gpt_before.bin` + `esp_before.json` + `rollback_seal.sha256`），通过 `_FatVolume` 无损写入 Limine/UEFI 引导项并支持 `uninstall_and_restore` 字节级恢复；自检断言 `WMOS_DUALBOOT_ASSISTANT_SELFTEST_PASS`。
- **商业化就绪度全景审计报告（[docs/COMMERCIAL_READINESS_V54.md](COMMERCIAL_READINESS_V54.md)）**：基于仓库 `v50.0.0`（`9a50d81`，CI Run `#50523870066`）核验基线与新增 `tools/wmos_dualboot_assistant.py` 编制中英双语七维度就绪度审计，明确区分已落地软件/CI 门禁与剩余物理硬件、第三方认证及商业实体交付项；CI 工作流 [.github/workflows/build.yml](../.github/workflows/build.yml) 增装 `unzip` 并纳入两款新工具的 `py_compile` 与 `--self-test` 校验。

### 5.57 ARM64 EL0 实时运行时、生产力套件、OCI 容器、WebRTC 与 LTP 压测/基准追踪（`v55.0.0`）

- **ARM64 EL0 实时执行运行时与 `wmos-core` 统一服务（[kernel-aarch64/src/el0_live.rs](../kernel-aarch64/src/el0_live.rs)、[kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)）**：串联 `wmos_core::tar_vfs`（POSIX USTAR 解包）、`wmos_core::elf_header::parse_elf64_with_policy` 与 `el0_user::parse_aarch64_elf`（严格 W^X 与 `EM_AARCH64` 双校验）、4 级 `Arm64AddressSpace` EL0 RX/RW 页映射以及解码执行的 AArch64 `MOVZ`/`MOVK`/`NOP`/`SVC #0` 系统调用循环（覆盖 `SYS_GETPID`、`SYS_UNAME`、`SYS_BRK`、`SYS_WRITE`、`SYS_EXIT`），并附带 `arm64_unified_net_probe()` 校验 `wmos_core::net_proto` 的 Ethernet II/ARP/IPv4/ICMP Echo/UDP 伪首部校验和往返与篡改拒绝；开机输出 `[wmos-arm64] el0_live selftest ok elf=ok svc=ok net=ok`，新增 ARM64 Shell 命令 `el0live`（打印 `[wmos-arm64] el0live ok selftest=true`）。
- **纯整数桌面生产力套件（[kernel/src/gfx/productivity.rs](../kernel/src/gfx/productivity.rs)、Shell 命令 `productivity`）**：零浮点实现 4 个自包含引擎——① PDF 1.4 写入与严格解析器（`PdfDocument`/`encode_pdf14`/`parse_pdf14`，含 `xref`/`startxref` 校验与损坏拒绝）；② 11 格式 Quick Look 通用预览探测器（`quick_look_probe`，覆盖 PDF/Markdown/JSON/CSV/PNG/JPEG/SVG/ELF64/GGUF/USTAR/PlainText）；③ 无损 24-bit BMP 编解码与帧间 XOR+RLE 录屏引擎（`ScreenRecorder`，压缩节省 >70%）；④ 离线 16 kHz PCM MFCC/DTW 语音命令解码器（`VoiceCommandDecoder`/`dtw_distance`，支持静音拒绝与变速/增益不变性）。
- **OCI v1.1 容器引擎与 WebRTC 实时通信协议栈（[kernel/src/user/oci_runtime.rs](../kernel/src/user/oci_runtime.rs)、[kernel/src/net/webrtc.rs](../kernel/src/net/webrtc.rs)、Shell 命令 `oci`/`webrtc`）**：
  - `user/oci_runtime.rs` 实现 OCI Runtime Spec v1.1 JSON 配置解析、基于 `wmos_core::tar_vfs` 的多层 overlayfs（支持 copy-up 隔离、`.wh.` / `.wh..wh..opq` 白化遮蔽、只读 rootfs 返回 `EACCES=-13` 与路径穿越拦截）以及 `Created -> Running -> Paused -> Stopped -> Deleted` 严格状态机与配额/seccomp 允许表检查。
  - `net/webrtc.rs` 实现 STUN（RFC 5389/8489 20 字节报文、`XOR-MAPPED-ADDRESS` 与常量时间 HMAC-SHA256 `MESSAGE-INTEGRITY-SHA256`）、ICE（RFC 8445 候选优先级排序与 `Frozen -> Waiting -> InProgress -> Succeeded` 状态机）、RFC 8832 DCEP `OPEN`/`ACK` 以及 SRTP（RFC 3550 RTP 头 + ChaCha20-Poly1305 AEAD 与 64 包防重放滑窗、ROC 卷绕处理）。
- **LTP 级 Ring-3 并发压测套件与 CI 基准回归追踪器（[user/oss_ltp_stress.c](../user/oss_ltp_stress.c)、[tools/wmos_bench_suite.py](../tools/wmos_bench_suite.py)、Shell 命令 `ltpstress`）**：
  - `user/oss_ltp_stress.c`（纯 ISO C99、零浮点）经 baseline `x86-64-v1` `musl-gcc -static -no-pie` 交叉编译、ISA 检查、`strip` 并打入 `iso_root/bin/oss_ltp_stress.elf` 与 `wmos.img` `::/bin/oss_ltp_stress.elf`；实测 4 进程 `fork()`+`pipe()` CoW 隔离（兼容 WMOS `fork()` 子进程独立 FD 表回退本地管线交换 64 条 FNV-1a 校验消息）、32 页 `mmap`/`mprotect`/`munmap` 权限切换零泄漏、16 次 `sigaction(SIGUSR1, SA_NODEFER)` 含嵌套重入以及 200 次 `clock_gettime(CLOCK_MONOTONIC)` 单调递增校验，输出 `WMOS_LTP_STRESS_PASS workers=4 vm_pages=32 sigs=16 iters=200 leaks=0`。
  - `tools/wmos_bench_suite.py`（纯 Python 3 标准库）解析 `dist/qemu-uefi.log` / `dist/qemu-aarch64.log` 与镜像体积，输出 JSON + Markdown 基准报告并支持基线阈值回归阻断（`WMOS_BENCH_SUITE_SELFTEST_PASS`）；`.github/workflows/build.yml` 纳入 `py_compile`、`--self-test` 与 `dist/bench-report.{json,md}` 工件上传，`scripts/verify-qemu.sh` Stage 8 追加 `measure` 生成报告。
- **启动自检、命令统计与串口契约**：`kernel/src/main.rs` 在 `h6_v53` 后断言并打印 `[wmos] h7_v55 selftest ok productivity=ok oci=ok webrtc=ok`；x86_64 Shell 命令增至 **`274` 条**（新增 `productivity`、`oci`、`webrtc`、`ltpstress` 及对应 `man` 条目），`sw_vers` 升至 **`55.0.0` / `26M5500`**。

### 5.58 ELF64 动态 TLS/RELRO、Git 兼容 VCS、硬件外设 v2、`launchd`、eBPF、合成器 v2/VNC、多模态 AI 与企业运维（`v56.0.0` Finale）

- **ELF64 动态 TLS/RELRO 与 Git 兼容 SHA-256 VCS CLI（[kernel/src/user/elf_dyn_tls.rs](../kernel/src/user/elf_dyn_tls.rs)、[user/oss_vcs_git.c](../user/oss_vcs_git.c)、[kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs)、Shell 命令 `dyntls`/`gittest`）**：
  - `user/elf_dyn_tls.rs`（`1,238` 行，`elf_dyn_tls_selftest`）纯整数实现 Variant-II TLS（`PT_TLS`）布局与 TCB 分配、Full RELRO（`PT_GNU_RELRO`）、`DT_INIT_ARRAY`/`DT_FINI_ARRAY` 生命周期与 Lazy PLT 符号解析。
  - `user/oss_vcs_git.c`（纯 ISO C99、零浮点）实现 SHA-256 对象库（`repositoryformatversion = 1`、`extensions.objectformat = sha256`、`zlib` stored block + Adler-32），支持 `init`/`hash-object`/`write-tree`/`commit-tree`/`log`/`diff`/`branch`/`checkout` 及默认 `--selftest`（输出 `WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok`）；经 baseline `x86-64-v1` `musl-gcc -static -no-pie` 交叉编译、ISA 检查、`strip` 并打入 `iso_root/bin/wmos_git.elf` 与 `wmos.img` `::/bin/wmos_git.elf`。
  - **Ring-3 POSIX 目录系统调用补全（[kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs)）**：针对 `oss_vcs_git.c` 依赖的 `mkdir`/`rmdir`/`opendir`/`readdir`/`closedir`，新增 `SYS_MKDIR`（`83`）、`SYS_RMDIR`（`84`）、`SYS_GETDENTS64`（`217`）、`SYS_MKDIRAT`（`258`）、`SYS_UNLINKAT` 的 `AT_REMOVEDIR`（`0x200`）分支、`O_DIRECTORY`（`0x10000`）以及 `OpenFileKind::Dir`（支持 `open`/`fstat`/`getdents64`/`read->EISDIR`/`poll`）与 `EEXIST`/`ENOTDIR`/`EISDIR`/`ENOTEMPTY`，复用 `kernel/src/fs/mod.rs` 的 `fs::mkdir`/`fs::rmdir`/`fs::is_dir`/`fs::list_dirs`/`fs::list`。
- **硬件外设 v2 协议栈（[kernel/src/drivers/hw_peripherals_v2.rs](../kernel/src/drivers/hw_peripherals_v2.rs)、Shell 命令 `hwv2`）**：`2,459` 行，`hw_peripherals_v2_selftest` 零浮点覆盖 USB Audio Class 2.0（UAC2 描述符解析与 Q16.16 异步反馈）、PCIe SR-IOV、BLE GATT 服务端与 NVMe SMART 健康监测 HAL。
- **`launchd` 服务守护与 64 位 eBPF 验证器/火焰图（[kernel/src/task/launchd.rs](../kernel/src/task/launchd.rs)、[kernel/src/arch/ebpf.rs](../kernel/src/arch/ebpf.rs)、Shell 命令 `launchd`/`ebpf`）**：
  - `task/launchd.rs`（`960` 行，`launchd_selftest`）实现 `ServiceUnitSpec` 依赖 DAG 调度、socket 激活、看门狗与指数退避重启策略。
  - `arch/ebpf.rs`（`965` 行，`ebpf_selftest`）实现 8 字节 Linux eBPF 指令静态验证器、11 寄存器（`R0..R10`）纯整数 VM 解释器与 Kprobe 栈火焰图采样器。
- **合成器 v2 与 RFC 6143 VNC / RFB 3.8 服务端（[kernel/src/gfx/compositor_v2.rs](../kernel/src/gfx/compositor_v2.rs)、[kernel/src/net/vnc_rfb.rs](../kernel/src/net/vnc_rfb.rs)、Shell 命令 `compv2`/`vnc`）**：
  - `gfx/compositor_v2.rs`（`1,262` 行，`compositor_v2_selftest`）实现纯整数 Display-P3 ↔ sRGB 广色域转换、LCD RGB 次像素 FIR 抗锯齿、三次 Bézier 2D 路径引擎与 BSP 平铺窗口管理器。
  - `net/vnc_rfb.rs`（`1,369` 行，`vnc_rfb_selftest`）实现 `RFB 003.008` 握手、FIPS 46-3 DES-ECB 认证质询与 RRE/CopyRect 帧缓冲编码状态机。
- **端侧纯整数多模态 AI 引擎（[kernel/src/user/ai_multimodal.rs](../kernel/src/user/ai_multimodal.rs)、Shell 命令 `multimodal`）**：`1,660` 行，`ai_multimodal_selftest` 零浮点集成 `VisionEncoderInt8`（`8×8` 空间 patch 特征）、本地 RAG top-k 检索与确定性 JSON 文法受限解码。
- **企业灰度运维、合规证据包与超越 `v56` 物理边界（[tools/wmos_enterprise_ops.py](../tools/wmos_enterprise_ops.py)、[docs/BEYOND_V56_PHYSICAL_FRONTIER.md](BEYOND_V56_PHYSICAL_FRONTIER.md)）**：
  - `tools/wmos_enterprise_ops.py` 实现确定性 `CANARY_1 -> EARLY_10 -> BROAD_50 -> GA_100` 分桶灰度编排（崩溃阈值自动回滚）与 Ed25519 + HMAC-SHA256 可复现 SOC2/ISO27001 合规证据包（`bundle-compliance` / `verify-bundle` / `--self-test` 断言 `WMOS_ENTERPRISE_OPS_SELFTEST_PASS`），已接入 `scripts/build-images.sh` 与 `.github/workflows/build.yml`（并上传 `dist/wmos-compliance-bundle.tar.gz`）。
  - `docs/BEYOND_V56_PHYSICAL_FRONTIER.md` 明确记录 `v1 -> v56.0.0` 全栈软件成就以及软件仓库之外的 5 项非软件/外部物理世界门槛。
- **启动自检、命令统计与串口契约**：`kernel/src/main.rs` 在 `h7_v55` 后断言并打印 `[wmos] h8_v56 selftest ok dyntls=ok hwv2=ok launchd=ok ebpf=ok compv2=ok vnc=ok multimodal=ok`；x86_64 Shell 命令增至 **`282` 条**（新增 `dyntls`、`hwv2`、`launchd`、`ebpf`、`compv2`、`vnc`、`multimodal`、`gittest` 及对应 `man` 条目），全栈版本升至 **`56.0.0` / `26M5600`**；`scripts/verify-qemu.sh` 在 UEFI Boot #1 增发全部 8 条命令并校验全部串口标记与 `WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok`。

### 5.59 Image Open & Edit Studio（`v57.0.0`）

- **纯整数图片打开与编辑工作室（[kernel/src/gfx/image_editor.rs](../kernel/src/gfx/image_editor.rs)）**：
  - `PaintApp`（别名 `ImageEditorApp`，由 `kernel/src/gfx/apps.rs` 重导出以保持兼容）迁移为动态尺寸画布工作室（默认 `480×320`，打开大图超 `640×480` 自动经纯整数双线性重采样等比降采样，默认窗口 `wins[5]` 扩大至 `620×460`）。
  - **多格式打开与内置选择器**：`open_file()` 支持 `.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm`（`wallpaper::decode_image`），并在失败时自动回退 `media::decode_path(path, 1)`（支持 `.webp` / 渐进 JPEG 取第 0 帧）；日志输出 `[wmos] imgedit open path=<abs> w=<w> h=<h>`。内置 `Open` 弹窗（`Ctrl+O`）聚合 `wallpaper::list_available()`、`media::list_library()` 及 `fs::list`/`list_disk`/`list_usb` 图片列表并支持键盘上下选择/`Enter` 打开/`Escape` 取消。
  - **绘图、修图、变换与滤镜**：提供 `12` 色调色板与实时取色预览、`1px/3px/6px` 画笔尺寸、`8` 种工具（`Brush`/`Eraser`/`Line`/`Rect`/`Circle`/`Fill`/`Crop`/`Eyedropper`，拖拽时绘制实时预览线框且释放鼠标 `handle_mouse_release` 时提交；`Fill` 为纯整数队列 BFS 泛洪填充，容差 `24`，零递归；`Crop` 选区最小 `8×8` 并支持 `Apply`/`Enter` 提交），以及 `Rot90`/`FlipH`/`FlipV`/`Br+`/`Br-`/`Con+`/`Gray`/`Sepia`/`Inv`/`Blur`/`Sharp` 一键纯整数变换与滤镜。
  - **缩放/平移、撤销/重做与导出**：支持 `Fit`/`100%`/`200%` 缩放模式、滚轮缩放与方向键平移、`screen_to_canvas` 双向精确映射、上限 `12` 步（及堆保护）撤销/重做（`Ctrl+Z`/`Ctrl+Y`）与底部状态栏；`save_current()` 对可写 `.png`/`.bmp` 原路径保存，对其余格式或只读 `/disk/Media/...` 另存为 `home/wmos/Pictures/<stem>_edited.png`（默认空白画布同步导出 `paint.png`/`paint.bmp`），输出 `[wmos] imgedit save path=<abs> w=<w> h=<h> bytes=<n>`；`SetBG` 保存 `paint.png` 并触发 `PaintAction::SetWallpaper`。
- **四大入口贯通（[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - **Dock Paint (`wins[5]`)**：桌面接入 `handle_key`、`handle_mouse_release`、`scroll_by` 及 `PaintAction::{SetWallpaper, Saved, Notify}`。
  - **Media Player (`player.rs`)**：新增 `PlayerAction::EditImage(String)` 与 `ClickTarget::EditInPaint`，查看照片时顶栏显示 `Edit`/`编辑` 按钮并支持快捷键 `E`。
  - **Finder (`apps.rs`)**：新增 `FilesAction::EditImage(String)`，图片预览栏提供 `Edit`/`编辑` 按钮（位于 `Set BG` 左侧）。
  - **Shell (`shell.rs`)**：新增 `ShellAction::EditImage(String)` 与 `imgedit` 命令（别名 `paint`），支持 `imgedit selftest`、`imgedit <path>` 与无参启动；x86_64 Shell 命令总数增至 **`283` 条**（含 `man imgedit`）。
- **启动自检、版本号与串口契约**：`kernel/src/main.rs` 在 `h8_v56` 后断言并打印 `[wmos] h9_v57 selftest ok imgedit=ok`；`image_editor_selftest()` 验证绘图/BFS 填充/吸管、旋转/翻转/裁剪、7 种滤镜、撤销/重做、PNG/BMP 编解码往返与 VFS JPEG 读取，输出 `[wmos] imgedit selftest ok open=ok tools=ok filters=ok transform=ok crop=ok undo=ok save_png=ok`；全栈版本升至 **`57.0.0` / `26M5700`**；`scripts/verify-qemu.sh` 在 UEFI Boot #1 `gittest` 后、`qq open #world` 前执行 `imgedit selftest`、`imgedit /home/wmos/Pictures/sequoia_4k.jpg` 与 `focus_terminal()`。

### 5.60 VMware / 实体机开箱自动联网（`v58.0.0`）

- **PCI I/O + Bus Master 辅助函数（[kernel/src/drivers/pci.rs](../kernel/src/drivers/pci.rs)）**：新增 `enable_io_and_bus_master(bus, dev, func)`，写入 PCI Command 寄存器 `0x04` 位 `0`（I/O Space）与位 `2`（Bus Master）（`0x0005`），高 16 位 Status 保持 `0` 以避免误清 RW1C 状态位。
- **Intel `e1000` / `e1000e` 硬件加固（[kernel/src/drivers/e1000.rs](../kernel/src/drivers/e1000.rs)）**：
  - 新增 `is_e1000e_device(device_id)`（区分经典 `8254x` `0x100E`/`0x100F`/`0x1004` 与 `e1000e` `0x10D3`/`0x10EA`/`0x10EF`/`0x15xx`/`0x0Dxx`）与 `encode_ral_rah(mac)`（置位 `RAH0` bit 31 `AV = 1 << 31`）。
  - 修复 `read_eeprom_word(mmio_base, addr, is_e1000e)`：经典 `8254x` 使用 `((addr as u32) << 8) | 1` 并轮询 bit `4`（`0x10`）；`e1000e` 使用 `((addr as u32) << 2) | 1` 并轮询 bit `1`（`0x02`）。
  - 在 `e1000::init()` 读取 MAC 后显式将 `encode_ral_rah(mac)` 回写 `REG_RAL0` / `REG_RAH0`，确保 VMware `e1000`/`e1000e` 与实体 Intel 网卡稳定置位 `AV=1` 接收单播帧；新增 `e1000_hw_selftest()`。
- **AMD PCnet-PCI II (`vlance`) 真驱动（[kernel/src/drivers/pcnet.rs](../kernel/src/drivers/pcnet.rs)、[kernel/src/drivers/mod.rs](../kernel/src/drivers/mod.rs)、[kernel/src/drivers/nic.rs](../kernel/src/drivers/nic.rs)）**：
  - 探测 PCI `0x1022:0x2000` / `0x2001`（Ethernet 类 `0x02`/`0x00`），通过 `pci::read_u32(..., 0x10)` 校验 I/O BAR0 并调用 `pci::enable_io_and_bus_master`；软件复位兼容 16-bit WIO / 32-bit DWIO（`inl(io + 0x18)`、`inw(io + 0x14)`），复位后读取 APROM MAC，写入 `outl(io + 0x10, 0)` 切入 32 位 DWIO 并配置 `BCR20 = 0x0102`（`SWSTYLE = 2`, `SSIZE32 = 1`）与 `BCR2 |= 0x0002`（`ASEL`）。
  - 全部 DMA 页经 `pmm::alloc_contiguous_frames(1)` 分配并显式校验 `< 4 GiB`（失败释放零泄漏）；构建 `28` 字节 `#[repr(C, packed)]` `PcnetInitBlock32` 及各 `16` 项、`16` 字节 `PcnetRxDesc32` / `PcnetTxDesc32`（`2048` B 缓冲，`RX flags = 0x8000_F000 | bcnt`，`TX flags = 0x8300_F000 | bcnt`）；配置 `CSR1`/`CSR2`、`CSR4 |= (1 << 11) | (1 << 12)`（`APAD_XMT` + `MFCOM`），执行 `CSR0 = 0x0001` 轮询 `IDON` 后写入 `CSR0 = 0x0102` 启动收发（屏蔽中断）。
  - `send_frame` 自动补齐最小 `60` B 并触发 `CSR0 = 0x0008`（`TDMD`）；`poll_recv` 校验 `!ERR`、`mcnt >= 18` 后剥离 4 字节 FCS 并重挂描述符；接入 `NicKind::Pcnet`（`KIND_PCNET = 5`，`"pcnet"`，探测顺序位于 `e1000` -> `rtl8169` -> `rtl8139` -> `virtio_net` 之后），启动日志输出 `[wmos] pcnet ok mac=...`；新增 `pcnet_layout_selftest()`。
- **开机自动 DHCP、部分 `DHCPACK` 合并与自愈 DNS（[kernel/src/net/mod.rs](../kernel/src/net/mod.rs)、[kernel/src/main.rs](../kernel/src/main.rs)）**：
  - `parse_dhcp_reply` 不再硬编码 `10.0.2.2`/`10.0.2.3`，缺失选项保持 `[0; 4]`；新增 `merge_dhcp_lease` 在 `DHCPACK` 省略 Option 1/3/6 时保留 `DHCPOFFER` 字段（回落链：`gateway -> server_id`，`dns -> gateway -> 223.5.5.5`）；追踪 `dhcp_bound: bool`（`is_dhcp_bound()`）。
  - `dhcp_acquire_ex(attempts, wait_ticks_per_try)` 在 `DHCPDISCOVER` 与 `DHCPREQUEST` 均携带 Option 55（`[55, 4, 1, 3, 6, 15]`），支持 `DISCOVER` 重试、`REQUEST` 双次重试、`DHCPNAK` 拦截、中断屏蔽下的有界自旋保护、绑定后发送 Gratuitous ARP 与网关 ARP；对外暴露 `dhcp_acquire()`（`2 × 120` ticks）与 `dhcp_acquire_boot()`（`2 × 80` ticks，离线最长 `1.6s`）。
  - `kernel/src/main.rs` 在 `arch::pit::init()` 与 `arch::smp::init()` 后的 `sti()` 窗口（抢占关闭、100 Hz PIT 实时走时）内调用 `net::dhcp_acquire_boot()`，打印 `[wmos] auto_dhcp ok ip=... gw=... dns=...`（或 `auto_dhcp fallback reason=...`）与 `[wmos] net ok ip=... gw=... driver=...`。
  - `dns_resolve()` 在候选列表加入 `[223, 5, 5, 5]:53`（位于主配置 `cfg.dns:cfg.dns_port` 与 `10.0.2.3:53` 之后，不干扰 CI 本地 DNS），且当所有候选失败且 `is_up() && !is_dhcp_bound()` 时自动触发一次 `dhcp_acquire_boot()` 并用新 DNS 重试。
- **RFC 5246/5288/7905/8422 TLS 1.2 握手回退与 P-256 ECDHE（[kernel/src/crypto/p256.rs](../kernel/src/crypto/p256.rs)、[kernel/src/net/tls.rs](../kernel/src/net/tls.rs)）**：
  - `p256.rs` 新增纯整数 `ecdh_public_key` / `ecdh_shared_secret`（校验 `0x04` 前缀、`is_on_p256_curve` 与非无穷远点，并在 `p256::self_test()` 验证交换律）；
  - `tls.rs` 扩展 `ClientHello` 同时通告 TLS 1.3 + TLS 1.2、X25519 + P-256、`ec_point_formats`、`extended_master_secret` 与 4 套 TLS 1.2 AEAD 套件（`0xC02F` `ECDHE-RSA-AES128-GCM-SHA256`、`0xC02B`、`0xCCA8`、`0xCCA9`），支持 `ServerKeyExchange` 验签、Extended Master Secret、`P_SHA256` PRF、AES-GCM 8 字节显式 nonce 与 ChaCha20-Poly1305 XOR nonce 记录加解密，遇到老服务端返回 `protocol_version (70)` 致命告警自动纯 TLS 1.2 重连，直接兼容 `https://qq.com/`、`https://www.baidu.com/` 等仅支持 TLS 1.2 的站点（`tls12_selftest()`，且 CI 增设真实 OpenSSL 纯 TLS 1.2 服务端 `:18446` 实机联调）。
- **启动自检、`netauto` 命令与 QEMU 真机 PCnet32 + TLS 1.2 验收**：
  - `kernel/src/main.rs` 在 `h9_v57` 后断言并打印 `[wmos] h10_v58 selftest ok auto_dhcp=ok e1000_hw=ok pcnet=ok tls12=ok`；`kernel/src/shell.rs` 新增 `netauto` 命令与 `man netauto`（`COMMANDS` `198 -> 199`，总命令数增至 **`284` 条**），输出 `[wmos] netauto ok auto_dhcp=ok e1000_hw=ok pcnet=ok tls12=ok selftest=true`；全栈版本升至 **`58.0.0` / `26M5800`**。
  - `scripts/verify-qemu.sh` 在 UEFI Boot #1 断言 `h10_v58`、`auto_dhcp ok ip=`、`tls12 handshake ok`、`curl https://wmos.test:18446/tls12` (`status=200`) 并执行 `netauto`；新增阶段 **`[6c/6]` VMware PCnet32 (`-device pcnet,netdev=pnet0`) + 开机自动 DHCP 实机测试**（零手动 `dhcp`，直接断言 `[wmos] pcnet ok mac=`、`[wmos] auto_dhcp ok ip=10.0.2.15`、`driver=pcnet` 与实时 `ping -c 1 10.0.2.2` -> `[wmos] ping 10.0.2.2 ok`）。

### 5.61 硬件 VT-x / AMD-V Linux Chrome MicroVM（`v59.0.0`）

- **真实硬件虚拟化引擎（[kernel/src/arch/vmx_hw.rs](../kernel/src/arch/vmx_hw.rs)）**：
  - `probe_hw_virt()` 安全探测 CPUID/MSR 锁定状态（Intel `IA32_FEATURE_CONTROL`、`IA32_VMX_EPT_VPID_CAP`、4 级 EPT 与 Unrestricted Guest；AMD `VM_CR.SVMDIS`、`CPUID 0x8000_000A` NPT/NRIPSave），返回 `HwVirtBackend::{IntelVmx, AmdSvm, None}`，不触发 `#GP` 或三重故障。
  - `HwGuestMemory` 从 PMM 分配隔离客户机物理页并按需构建 Intel 4 级 EPT（`EPTP_WB | EPTP_WALK_LEN_4`）与 AMD 4 级 NPT（`NPT_FLAGS = 0x07`）；`VmxVcpu` 与 `SvmVcpu` 分别通过 `core::arch::global_asm!` 汇编跳板 `wmos_vmx_run` / `wmos_svm_run` 执行真实 `VMLAUNCH`/`VMRESUME` 与 `VMRUN`（含 `EFER.SVME`、`VM_HSAVE_PA`、`GUEST_ASID=1`、`IOPM_BASE_PA`、`clgi`/`stgi`、`NRIP` 回退指令长度计算与 `Drop` 完整状态恢复与页框释放）。
  - `hw_microvm_selftest()` 在具备硬件 VT-x/EPT 或 AMD-V/NPT 时实机执行 Guest 载荷（`CPUID 0x4000_0000`、`COM1 0x3F8` 输出 `"HELLO_FROM_HW_MICROVM\n"`、`VMCALL`/`VMMCALL`、`HLT`）；无硬件虚拟化时构建并验证 4 级 EPT/NPT（`hw_exec=false`、`ept_or_npt_built=true`），输出 `[wmos] hw_microvm ok backend=<...> hw_exec=<...> exits=<...> guest_out=<...>`。
- **Linux `x86_64` `bzImage` 直接启动装载器（[kernel/src/arch/linux_boot.rs](../kernel/src/arch/linux_boot.rs)）**：
  - 提供 `parse_bzimage_header()`（校验 `0xAA55`、`"HdrS"` 魔数与协议 `>= 0x0206`）、`build_boot_params()`（`BOOT_PARAMS_GPA = 0x7000`，含 E820 内存图、命令行与 initrd）、`build_cmdline_bytes()`（`CMDLINE_GPA = 0x2_0000`）、`build_guest_gdt_bytes()`（`GDT_GPA = 0x6000`）、`build_guest_identity_pt_4gib()`（`PML4_GPA = 0x9000`，6 页 2 MiB 大页恒等映射 `0..4 GiB`）及 `build_default_chrome_cmdline()`（`wmos_fb=0xe0000000`、`wmos_in=0xe1000000`、`init=/sbin/wmos-chrome-init`）；`linux_boot_selftest()` 输出 `[wmos] linux_boot selftest ok bzimage=ok e820=ok pt4g=ok`。
- **MicroVM 设备与共享内存 Chrome 协议（[kernel/src/arch/microvm_dev.rs](../kernel/src/arch/microvm_dev.rs)）**：
  - 实现 `VirtualUart16550`（`COM1 0x3F8..0x3FF`）、`VirtioMmioDevice` v2（`VIRTIO_BLK_GPA = 0xD000_0000` IRQ `5`、`VIRTIO_NET_GPA = 0xD000_1000` IRQ `6`、`VIRTIO_AUX_GPA = 0xD000_2000` IRQ `7`）与 `ChromeMicroVmSurface`（`WMFB` `0x574D_4642` @ `0xE000_0000`、`WMIN` `0x574D_494E` @ `0xE100_0000`、64 项 SPSC 输入环与 4 槽 × 256 B URL 邮箱，纯整数缩放 `blit_to_wmos_fb`）；`microvm_dev_selftest()` 输出 `[wmos] microvm_dev selftest ok uart=ok vblk=ok vnet=ok shm_fb=ok input_ring=ok`。
- **端到端编排器（[kernel/src/arch/chrome_microvm.rs](../kernel/src/arch/chrome_microvm.rs)）与桌面/Shell 集成**：
  - `ChromeMicroVmRuntime`（IRQ 安全 `TicketSpinLock`，`LOCK_LEVEL_SUBSYSTEM`）串联 `probe_offline_assets()`（探测 `/disk/linux/` 或 `/usb/linux/` 下的 `vmlinuz`、`initramfs.cpio.gz`、`chrome-rootfs.ext4`）、`boot_linux_bzimage_from_vfs()`、`run_hw_microvm_chrome_demo(url)`（`320×200` `WMFB` 演示帧与 `WMIN` URL 邮箱往返校验）及 `chrome_microvm_selftest()`。
  - **桌面 Browser（[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)）**：工具栏 `Aa` 右侧新增 **`Linux`** 切换按钮（`ClickTarget::ToggleLinuxChrome`），支持 `open_linux_chrome_mode(url)`、顶栏状态条（后端类型 / 离线磁盘状态 / **`Start MicroVM`** 或 **`Demo Frame`** 按钮）、`blit_surface()` 画面合成、以及地址栏/鼠标点击/滚轮/键盘直通 `WMIN`；无离线磁盘时渲染中英双语部署卡片。
  - **Shell（[kernel/src/shell.rs](../kernel/src/shell.rs)）与 Desktop（[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：新增 `ShellAction::OpenLinuxChrome(Option<String>)`、`microvm` 命令（`status` / `test` / `chrome [url]` / `boot`，`COMMANDS` `199 -> 200`，总命令数增至 **`285` 条**）与 `chrome linux [url]` 别名。
- **离线 Guest 守护进程、镜像构建器与文档（[tools/wmos_chrome_microvm_guest.c](../tools/wmos_chrome_microvm_guest.c)、[tools/wmos_build_linux_chrome_disk.sh](../tools/wmos_build_linux_chrome_disk.sh)、[docs/LINUX_CHROME_MICROVM.md](../docs/LINUX_CHROME_MICROVM.md)）**：
  - `wmos_chrome_microvm_guest.c` 为纯整数 C99 守护进程，启动 `Xvfb :99` + Chromium/Chrome、计算脏矩形写入 `WMFB` 并消费 `WMIN` 输入事件（`--self-test` 断言 `WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB seq=2 events=7 url=https://qq.com/`）；`wmos_build_linux_chrome_disk.sh` 支持 `--mode dry-run`（输出 `WMOS_BUILD_LINUX_CHROME_DRY_RUN_OK`）、`alpine-chromium` 与 `debian-chrome` 离线构建，并与指南一并打入 `dist/wmos-pc-installer-kit.tar.gz`。
- **启动自检、版本号与 Stage `[6d/6]` 实机硬件虚拟化验收**：
  - `kernel/src/main.rs` 在 `h10_v58` 后执行并断言 `vmx_hw`/`linux_boot`/`microvm_dev`/`chrome_shm`，输出 `[wmos] chrome_microvm selftest ok backend=<...> hw_exec=<...> linux_boot=ok dev=ok shm_chrome=ok` 与 `[wmos] h11_v59 selftest ok vmx_hw=ok linux_boot=ok microvm_dev=ok chrome_shm=ok`；全栈版本升至 **`59.0.0` / `26M5900`**。
  - **WindowServer 焦点释放加固（[kernel/src/gfx/winsrv.rs](../kernel/src/gfx/winsrv.rs)、[kernel/src/user/elf.rs](../kernel/src/user/elf.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：新增 `winsrv::unfocus_by_pid(pid)`（Ring-3 GUI 进程正常退出后保留窗口画面但立即释放键盘焦点，根治退出后的静态窗口劫持终端键盘输入的问题）与 `winsrv::unfocus_all()`（`Desktop::focus_window()` 切换原生桌面窗口焦点时同步释放 Ring-3 窗口焦点）。
  - `scripts/verify-qemu.sh` 在 UEFI Boot #1 执行 `microvm status`、`microvm test`、`microvm chrome https://qq.com/` 与 `focus_terminal()`；新增阶段 **`[6d/6]` Real Hardware VT-x / AMD-V MicroVM Live Execution Boot**（若 `/dev/kvm` 可读写则使用 `-enable-kvm -cpu host`，否则使用 TCG AMD-V SVM `-cpu max,+svm`），采集 `dist/qemu-microvm.log` 并强制断言 `[wmos] boot ok (v59.0.0)`、`[wmos] hw_microvm ok backend=`、`hw_exec=true`、`HELLO_FROM_HW_MICROVM` 与 `h11_v59 selftest ok`。

### 5.62 真实上游 Linux `bzImage` 直启与零拷贝 PMM `WMFB`/`WMIN`（`v60.0.0`）

- **芯片组、MSR、CPUID、LAPIC 与 MMIO 指令解码（[kernel/src/arch/microvm_io.rs](../kernel/src/arch/microvm_io.rs)）**：
  - `GuestMsrBank`：仿真 `EFER`（屏蔽 `SVME` 位 `1 << 12`）、`APIC_BASE`、`PAT`、`MISC_ENABLE`、`MTRR_DEF_TYPE`、`SYSENTER_*`、`STAR`/`LSTAR`/`CSTAR`/`SFMASK`、`FS_BASE`/`GS_BASE`/`KERNEL_GS_BASE`/`TSC_AUX`、`TSC` 与 KVM 时钟 stub MSR。
  - `sanitize_cpuid()`：暴露单 vCPU `x86-64-v1` + `WMOSMicroVM\0` 签名（`0x4000_0000`/`0x4000_0001`），屏蔽 `VMX`/`SVM`/`XSAVE`/`AVX`/`X2APIC` 等透传冲突特性。
  - `VirtualChipset`（8259 PIC IMR、TSC 驱动 8254 PIT、Port `0x61` 快速翻位、静态 BCD CMOS RTC、PCI `0xCF8..0xCFF` stub、`0x64`/`0xCF9` 复位检测）、`VirtualLapic`（`LAPIC_GPA = 0xFEE0_0000`、`LAPIC_SIZE = 0x1000`）与纯整数 x86-64 `MOV`/`MOVZX` `decode_mmio_insn()` + `gpr_read()`/`gpr_write()`；`microvm_io_selftest()` 输出 `[wmos] microvm_io selftest ok msr=ok cpuid=ok chipset=ok lapic=ok mmio_dec=ok`。
- **零拷贝 EPT/NPT、客户机页表走查与单步 VM-Exit 引擎（[kernel/src/arch/vmx_hw.rs](../kernel/src/arch/vmx_hw.rs)）**：
  - 新增 `HwGuestConfig`、`HwMicroVm::new_with_config()`、`step_once()`、`guest_cr3()`、`sync_guest_msr()`、`inject_external_irq()` 与扩展 `HwVmExit::{IoString, Rdmsr, Wrmsr, NpfOrEpt}`；`HwGuestMemory::map_external_frames(base_gpa, frames)` 将宿主物理页框零拷贝映射至 4 级 EPT/NPT（不接管释放），并支持 `walk_guest_pt()` / `read_guest_va()` / `write_guest_va()`（1 GiB / 2 MiB / 4 KiB 页）跨页读写。
  - `hw_microvm_selftest()` 通过零拷贝外部页框在客户机内直写 `0xE000_0000` `"WMFB"` 标记并回读校验 `HwMicroVmReport::shm_zc_ok`，输出 `[wmos] hw_microvm ok backend=<...> hw_exec=<...> exits=<...> shm_zc=<...> guest_out=<...>`；同时将 `cpuid_raw()` 设为 `pub` 供编排器复用。
- **PMM 共享表面与分页 VirtIO 队列（[kernel/src/arch/microvm_dev.rs](../kernel/src/arch/microvm_dev.rs)、[kernel/src/arch/linux_boot.rs](../kernel/src/arch/linux_boot.rs)）**：
  - `ChromeMicroVmSurface::new_pmm_backed(w, h)` 按 4 KiB PMM 页分配 `WMFB`/`WMIN`（经 `fb_phys_frames()` / `input_phys_frames()` / `is_pmm_backed()` 暴露物理页框数组）；新增 `VirtualUart16550::flush_pending()` 与 `GuestMemoryAccess` + `VirtioMmioDevice::{process_blk_queue_mem, process_net_tx_mem}` 支撑分页 `HwGuestMemory` 队列处理。
  - `linux_boot.rs` 扩展 `BzImageInfo::{pref_address, init_size, xloadflags}`、`GUEST_TSS_GPA = 0x0000_6100` 与零冲突 `compute_initrd_gpa(ram_bytes, initrd_len)`。
- **真实上游 Linux `bzImage` VM-Exit 编排与桌面实时控制台（[kernel/src/arch/chrome_microvm.rs](../kernel/src/arch/chrome_microvm.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - `ChromeMicroVmRuntime::new()` 优先分配 PMM 零拷贝 `WMFB`/`WMIN`；`boot_linux_bzimage_from_vfs()` 支持 `128 MiB` 默认客户机 RAM（最小 `LINUX_MIN_RAM_FRAMES = 6144` / `24 MiB`），按 `pref_address`（`0x0100_0000`）零重定位加载 `bzImage`、以 `compute_initrd_gpa()` 放置 initramfs、在仅提供 initramfs 时自动切换 `rdinit=/init`，并在开启 PMM 支撑时零拷贝映射 `SHARED_FB_GPA`（`0xE000_0000`）与 `SHARED_INPUT_GPA`（`0xE100_0000`）。
  - `run_linux_vm_loop()` 以 `MAX_LINUX_EXITS = 250_000`、`MAX_LINUX_TICKS = 20 * pit::HZ`（2000 ticks ≈ 20 s）与 `MAX_LINUX_EXT_IRQS = 2500` 为边界，在 `boot_linux_bzimage()` 移出 `CHROME_MICROVM_RT` 锁（保持宿主 `IF=1`）的前提下，通过 AMD `SVM_INT3_INTR` / Intel `PIN_EXT_INTR_EXITING` 捕获 `HwVmExit::ExternalInterrupt` 实现宿主 100 Hz PIT 抢占，并在 8259A PIC 完成 ICW1–ICW4 初始化且解除 IRQ 0 屏蔽（`chipset.is_irq_unmasked(0)`）后向客户机注入实时虚拟时钟中断 `0x20`；同时默认命令行加入 `lpj=1000000 reboot=k` 跳过 BogoMIPS 校准并支持干净复位，输出 `[wmos] linux_microvm boot start ...` 与 `[wmos] linux_microvm boot done ...`；保留并缓存最新 `24` 行控制台日志（`console_lines()` / `MicroVmStatusSnapshot::recent_console`）。
  - `BrowserApp` `Linux` 模式在 `snap.shm_zc_ok` 时展示 **`ZC-SHM`** 徽章，在 `frame_seq == 0 && !snap.recent_console.is_empty()` 时渲染实时深色 Linux 启动控制台视图；`microvm status` / `microvm test` 同步输出 `io=` 与 `shm_zc=` 状态。
- **启动自检与 Stage `[6d/6]` 上游 Alpine Linux `bzImage` 实机启动验收**：
  - `kernel/src/main.rs` 保持 `[wmos] h11_v59 selftest ok ...` 零回归并新增 `[wmos] h12_v60 selftest ok microvm_io=ok shm_zc=ok linux_boot=ok`；全栈版本升至 **`60.0.0` / `26M6000`**。
  - `scripts/verify-qemu.sh` 阶段 **`[6d/6]`** 自动拉取上游 Alpine Linux `v3.21` `x86_64` `vmlinuz-virt`（回退 `v3.20` / `/boot/vmlinuz-*`），构建迷你 `initramfs.cpio.gz` 并封装 48 MiB FAT32 `/tmp/wmos-linux-microvm.img`，以 `-m 512M` 与监控套接字启动 QEMU、自动键入 `microvm boot`，最多等待 90 s 并强制断言 `[wmos] boot ok (v60.0.0)`、`[wmos] microvm_io selftest ok ...`、`shm_zc=true`、`h12_v60 selftest ok`、`[wmos] linux_microvm boot start`、`[wmos] linux_microvm boot done` 与真实 Linux 内核输出 **`Linux version `**。

### 5.63 商用级视觉精修：4K 工作室壁纸、真 `n=4` Squircle、两遍液态玻璃与高精 AA 图标/字体（`v61.0.0`）

- **原创工作室 Baseline SOF0 JPEG 资产内嵌（`kernel/assets/*.jpg`、[kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs)、[scripts/build-images.sh](../scripts/build-images.sh)）**：
  - 新增 5 张无水印工作室 Baseline SOF0（`FF C0`，零 `FF C2` Progressive）JPEG 资产并合计控制在 `573.2 KiB`：`sequoia_4k.jpg`（`3840×2160`，`337.8 KiB`）、`ios18_silk.jpg`（`1280×800`，`52.8 KiB`）、`sonoma_horizon.jpg`（`1280×800`，`97.1 KiB`）、`aurora_borealis.jpg`（`1280×800`，`79.7 KiB`）与 `album_sequoia_nocturne.jpg`（`320×320`，`5.6 KiB`）。
  - `wallpaper.rs` 通过 `include_bytes!` 直接内嵌前 4 张壁纸（保障 `0`-盘 Live ISO `wmos.iso` 在 VMware/实机启动即可渲染 4K 摄影级壁纸），保留全部 8 组历史预设别名与路径并新增 `"silk"`/`"ios18"`/`"aurora_hd"`；旧 BMP/PNG 回退生成器升级为 `320×200` 三次 Hermite 噪声 + `4×4` Bayer 抖动。
  - `scripts/build-images.sh` 将 `music.mp3` 的 ID3v2.3 `APIC` 封面由 `ffmpeg testsrc2` 彩虹条替换为 `kernel/assets/album_sequoia_nocturne.jpg` 并更新专辑元数据为 `"WMOS Studio Originals"`。
- **JPEG 4K 解码提速（[kernel/src/gfx/jpeg.rs](../kernel/src/gfx/jpeg.rs)）**：
  - 在 `oy0 >= oy1` 的不可见 MCU 行仅保留 Huffman 熵解码以同步 `dc_pred`，跳过 `idct_8x8` 与 `comp_buf` 拷贝，显著缩短 QEMU TCG 下 4K 解码耗时。
- **纯整数 AA 图形基元、真 `n=4` 超椭圆 Squircle 与两遍液态玻璃（[kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs)、[kernel/src/gfx/ttf.rs](../kernel/src/gfx/ttf.rs)）**：
  - `draw_rounded_rect_outline_alpha` 改为 `4×4` 超采样 AA 圆环；新增纯 `i128` 四次幂 `squircle_corner_cov_4x4`、`fill_squircle_alpha`、`fill_squircle_gradient_v`、`draw_squircle_rim_aa`、`draw_capsule_aa`、`draw_circle_radial_aa`、`draw_ring_aa` 与 `draw_str_shadowed_soft`（双点柔阴影）。
  - `draw_glass_panel` 升级为两遍可分离方框模糊（`br=5` → `br=3`）+ `+12%` 纯整数 Vibrancy 饱和度提升 + 柔和高光；`draw_soft_shadow` 扩至 6 层投影。
  - `ttf.rs` 新增 `text_width_px`、`draw_str_shadowed` 并对齐 Latin/CJK 位图回退基线。
- **商用图标、窗口边框、高精光标、外壳去黑框与 ARM64 同步（[kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs)、[kernel/src/gfx/ui.rs](../kernel/src/gfx/ui.rs)、[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)、[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)）**：
  - `icons.rs` 切换 `draw_squircle_base` 至真 `n=4` Squircle 与 `draw_line_aa` 抗锯齿胶囊笔触，精修全部 13 枚 Dock/桌面图标（含 Photos 八瓣风车花、Settings 12 齿齿轮、Calendar TTF 日期）与菜单栏微图标。
  - `ui.rs` 升级 `radius=12`、更深柔和阴影、径向渐变红黄绿灯、TTF `13px` 居中窗口标题与 `16×22` 带阴影抗锯齿指针。
  - `plugin.rs` / `desktop.rs` / `player.rs` 大幅柔和菜单栏/Dock/组件/搜索栏玻璃边框，移除 iOS SpringBoard 图标文字黑底胶囊与压角绿点，桌面未选中图标改为柔阴影浮字，Media Player 专辑封面卡片增加柔和投影与 TTF `15px` 标题；并基于首轮渲染截图审查进一步将 `draw_wifi_icon` 升级为 `4×4` 同心圆弧 AA 图标、将 iPadOS 台前调度分屏按钮改为磨砂强调玻璃胶囊、拉开 Dock 与 Home 条间距（`IPADOS_DOCK_AREA_H=82`）、优化 Media 侧栏徽章居中与工具栏右边距、柔和接力通知玻璃并加固 `browser.rs` `load_http_url()` 单次自动 TCP 重试；ARM64 同步升级 `4×4` Bayer 抖动天空、平滑山脊与柔和 Dock 玻璃边框。
- **启动自检与校验契约（[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - 新增 `[wmos] visual_v61 selftest ok art_4k=ok squircle=ok`，校验 4 张内嵌工作室 JPEG 均符合 SOF0 精确尺寸且无 SOF2，并校验 `squircle_corner_cov_4x4` 对称性与角点边界；`scripts/verify-qemu.sh` 同步断言该标记，全栈版本升至 **`61.0.0` / `26M6100`**。

---

### 5.64 `WMIN v2` 双向 Chrome MicroVM、0-盘 Live ISO TrueType 与液态玻璃缓存、2.5GbE 网卡矩阵与跨平台一键安装器（`v62.0.0`）

- **`P1-MicroVM`：双向 `WMIN v2`、`WMFB` IEEE CRC32 与 Linux PID 1 实时渲染（[kernel/src/arch/microvm_dev.rs](../kernel/src/arch/microvm_dev.rs)、[kernel/src/arch/linux_boot.rs](../kernel/src/arch/linux_boot.rs)、[kernel/src/arch/chrome_microvm.rs](../kernel/src/arch/chrome_microvm.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[tools/wmos_chrome_microvm_guest.c](../tools/wmos_chrome_microvm_guest.c)、[tools/wmos_build_linux_chrome_disk.sh](../tools/wmos_build_linux_chrome_disk.sh)）**：
  - `microvm_dev.rs` 升级共享输入环至 **`WMIN v2`**（`SHARED_INPUT_VERSION = 2`，精确 `4096 B` `#[repr(C)]`，向后兼容 `v1`/`v2`），新增 `INPUT_EV_IME_UTF8=8`、`CLIPBOARD_SYNC=9`、`MOUSE_RIGHT=10`、`AUDIO_CTL=11` 与 `clipboard_host`/`clipboard_guest`/`ime_mailbox` 槽位；新增 IEEE 802.3 CRC32（`0xEDB8_8320`）`fb_crc32_ieee()` 及 `push_ime_utf8()`、`set_host_clipboard()`、`guest_clipboard()`、`guest_wmin_tail()`。
  - `linux_boot.rs` 与 `tools/wmos_build_linux_chrome_disk.sh` 为默认命令行补充 **`iomem=relaxed`**（允许 Linux 6.12 `CONFIG_STRICT_DEVMEM=y` 下 `/dev/mem` 映射 `0xE000_0000`/`0xE100_0000`），Guest C99 编译参数锁定 **`-march=x86-64 -mno-avx -mno-avx2`**（匹配 `sanitize_cpuid()`）并优先静态链接直装为 `${rootfs}/init`。
  - `tools/wmos_chrome_microvm_guest.c` 修复 `SharedFbHeader::stride` 像素/字节单位差异（统一为像素宽 `stride = width`）并加入编译期 `sizeof`/`offsetof` 断言；`#ifdef __linux__` PID 1 分支挂载 `devtmpfs`、按需创建 `/dev/mem`、`mmap` 共享页、排空 `WMIN` 事件并回写 `WMOS_GUEST_CLIP_ACK:<url>`、渲染双帧 `320×200` BGRA Chrome 视口（`seq=2`）及 `reserved[0]` CRC32，输出 `[wmos-guest-init] pid=1 linux_ring3_ok=true` 与 `[wmos-guest-init] wmfb_live seq=... crc32=... wmin_acked=... url=...` 后干净 `reboot(0x01234567)`；Chromium rootfs 分支接入 `xdotool`/`xclip`。
  - `chrome_microvm.rs` 启动前重置 `WMFB`/`WMIN` 并预入队 `NAVIGATE_URL("https://qq.com/")`、`CLIPBOARD_SYNC("WMOS_HOST_CLIP_V62")` 与 `IME_UTF8("中文")`，运行后校验 `frame_seq >= 2`、`reserved[0]` CRC32 一致性与 `guest_wmin_tail() >= 1`，输出 `[wmos] linux_microvm guest_live ok seq={} crc_match={} wmin_acked={} clip={}`；新增 `microvm_v62_selftest()`。
  - `browser.rs` 在 `Linux` 模式转发 UTF-8 IME 文本、`Ctrl+C`/`Ctrl+V` 剪贴板同步与去重鼠标移动（预留 `handle_mouse_right()`），顶部渲染 **`ZC-SHM`**、**`IME+Clip`** 与 **`Seq#N`** 状态胶囊。
- **`P2-FontGlass`：0-盘 Live ISO Limine TrueType 引导模块与有界液态玻璃模糊缓存（[boot/limine.conf](../boot/limine.conf)、[kernel/src/main.rs](../kernel/src/main.rs)、[kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs)、[kernel/src/gfx/ttf.rs](../kernel/src/gfx/ttf.rs)、[kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs)）**：
  - `boot/limine.conf` 新增 `module_path: boot():/fonts/system.ttf` 与 `module_string: system.ttf`；`main.rs` 声明 `ModuleRequest` 将引导模块写入 RAMFS 并调用 `gfx::ttf::load_primary_from_bytes()`，且将 `gfx::ttf::init_from_disk()` 移出 `if fs::is_disk_mounted()` 无条件执行，保障 0-盘 `wmos.iso` 首帧即可使用真 TrueType 字体并输出 `[wmos] ttf ok file=/fonts/system.ttf ...`。
  - `wallpaper.rs` 新增 `WALL_GEN: AtomicU64` 与 `generation()`；`fb.rs` 将两遍模糊临时缓冲持久化复用并引入 **`GlassCache`**（`MAX_GLASS_CACHE_SLOTS = 12`、单面板上限 `128_000` 像素、总上限 `960_000` 像素 `< 4 MiB`），以 `(x,y,w,h,bw,bh,radius,tint_raw,tint_alpha,specular_top,wall_gen,bg_sample_hash)`（16 点 FNV-1a 背景采样哈希）为键实现零分配命中拷贝，并新增 `glass_cache_stats()` 与 `glass_cache_selftest()`。
- **`P3-HardwareGUI`：Intel/Realtek 2.5GbE 网卡矩阵、跨平台 GUI 安装向导与 Android APK v62（[kernel/src/drivers/e1000.rs](../kernel/src/drivers/e1000.rs)、[kernel/src/drivers/rtl8169.rs](../kernel/src/drivers/rtl8169.rs)、[kernel/src/installer.rs](../kernel/src/installer.rs)、[tools/wmos_installer_gui.py](../tools/wmos_installer_gui.py)、[tools/wmos_install_wizard.ps1](../tools/wmos_install_wizard.ps1)、[android/wmos-launcher/](../android/wmos-launcher/)）**：
  - `e1000.rs` 补全 Intel I219 Gen 10–14（`0x0D4E..=0x0D55`、`0x15F9..=0x15FC`、`0x1A1C..=0x1A1F`、`0x550A..=0x550D`）与 I225/I226 2.5GbE（`0x15F2..=0x15F3`、`0x125B..=0x125C`），加入 `REG_EXTCNF_CTRL = 0x0F00` / `SWFLAG` 信号量保护并扩展 `e1000_hw_selftest()`。
  - `rtl8169.rs` 覆盖 RTL8168/8111/8169/8101E（`0x8136`/`0x8161`/`0x8162`/`0x8167`/`0x8168`/`0x8169`）、RTL8125/8126 2.5GbE（`0x8125`/`0x8126`）与 Killer E2600（`0x2600`），新增 `is_rtl8125_family()`、`REG_PHYSTAT = 0x6C`、`0x3FFF` RMS 安全掩码与 `rtl8169_hw_selftest()`。
  - `installer.rs` 在 `install_to_disk()` 时自动从 RAMFS 回填 `fonts/system.ttf`，并扩展 `hwcheck` 报告 VT-x/AMD-V 与 GPU/NIC/Wi-Fi PCI ID（保持既有 `[wmos] hwcheck ok ...` 串口契约）。
  - `tools/wmos_installer_gui.py` 原位升级至 `v62.0.0` 四标签深色向导（硬件体检 / 安全制盘 / 无损双系统与回滚 / 离线 Linux Chrome MicroVM 构建）并支持 `--self-test`（`WMOS_INSTALLER_GUI_SELFTEST_PASS`）；新增 Windows 一键启动器 `tools/wmos_install_wizard.ps1`（自动探测 Python+tkinter、UAC 提权、回退 `wmos_flash_usb.ps1` 与 `-SelfTest`）；`android/wmos-launcher/` 升级至 `versionCode="6200"` / `versionName="62.0.0"`，新增设备硬件兼容度与 AVF/pKVM 就绪度卡片及架构切换器。
- **启动自检与校验契约（[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/build-images.sh](../scripts/build-images.sh)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - `main.rs` 新增 `[wmos] h13_v62 selftest ok microvm_v2=ok glass_cache=ok ttf_iso=ok nic_hw=ok`；`scripts/build-images.sh` 将 `wmos_install_wizard.ps1`、`wmos_installer_gui.py`、`wmos_dualboot_assistant.py` 纳入 `dist/wmos-pc-installer-kit.tar.gz` 并运行 GUI 自检；`scripts/verify-qemu.sh` 断言 Legacy BIOS 0-盘 `[wmos] ttf ok file=/fonts/system.ttf`、Boot #1 与 Stage `[6d/6]` 的 `microvm_v2`/`h13_v62` 自检以及 Stage `[6d/6]` 真实 PID 1 `linux_ring3_ok=true`、`wmfb_live`、`linux_microvm guest_live ok` 与 `crc_match=true`；全栈版本升至 **`62.0.0` / `26M6200`**。

---

### 5.65 持续运行 Linux MicroVM 会话、FAT32 流式只读 ext4 rootfs 与 Stage-1 模块加载（`v63.0.0`）

- **FAT32 流式 Extent 与只读 VirtIO-Blk 后端（[kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs)、[kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs)、[kernel/src/arch/microvm_dev.rs](../kernel/src/arch/microvm_dev.rs)）**：
  - `fat32::cluster_chain_extents()` 与 `fs::file_extents_with_bus()` / `fs::file_extents()` 将连续 FAT32 簇合并为 `(lba_start, sector_count)` Extent 列表（带 FAT 扇区缓存与总容量校验），彻底告别将数百 MiB `chrome-rootfs.ext4` 读入堆内存。
  - `VirtioMmioDevice` 将 `blk_disk: Vec<u8>` 升级为 `enum BlkBackend { Memory(Vec<u8>), HostExtents { ... } }`，`HostExtents` 通过 `drivers::block::read_sectors()` 按 `<= 128` 扇区流式读取并配备 64 扇区（`32 KiB`）单块缓存，向客户机通告 **`VIRTIO_BLK_F_RO` (`1 << 5`)**（写入返回 `VIRTIO_BLK_S_IOERR`）。
  - `ChromeMicroVmSurface::new_pmm_backed_with_cap()` 预分配 `1024×768` 零拷贝 PMM 页帧容量并允许客户机动态调整 `hdr.width`/`hdr.height`（如 `320×200`、`640×400`、`1024×640`）。
- **时间片化无上限 `LinuxVmSession` 与主循环调度（[kernel/src/arch/linux_boot.rs](../kernel/src/arch/linux_boot.rs)、[kernel/src/arch/chrome_microvm.rs](../kernel/src/arch/chrome_microvm.rs)、[kernel/src/main.rs](../kernel/src/main.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)）**：
  - `linux_boot::build_session_cmdline(ram_mib, has_rootfs)` 统一使用 `rdinit=/init`，仅在挂载 rootfs 时追加 `wmos_root=/dev/vda`，并将内存钳位在 `[64, 2048]` MiB（有 rootfs 时默认 `min(1024, usable_mib)`，宿主保留 `65536` 帧 / `256 MiB`；纯 initramfs 默认 `128 MiB`）。
  - `LinuxVmSession` 将 VM 状态持久化于 `ChromeMicroVmRuntime`，`session_run_slice(max_exits = 4096)` 在 PIT tick 推进或配额用尽时返回 `SliceOutcome`，无总退出/时间上限；`service_tick()` 使用 `RT_CHECKED_OUT` 标志将运行时移出自旋锁（保持宿主 `IF=1`），并在 `main.rs` 主循环中持续驱动（活跃期间跳过 `cli`/`hlt` 空闲休眠）。
  - 独立维护 `pending_blk_irq`、`pending_net_irq` 与 `pending_timer_irq`（优先级 BLK IRQ 5 > NET IRQ 6 > PIT IRQ 0），严格受 `chipset.is_irq_unmasked()` 门控；`microvm_io::VirtualChipset` 记录 8259A **ICW2 向量基址**（`pic_master_vector_base`/`pic_slave_vector_base` + `irq_vector(irq)`），匹配 Linux `noapic` 模式下主 PIC `0x30` / 从 PIC `0x38` 重映射（消除 `No irq handler for 0.32` 与时钟停滞）。
  - Shell 新增异步 `microvm start [ram_mib]`、`microvm stop`、`microvm nav <url>`，增强 `microvm status` 输出 `[wmos] microvm session state=<running|idle> exits={} frame_seq={} ram={}MiB`；`microvm boot` 同步包装会话并保持全部 `v62` 标记逐字兼容；桌面 `Browser` `Linux` 模式改为非阻塞 `start_session(None)` 并提供 `take_linux_frame_dirty()`。
- **PID 1 Stage-1 内核模块加载、ext4 挂载与 `--rootfs-probe`（[tools/wmos_chrome_microvm_guest.c](../tools/wmos_chrome_microvm_guest.c)、[tools/wmos_build_linux_chrome_disk.sh](../tools/wmos_build_linux_chrome_disk.sh)）**：
  - PID 1 读取 `/proc/cmdline`：不含 `wmos_root=` 时原样执行 `v62` `run_linux_pid1_init()`；含 `wmos_root=` 时挂载 `/proc`/`/sys`/`/dev` 并经 `SYS_finit_module`（忽略 `EEXIST`）按 `/lib/modules/wmos.order` 加载模块，轮询 `/dev/vda`（最长 `15 s`），以 `MS_RDONLY` 挂载 `ext4` 至 `/mnt/root`，`MS_MOVE` + `chroot` 后 `execv("/sbin/wmos-chrome-init")`。
  - `/sbin/wmos-chrome-init` 挂载可写 `tmpfs`（`/tmp`、`/run`、`/var/tmp`、`/dev/shm`），检测存在 `chromium`/`chromium-browser` 时以 `--no-sandbox --disable-gpu --kiosk` 启动 Xvfb + Chromium，否则启动 `--rootfs-probe` 持续每 ~100 ms 渲染动态 `640×400` BGRA 帧并响应 `WMIN` `NAVIGATE_URL`（回写 `WMOS_GUEST_NAV_ACK:<url>`，CRC32 升级为 256 项纯整数查表）。
  - `wmos_build_linux_chrome_disk.sh` 新增 `--build-probe-bundle`、`--kernel-modloop` 与 `extract_modules_closure()`（支持经 `unsquashfs` 从 Alpine `modloop-virt` 提取与内核版本匹配的完整 `virtio_mmio`/`virtio_blk`/`ext4` 传递依赖并解压 `.ko.{gz,zst,xz}`，`ext4` 缺失时立即报错退出），同步升级 `--mode alpine-chromium` 共用 Stage-1 与 `/sbin/wmos-chrome-init`。
- **启动自检与 Stage `[6e/6]` 端到端 CI 校验（[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)、[.github/workflows/build.yml](../.github/workflows/build.yml)）**：
  - 新增 `[wmos] microvm_v63 selftest ok extents=ok blk_ro=ok session=ok cmdline=ok` 与 `[wmos] h14_v63 selftest ok microvm_session=ok`；`.github/workflows/build.yml` 增装 `cpio zstd xz-utils` 并收集 `dist/qemu-microvm-rootfs.log`。
  - Stage `[6e/6]` 拉取同版本 Alpine `vmlinuz-virt` + `initramfs-virt` + `alpine-minirootfs`，构建 128 MiB FAT32 镜像并在 `-m 1536M` QEMU 下实测 `microvm start 512` → `probe ok` → `frames=` → `microvm nav https://example.org/` → `nav_ack` → `microvm status` → `microvm stop`。
  - **诚实边界**：CI（无 `/dev/kvm`，TCG 嵌套 AMD-V）使用轻量 `probe` rootfs 验证完整 Stage-1 + ext4 + 会话链路；真实 Chromium 通过 `--mode alpine-chromium` 与 VMware/物理机 VT-x 手工步骤交付，客户机 NAT 网络桥接已在 `v64.0.0` 补齐。

---

### 5.66 商业化基础核心补齐：MicroVM VirtIO-Net NAT 网关、持久化偏好与全局右键、签名在线应用商店与 OTA/崩溃恢复 UI（`v64.0.0`）

- **`T1-MicroVM-NAT`：纯整数 MicroVM VirtIO-Net NAT 网关与实时会话遥测（[kernel/src/arch/microvm_nat.rs](../kernel/src/arch/microvm_nat.rs)、[kernel/src/net/tcp.rs](../kernel/src/net/tcp.rs)、[kernel/src/arch/microvm_dev.rs](../kernel/src/arch/microvm_dev.rs)、[kernel/src/arch/chrome_microvm.rs](../kernel/src/arch/chrome_microvm.rs)、[tools/wmos_chrome_microvm_guest.c](../tools/wmos_chrome_microvm_guest.c)、[tools/wmos_build_linux_chrome_disk.sh](../tools/wmos_build_linux_chrome_disk.sh)）**：
  - `MicroVmNat`（`10.0.20.1/24` 网关 MAC `52:54:00:60:00:FE` <-> `10.0.20.2/24` 客户机 `eth0`）完整实现以太网/IPv4 帧处理：ARP 应答、RFC 2131 DHCP（`DISCOVER`/`OFFER`/`REQUEST`/`ACK`）、ICMP Echo 应答及宿主 Ping 代理、UDP `:53` DNS 代理（内置 `wmos.local`/`gateway.wmos` -> `10.0.20.1` 解析并转发外部域名至 `crate::net::dns_resolve()`）、以及最多 `MAX_NAT_TCP = 16` 条并发 TCP NAT 会话（含本地 `10.0.20.1:80` HTTP 200 健康响应页与外部 `NatTcpSocket` 非阻塞宿主代理）；`microvm_nat_selftest()` 输出 `[wmos] microvm_nat selftest ok arp=ok dhcp=ok icmp=ok dns=ok tcp_http=ok`。
  - `net/tcp.rs` 新增非阻塞 `NatTcpState` / `NatTcpSocket` / `poll_nat_rx()`；`microvm_dev.rs` 新增 `has_net_rx_avail()` 与分页 RX 注入 `inject_net_rx_mem()`；`chrome_microvm.rs` 将 `nat: MicroVmNat` 与 `pending_rx_frames` 接入 `LinuxVmSession`，修复实时 `LAST_EXITS`/`LAST_FRAME_SEQ` 遥测（`microvm status` 在运行中实时更新 `exits` 与 `frame_seq`，不再停留在启动初值），新增 `microvm_v64_nat_selftest()` 输出 `[wmos] microvm_v64_nat selftest ok nat=ok rx_mem=ok`。
  - `wmos_build_linux_chrome_disk.sh` 在 `extract_modules_closure()` 根列表加入 `"virtio_net"`，在 `/sbin/wmos-chrome-init` 自动配置 `lo`、`eth0`（`10.0.20.2/24` + 默认路由 `10.0.20.1`）与 `/tmp/resolv.conf`（`nameserver 10.0.20.1`），并在 probe 镜像预设 `/etc/resolv.conf`；`wmos_chrome_microvm_guest.c` 在 `run_rootfs_probe()` 新增 `probe_guest_nat_network()`（2 s UDP DNS 查询 `wmos.local` + 2 s TCP HTTP GET `10.0.20.1:80`），成功时向 `/dev/kmsg` 输出 `[wmos-guest-rootfs] net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok`。
- **`T2-Prefs-RightClick-Desktop`：持久化偏好引擎、液态玻璃右键菜单与全能文件关联（[kernel/src/prefs.rs](../kernel/src/prefs.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)）**：
  - 新增 `kernel/src/prefs.rs`（`PREFS_PATH = "/disk/wmos-prefs.cfg"`、`MIN_MICROVM_RAM_MIB = 64`、`MAX_MICROVM_RAM_MIB = 2048`），以健壮 `key=value` 格式跨冷重启持久化 `theme`/`wallpaper`/`locale`/`ui_plugin`/`volume`/`hostname`/`dns_ip`/`dns_port`/`auto_dhcp`/`oobe_done`/`microvm_ram_mib`（0-盘 Live ISO 下安全回落纯内存）；提供 `get()`、`set_field()`、`load_from_disk()`、`save_to_disk()`、`reset_defaults()` 与 `prefs_selftest()`，输出 `[wmos] prefs saved key={} val={}`、`[wmos] prefs loaded file=/disk/wmos-prefs.cfg theme={} locale={} vol={} host={}` 与 `[wmos] prefs selftest ok parse=ok clamp=ok persist_fmt=ok`。
  - `DesktopState::new()` 自动调用 `apply_persisted_prefs()` 恢复已落盘的语言/主题/音量/主机名/DNS（`F2` 快速形态预览热键采用非持久化 `apply_ui_plugin_internal(..., false)`，仅显式 `ui use` / Settings / Control Center / `prefs set ui_plugin` 写入默认启动外壳）；`DesktopState::handle_tick()` 接入 `browser.take_linux_frame_dirty()` 实现 MicroVM 新帧自动实时重绘；新增 `ContextMenuKind`/`ContextMenuState`（桌面空白区 5 项液态玻璃菜单、聚焦应用内 4 项剪贴板菜单，并在 Chrome Linux 模式将右键直通 `browser.handle_mouse_right()`）；新增 `FileAssoc`/`classify_file_assoc()` 打通 Finder 双击/回车通用打开（文本/源码 -> Notes、图片 -> Paint、音视频 -> Media、HTML -> Chrome）；新增 `desktop_v64_selftest()` 输出 `[wmos] desktop_v64 selftest ok context_menu=ok file_assoc=ok prefs=ok`。
- **`T3-AppStore-OTA-CrashUX`：Ed25519 签名实时 `.wapp` 应用商店、崩溃可读摘要与设置更新页（[kernel/src/pkg/store_live.rs](../kernel/src/pkg/store_live.rs)、[kernel/src/arch/crash.rs](../kernel/src/arch/crash.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - 新增 `kernel/src/pkg/store_live.rs`，复用 `pkg/wapp.rs` 双层 RFC 8032 Ed25519 PKI 与 SHA-256，内置 6 款官方签名目录应用（`wmos-calc-pro`/`wmos-hex-inspect`/`wmos-net-bench`/`wmos-sys-diag`/`wmos-md-viewer`/`wmos-audio-tone`），安装时落盘 `/disk/apps/<id>.wapp` 与 `/disk/apps/registry.cfg`（`WMOS-STORE-REG1`）跨冷重启保留并 fail-closed 拦截篡改与吊销密钥；提供 `install_catalog_app()`、`install_from_path()`、`uninstall_app()`、`launch_app()`、`list_installed_persistent()` 与 `store_live_selftest()`，输出 `[wmos] appstore install ok id={} ver={} sig=ed25519 sha256={}`、`[wmos] appstore launch ok id={}`、`[wmos] appstore uninstall ok id={}` 与 `[wmos] store_live selftest ok catalog=6 sig_verify=ok tamper_reject=ok registry=ok`。
  - `crash.rs` 新增纯解析函数 `parse_human_summary()`、`human_summary()`（格式 `Crash: reason=<r> ver=<v> rip=<rip> cr2=<cr2>`，自动截断黑匣子尾区且拒绝缺失/伪造头）与 `crash_ux_selftest()` 输出 `[wmos] crash_ux selftest ok parse=ok corrupt_reject=ok`。
  - `AppStoreApp` 全面接入 `store_live`（展示 `Ed25519 Verified` 徽章与持久已装计数，支持商店一键安装/启动/卸载与原有 `Bundles` 分栏）；`SettingsApp` 新增第 5 个 **`Update`** 标签页（展示当前版本 `v64.0.0`、A/B OTA 槽位状态、离线预检与 `Crash Recovery` 可读摘要及一键清理按钮）。
- **启动聚合自检、Shell 扩展与冷重启/NAT CI 验收（[kernel/src/main.rs](../kernel/src/main.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - `main.rs` 新增 `[wmos] h15_v64 selftest ok nat=ok prefs=ok desktop=ok store=ok crash_ux=ok`；`shell.rs` 新增 `prefs [show|set|reset|selftest]`（`COMMANDS` `200 -> 201`，总命令数增至 **`286` 条**）并扩展 `appstore [selftest|list|installed|install|uninstall|run]` 与 `crash [status|summary|test|show|clear]`。
  - `scripts/verify-qemu.sh` 在 UEFI Boot #1 写入 `prefs set hostname wmos-v64-ci` 与 `appstore install/run wmos-calc-pro` 并断言全部 `v64` 自检，在 **UEFI Boot #2 冷重启**实测恢复 `[wmos] prefs loaded file=/disk/wmos-prefs.cfg`、`host=wmos-v64-ci`、`wmos-calc-pro` 持久化列表及 `[wmos] crash summary ok Crash: reason=`，并在 **Stage `[6e/6]`** 实测客户机加载 `virtio_net.ko`、配置 `eth0=10.0.20.2/24` 与端到端 `[wmos-guest-rootfs] net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok`；全栈版本升至 **`64.0.0` / `26M6400`**。

---

### 5.67 原生 4K/FHD 光学摄影壁纸体系、无锯齿 JPEG 盒式降采样/双线性色度与 ARM64 实景桌面（`v65.0.0`）

- **全套 100% CC0 / NASA Public Domain 原生光学摄影母版（`kernel/assets/*`、[docs/THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)）**：
  - 彻底淘汰原有的 `1344×756` 放大壁纸、`320×200` 程序化卡通山脊生成函数、`120×75` 16 色玩具 GIF 与 `320×180` FFmpeg 彩条测试相片，全部替换为由 `9MP–36MP` 原生光学单反与 NASA JWST 原片经 Lanczos 超采样压制的 Baseline SOF0 高码率资产（`4:4:4` 无色度抽样 + 4K 3× 码率，总计 `2.74 MiB`）：
    - `sequoia_4k.jpg`（`3840×2160` 4K UHD，`1008 KiB`，源自 36MP CC0 银河高山湖）
    - `sonoma_horizon.jpg`（`1920×1080` `4:4:4`，`230 KiB`，源自 18MP CC0 优胜美地半圆顶日落）
    - `aurora_borealis.jpg`（`1920×1080` `4:4:4`，`201 KiB`，源自 17MP CC0 挪威罗弗敦极光峡湾）
    - `ocean_pacific.jpg`（`1920×1080` `4:4:4`，`242 KiB`，源自 23MP CC0 玄武岩海崖巨浪，带顶部微暗角提升菜单栏白字对比度）
    - `cupertino_alpine.jpg`（`1920×1080` `4:4:4`，`330 KiB`，源自 9MP CC0 新西兰特卡波冰川湖雪峰）
    - `ios18_silk.jpg`（`1920×1200` `4:4:4`，`372 KiB`，NASA 韦伯望远镜船底座星云宇宙悬崖 Public Domain）
    - `album_sequoia_nocturne.jpg`（`640×640` `4:4:4`，`69 KiB`，12× 码率专辑封面）、`arm64_sequoia_640x480.jpg`（`640×480` `4:4:4`，`62 KiB`）、`cupertino_photo.png`（`640×360` 256 色实景 PNG，`160 KiB`）与 `ocean_wave.gif`（`640×360` 256 色 Floyd-Steinberg 实景 GIF89a，`128 KiB`）。
- **纯整数 JPEG 盒式区域降采样、双线性色度插值与子 LSB 有序抖动（[kernel/src/gfx/jpeg.rs](../kernel/src/gfx/jpeg.rs)、[kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs)）**：
  - `jpeg.rs` 将 `decode_jpeg()` 原先丢弃 75–89% 像素的最近邻点抽样升级为**流式 MCU 区域盒式平均降采样**（4K `4:2:0` -> `1920×1080` 走零分配精确 2×2 亮度均值快路径、常规比例走环形行累加器 `strip_rows * out_w`，配合稀疏零行跳过 `idct_8x8` 加速 2–3×），并将 `4:2:0`/`4:2:2` 色度升采样升级为 **`sample_chroma_bilinear()` 纯整数 Q8 双线性插值**（等价 libjpeg-turbo Fancy Upsampling `[9,3,3,1]` 权重，消除 2×2 色块阶梯）；新增 `decode_jpeg_to_dims()` 与 `jpeg_v65_quality_selftest()`。
  - `fb.rs` 在 `pack_bilinear_rgb_image()` 引入 **`BAYER4_Q16` 4×4 子 LSB 有序舍入抖动**（范围 `2048..=63488`，纯色零噪点、渐变彻底消除 8-bit 色彩断层）。
- **壁纸全实景化、设置图库真实缩略图与竖屏分辨率保底（[kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - 删除全部程序化卡通壁纸生成器；`target_dims_for()` 将低堆保底从 `1280×800` 提至 `1920×1080`（`>= 16 MiB` 空闲）/`1600×1000`，根治 `640×960` 竖屏 iOS 纵向拉伸；`apply_resolved()` 对全部内置预设路径（含 `.bmp`/`.png` 兼容路径）均直解对应全分辨率 `4K`/`1080p` 光学母版，`init()` 以盒式降采样实景生成 `/home/wmos/Pictures/*.bmp` 并写入真摄影 `cupertino.png`/`ocean_wave.gif`；`render_preset_swatch()` 在 `Settings` 壁纸图库中按需惰性缓存 `96×54` 真实摄影缩略图（零开机耗时），新增 `gallery_thumb_selftest()`。
- **ARM64 零分配原生 Baseline JPEG 实景桌面与 `/disk/Media/` 实景相片（[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[scripts/build-images.sh](../scripts/build-images.sh)、[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - `kernel-aarch64/src/ui.rs` 内嵌 `arm64_sequoia_640x480.jpg` 并新增零堆分配、纯整数 `#![no_std]` `decode_jpeg_wallpaper_640x480()` 直接解码写入 `640×480` 帧缓冲，同时修复回落路径去除 `/ 100` 水平阶梯量化。
  - `scripts/build-images.sh` 将 `/disk/Media/photo_pro.webp` 与 `/disk/Media/prog_photo.jpg` 从 `ffmpeg testsrc2/smptebars` 替换为 `1280×720` 真摄影（`ocean_pacific.jpg` / `cupertino_alpine.jpg`），并为 `aurora_chill.mp3` 补齐 `640×640` 极光专辑封面（与 `music.mp3` `640×640` 优胜美地封面并列）。
  - `main.rs` 扩展 `visual_v61` 校验全部 6 幅 4K/FHD SOF0 母版并新增 `[wmos] visual_v65 selftest ok studio_hd=ok jpeg_box_chroma=ok gallery_thumb=ok png_gif=ok`（同步纳入 `verify-qemu.sh` 断言）；全栈版本升至 **`65.0.0` / `26M6500`**。

### 5.68 深度活接线与商用全栈打磨：开机网络偏好与 MicroVM NAT 遥测、`.wapp` 全桌面联动、全图像盒式降采样与 ARM64 实景实时桌面（`v66.0.0`）

- **开机网络偏好活接线、动态主机名解析与 MicroVM NAT 实时遥测（[kernel/src/arch/microvm_nat.rs](../kernel/src/arch/microvm_nat.rs)、[kernel/src/arch/chrome_microvm.rs](../kernel/src/arch/chrome_microvm.rs)、[kernel/src/net/mod.rs](../kernel/src/net/mod.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[kernel/src/main.rs](../kernel/src/main.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - `microvm_nat.rs` 新增 `NatStats` 实时流量统计（`tx_frames`、`rx_frames`、`dns_queries`、`tcp_opened`、`tcp_active`、`udp_proxied`）与 `MicroVmNat::stats()`，并补齐面向非网关目标的外部 UDP 宿主代理（经 `net::udp_exchange()` 转发）。
  - `chrome_microvm.rs` 通过原子遥测计数器将实时 NAT 流量暴露至 `MicroVmStatusSnapshot`（`nat_tx_frames`/`nat_rx_frames`/`nat_dns_queries`/`nat_tcp_active`/`nat_udp_proxied`）；`start_session_internal(None)` 在挂载 rootfs 时正式尊重持久化偏好 `prefs::get().microvm_ram_mib`（按安全上限钳位，保持 `128 MiB` initramfs-only 默认兼容）；新增 `microvm_v66_selftest()`（输出 `[wmos] microvm_v66 selftest ok nat_stats=ok ram_pref=ok`）。
  - `net/mod.rs` 新增 `apply_persisted_net_prefs() -> bool`（非零 `prefs.dns_ip:dns_port` 立即生效并输出 `[wmos] net prefs applied dns=... auto_dhcp=...`）、动态本机名解析（同时匹配 `"wmos-mac"` 与 `prefs.hostname`）以及 `net_prefs_v66_selftest()`（输出 `[wmos] net_prefs_v66 selftest ok hostname_dns=ok auto_dhcp_flag=ok`）。
  - `main.rs` 在 `gfx::shortcuts::init()` 之后立即执行 `prefs::load_from_disk()`，在开启中断与 `dhcp_acquire_boot()` 之前调用 `net::apply_persisted_net_prefs()` 决定是否执行开机自动 DHCP（禁用时打印 `[wmos] auto_dhcp skipped by prefs`；DHCP 成功后若配置了自定义非零 DNS 则重新覆盖），并在 `shell.rs` 中将 `HOST`、`hostname [name]`、`uname -a/-n`、`neofetch`、`backup save/restore` 全部接入动态 `prefs.hostname`，`prefs set` 修改网络偏好立即生效，`microvm status` 会话行追加实时 `nat_tx={} nat_rx={} nat_dns={} nat_tcp={}` 计数器。
  - `browser.rs` 在 Linux MicroVM 工具栏新增运行态 **`Stop MicroVM`**（`ClickTarget::StopLinuxMicroVm`）、可点击循环切换的 **`RAM 256M/512M/1024M`** 胶囊（`ClickTarget::CycleMicroVmRam`，持久化写入 `prefs`）与实时 **`NAT 10.0.20.2`** 流量遥测徽章。
- **Signed `.wapp` 全桌面贯通、Finder 键盘与实时过滤、Settings 交互控台与媒体拖拽（[kernel/src/gfx/shortcuts.rs](../kernel/src/gfx/shortcuts.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - `shortcuts.rs` 新增 `has_package_shortcut()`、`remove_by_target_pkg()` 及全部 6 款 `store_live` `.wapp` 应用的图标字形/色板与 `/disk/desk.cfg` 持久化钉选支持。
  - `apps.rs` 为 Finder 新增 `.wapp` 双击/回车关联安装（`FilesAction::InstallWapp(String)`，不再误以记事本打开二进制）、完整方向键/回车/退格导航与 `/` 实时文件名过滤；App Store Discover 与 Installed 视图新增 `[+DT]`/`[ON DT]` 桌面钉选按钮；Settings 新增 `Network & MicroVM Prefs` 交互区（`SettingsAction::ToggleAutoDhcp`、`CycleMicroVmRam` 与实时 `Hostname`/`DNS` 展示）以及 `Update` 标签页可点击 **`Confirm Slot`**（`SettingsAction::OtaConfirmSlot`）与 **`Rollback`**（`SettingsAction::OtaRollback`）按钮。
  - `player.rs` 启动同步并双向持久化 `prefs.volume`，新增 `handle_drag()` 支持进度条与音量条连续左键拖拽调节；`desktop.rs` 全量贯通上述交互、Launchpad/Spotlight/Desktop `.wapp` 搜索启动与 Control Center 音量持久化，清理冗余旧锁屏绘制逻辑，新增 `desktop_v66_ux_selftest()`（输出 `[wmos] desktop_v66 selftest ok finder_wapp=ok finder_nav=ok wapp_pin=ok`）。
- **全格式无锯齿盒式降采样与 OOBE/Prefs 双向同步（[kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs)、[kernel/src/gfx/png.rs](../kernel/src/gfx/png.rs)、[kernel/src/gfx/gif.rs](../kernel/src/gfx/gif.rs)、[kernel/src/gfx/oobe.rs](../kernel/src/gfx/oobe.rs)）**：
  - 在 `wallpaper.rs` 提供共享纯整数流式行累加盒式区域降采样器 `BoxRowAccum` 与 `fit_dims_within()`，将 `PNG`、`GIF`、`BMP`、`PPM` 与未压缩/RLE `TGA` 全线从最近邻抽样升级为抗锯齿区域平均，并新增 `decode_png_to_dims()`、`decode_gif_to_dims()`、`decode_bmp_to_dims()` 与 `image_box_v66_selftest()`（16×16 棋盘格缩至 8×8 均呈中灰，输出 `[wmos] image_box_v66 selftest ok png=ok gif=ok bmp=ok`）。
  - `oobe.rs` 实现 `OobeState::complete()` 与 `is_completed_on_disk()` 同 `prefs.rs`（`locale`/`hostname`/`oobe_done`）双向同步。
- **ARM64 全形态实景摄影桌面、真实 VFS 与实时遥测（[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)、[kernel-aarch64/src/vfs.rs](../kernel-aarch64/src/vfs.rs)、[kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)）**：
  - `ui.rs` 新增 `.bss` 单次解码壁纸缓存 `CACHED_WALL_FB` 与纯整数双线性 Cover-fit 缩放函数 `blit_studio_wallpaper()`；`DesktopTelemetry` 接入真实 `uptime_ms`、`heap_used_kib`/`heap_total_kib`、`vfs_files`、`mmu_enabled` 与真实 `MIDR_EL1` 芯片型号解码（`cpu_short_name()`/`cpu_full_name()`），消除 Activity Monitor 固定模拟条比例与硬编码 CPU 名。
  - `apps_ui.rs` 将 Desktop / iPadOS Tablet / iOS Phone 统一形态视图全部切至 `blit_studio_wallpaper()` 实景壁纸，并将 `draw_files_pane()` 接入零分配 `vfs::list_entries_copy()` 展示真实内核 VFS 文件与字节数。
  - `main.rs` 聚合四项新自检为 **`[wmos] h16_v66 selftest ok microvm_v66=ok net_prefs=ok img_box=ok desktop_v66=ok`**，同步写入 [scripts/verify-qemu.sh](../scripts/verify-qemu.sh)（UEFI Boot #1、Boot #2 冷重启及 Stage `[6e/6]` 实时 `nat_tx=`/`nat_dns=` 断言）；全栈版本升至 **`66.0.0` / `26M6600`**。

### 5.69 苹果发布级 Liquid Glass 视觉体系与全桌面微交互精修（`v67.0.0`）

- **Liquid Glass 图形原语、Sequoia 双层窗框、8 向缩放与情景光标（[kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs)、[kernel/src/gfx/ui.rs](../kernel/src/gfx/ui.rs)、[kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs)、[kernel/src/gfx/kiosk.rs](../kernel/src/gfx/kiosk.rs)）**：
  - `fb.rs` 将全套圆角钳位上限由 `24px` 放宽至 `48px`（完整支撑 `r=34` iPhone 机身与 `r=28` 锁屏头像）、毛玻璃模糊阈值升至 `640_000` 像素并升级为弧形顶角镜面高光与底边反光；新增苹果 HIG 原生控件原语 `draw_apple_scrollbar()`、`draw_apple_toggle()`、`draw_apple_slider()`、`draw_apple_tooltip()`、`fill_top_squircle_gradient_v()` 与 `draw_line_aa()`。
  - `ui.rs` 新增 `ResizeEdge`（8 方向四边+四角）、`CursorStyle`（`Arrow`/`Hand`/`IBeam`/`ResizeH`/`ResizeV`/`ResizeDiagNwSe`/`ResizeDiagNeSw` 7 种矢量轮廓光标及 `set_visible()` 触控隐藏）、`Window::draw_themed_ex()`（修复活跃/非活跃高光描边恒等缺陷，活跃窗体分层投影与外暗环、非活跃窗体灰化交通灯、悬停交通灯显现 `×`/`−`/`+` 矢量符号、移除旧式右下角 3 方块缩放点，支持 iPadOS 18 `borderless_ipad=true` 无边框大圆角与居中 `•••` 多任务胶囊）、`Window::resize_edge_hit_test()`、`Window::traffic_cluster_hit_test()` 及 `ui_apple_v67_selftest()`（输出 `[wmos] ui_apple_v67 selftest ok chrome=ok resize_edges=ok cursor=ok`）。
  - `icons.rs` 将 `Finder` 修正为精确 `n=4` 超椭圆蒙版、`Chrome` 柔化为珠光底色、`Notes`/`Calendar` 顶栏严格裁切至超椭圆轮廓、精修 `Calculator`/`Settings` 抗锯齿细节并将 `draw_pkg_icon` 全部替换为 `draw_line_aa()`，新增 `draw_badge_count()`；`kiosk.rs` 彻底重做为摄影壁纸衬底 + 双栏 Liquid Glass 商用看板（左侧大号 TTF 时钟 + 2×2 系统/物联网 Bento 卡片，右侧 Fleet Signage 英雄卡片与底部浮空毛玻璃状态胶囊）。
- **macOS 7 槽菜单栏、Dock 抛物线放大、iPadOS 分屏拖拽、iOS 18 真灵动岛与去标签化影音播放器（[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)）**：
  - `plugin.rs` 启用基于 `ttf::text_width_px` 的 7 槽菜单栏 `macos_menu_layout_7()`（`Apple | ActiveApp | File | Edit | View | Window | UI`），活跃应用名加粗、托盘去灰框盒且时钟精简为 `HH:MM`；macOS Dock 支持抛物线悬停放大抬升（`+9/+4/+1px`）、对称毛玻璃竖分隔线、底部 `>= 4px` 留白发光圆点与 `draw_apple_tooltip()` 带尖角提示。
  - iPadOS 18 去除亮蓝调试徽章与悬浮 `50/50` 标签，支持中轴分屏条拖拽命中 `ChromeHit::IpadSplitDivider`（读取 `UiChromeContext.ipados_split_pct` `30..=70`），台前调度升级为无假交通灯的毛玻璃迷你窗格卡片，Dock 与 Home Indicator 保持 `14px` 留白。
  - iOS 18 灵动岛改为无灰边纯黑 `#000000` 胶囊（去除常驻 `WMOS 18` 调试字，播放态显示动态均衡柱、空闲态显示镜头微光、展开态区分通知/播放）；两枚桌面小组件采用无灰边 `r=22` 液态玻璃圆角并去除 `Intel HDA`/`2c SMP` 底层字样，音乐小组件支持交互命中 `ChromeHit::IosMusicPlayPause`/`IosMusicNext`；SpringBoard 将 `Finder` 命名为 `文件`/`Files`、首屏完整容纳全部 13 款应用并为图标文字加柔阴影，编辑模式提供右上角 `完成`/`Done` 胶囊；新增 `plugin_apple_v67_selftest()`（输出 `[wmos] plugin_apple_v67 selftest ok menubar=ok ipad_split=ok ios_hig=ok`）。
  - `player.rs` 消除 3 处重复状态标签与粗重色块：左侧改为毛玻璃分段控制 + 内缩圆角选中条 + `draw_apple_scrollbar()`，主舞台采用 `r=14` 圆角封面 + 单行静谧元信息，底部整合单套 `draw_apple_slider()` 进度条、居中圆形播放簇与音量滑块。
- **桌面窗口微交互、7 槽双语菜单、Alt+Tab HUD、Spotlight 导航、Activity Monitor Bento 与五大内置应用精修（[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `desktop.rs` 重构通知 Toast（按来源匹配真实应用图标、统一 `296×58` 毛玻璃+可点击 `×` 关闭、定位于右下角 Dock 上方避免遮挡终端与分屏标题栏）；修复 iOS 单应用双标题栏并默认隐藏竖屏手机桌面指针；打通交通灯悬停符号、双击标题栏最大化/还原、拖拽最大化窗体自动还原、8 向边缘/四角缩放与动态情景光标、Sequoia 拖边毛玻璃吸附预览（左/右/顶）与松手吸附、`Alt+Tab` 居中毛玻璃应用切换 HUD、7 槽双语悬停滑切菜单（含 `Edit`/`Window` 实操）、Spotlight 方向键与鼠标行点击选择、iPadOS 分屏条实时拖拽、Control Center 滑块连续拖拽与 Wi-Fi 卡片切换、Activity Monitor 2×2 Bento 卡片重构、48px/28px TrueType 锁屏与通知中心时钟及 Mission Control 迷你窗格；新增 `desktop_apple_v67_selftest()`（输出 `[wmos] desktop_apple_v67 selftest ok zoom=ok resize=ok snap=ok switcher=ok spotlight=ok menubar=ok`）。
  - `apps.rs` 精修五大应用：Calculator 聚焦即响应键盘且支持大号 TrueType 右对齐读数、橙白反转当前运算符高亮与浅色模式；Finder 新增可点击路径面包屑栏、前进/后退历史栈、底部统计状态栏、空目录占位、自适应网格列数、`draw_apple_scrollbar()` 与专属右键菜单（`ContextMenuKind::FinderItem`）；Settings 切换至 `draw_apple_toggle()` 胶囊拨片与可拖拽 `draw_apple_slider()`；App Store 与 TextEdit 补齐悬停反馈、圆角卡片、浅色模式适配、未保存圆点、`Ctrl+X` 剪切与悬浮滚动条。
- **ARM64 零分配毛玻璃引擎与全形态苹果级精修（[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)）**：
  - `kernel-aarch64/src/ui.rs` 新增 `.bss` 静态缓冲两遍可分离毛玻璃模糊（`r=4`+`r=3`、`+14%` 鲜活度、弧形镜面高光）与外侧纯整数 `isqrt_u64` 投影、4×4 子像素抗锯齿与 `n=4` 超椭圆超采样；桌面菜单栏去除 `AVF LIVE` 灵动岛改为苹果徽标 + `WMOS ARM64` + 分隔清晰的右状态栏；主窗体去除 12 个灰框盒与全部 `[...]` 字面方括号改为两组 Apple Inset Grouped 卡片；修复 `Heap 1%` 进度条高对比度底轨与最小胶囊宽度；640×480 Dock 全量升级 `n=4` 超椭圆图标（白底八瓣 Photos 花瓣、精准齿轮 Settings、竖分隔线与 `4px` 留白圆点）。
  - `kernel-aarch64/src/apps_ui.rs` 彻底修复 Desktop 标题栏与侧边栏圆角溢出缺陷，并统一升级 Desktop / iPadOS Tablet（无双框终端、无边框圆角分屏与居中 `•••` 胶囊）与 iOS Phone（中空拉丝钛金属边框+物理侧键、纯黑无边灵动岛、4 图标 SpringBoard 行与毛玻璃 Dock）。
- **集成自检与 CI 覆盖（[kernel/src/main.rs](../kernel/src/main.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：新增 **`[wmos] h17_v67 selftest ok ui_apple=ok plugin_apple=ok desktop_apple=ok`** 与 Kiosk 首帧提交同步标记 **`[wmos] kiosk rendered`**，同步纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]` 断言；全栈版本升至 **`67.0.0` / `26M6700`**。

### 5.70 Golden Master 日常应用全面翻新、全局苹果快捷键与五屏微瑕清零（`v68.0.0`）

- **全套未翻新日常应用 TrueType、浅色模式、悬停与安全修复（[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[kernel/src/gfx/chat.rs](../kernel/src/gfx/chat.rs)、[kernel/src/gfx/calendar.rs](../kernel/src/gfx/calendar.rs)、[kernel/src/gfx/image_editor.rs](../kernel/src/gfx/image_editor.rs)）**：
  - `browser.rs` 全线接入 `ttf::draw_str`（`26px` New Tab 徽标、分级 `H1=20px`/`H2=16px`/`H3=14px`/正文 `13px` 排版与不穿透 CJK 的链接下划线）、矢量导航/锁徽章（不安全 `HTTP` 改为醒目琥珀色）、`pal.accent` 主题一致化、悬浮苹果滚动条、`PageUp`/`PageDown`、`update_hover`/`clear_hover` 与 `is_text_cursor_at()`。
  - `chat.rs` 修复输入框多字节中文按字节切片的 **UTF-8 边界 Panic 隐患**（`safe_utf8_tail_slice`）；升级 TrueType 气泡、矢量侧栏图标、`20px` 字母头像、静谧元信息+矢量 E2EE 锁、空输入置灰 `Send`、`draw_apple_scrollbar()` 及 `daily_apps_v68_selftest()`（输出 `[wmos] daily_apps_v68 selftest ok utf8_safe=ok calendar_light=ok apps_hover=ok`）。
  - `calendar.rs` 修复浅色模式提醒输入框“黑底黑字”不可读缺陷；升级苹果红圆今日徽章、选中焦环、邻月淡灰日期、空心圆环+矢量勾提醒、`reminder_scroll` 滚动+悬浮滚动条与 `22px` TrueType 专注计时器。
  - `image_editor.rs` 新增 `render_themed()` 全面支持浅/深/海蓝/琥珀主题，升级圆形双环调色点、棋盘格与投影画布框架、毛玻璃文件选择器、工具悬停 `draw_apple_tooltip()` 与 CJK 安全状态栏。
- **输入面、图标、Kiosk 与影音播放器细节清零（[kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs)、[kernel/src/gfx/kiosk.rs](../kernel/src/gfx/kiosk.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)、[kernel/src/gfx/vkb.rs](../kernel/src/gfx/vkb.rs)、[kernel/src/gfx/oobe.rs](../kernel/src/gfx/oobe.rs)）**：
  - `icons.rs` 移除日历图标造成 `▪DEC▪` 白点瑕疵的双装订针矩形、升级 `draw_ios_files_icon()` 为苹果 iOS 珠光蓝文件夹超椭圆，并收紧 `Terminal`/`Monitor` 外框对齐全套图标体量。
  - `kiosk.rs` 修正 `1 Peer`/`1 snap`/`1 log` 单复数与悬挂 `+` 换行，右卡补齐 2×2 能力矩阵（Zero-Trust / VT-x MicroVM / Atomic OTA / Multi-Arch）与硬件规格条彻底消除 320px 留白，蓝线内缩并加深毛玻璃遮罩均衡对比度。
  - `player.rs` 为左侧筛选激活胶囊增加 `pal.accent` 高亮与 `12px` 底部留白、补齐全控件 `update_hover`/`clear_hover`；`vkb.rs` 修复浅色模式键帽黑底阴影与暗色翻页键，升级 TrueType 键帽与矢量 Shift/Backspace/Return/Hide，新增 `input_oobe_v68_selftest()`（输出 `[wmos] input_oobe_v68 selftest ok vkb_hover=ok oobe_i18n=ok`）；`oobe.rs` 升级 22px TrueType 标题、中英双语全量本地化与毛玻璃向导卡片。
- **全局苹果快捷键、iPadOS/iOS 布局精修、全桌面悬停/`IBeam` 光标与 HomeKit IoT 重构（[kernel/src/drivers/keyboard.rs](../kernel/src/drivers/keyboard.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)、[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `keyboard.rs` 新增 `KeyEvent::{CtrlTab, PageUp, PageDown}` 与右 Ctrl/Alt（PS/2 `0xE0` + USB HID）及 `keyboard_v68_selftest()`（输出 `[wmos] keyboard_v68 selftest ok ctrl_tab=ok paging=ok shortcuts=ok`）；`desktop.rs` 全局贯通 `Ctrl+W`/`Ctrl+M`/`Ctrl+H`/`Ctrl+N`/`Ctrl+Tab` 与 `PageUp`/`PageDown`（含 `shell.rs` 终端翻页）。
  - `plugin.rs` 为 macOS 菜单栏 `中`/`EN` 加圆角输入源框；iPadOS 状态栏以矢量键盘图标取代 `KB`、台前调度下移 `+8px` 并抬高 Dock 留出 `12px+` 底部手势间距；iOS 首屏过滤 4 款 Dock 应用呈对称 3×3 无重复网格（零孤立第 4 行）、`文件` 切至 `draw_ios_files_icon()`、全标签加柔阴影，并统一顶栏与状态卡 `96%` 电量及实时曲目信息。
  - `desktop.rs` 将 iPadOS Toast 移至顶中横幅彻底避让右侧分屏影音栏、为 macOS 窗体加 `>=12px` 屏边留白、升级 Terminal 圆角内边距与 `draw_apple_scrollbar()`、实现 `2..=12` 全应用悬停与移出自动清理（消除残留高亮）、全局接入 `CursorStyle::IBeam`、壳感知 TrueType 拼音浮窗及 `desktop_v68_gm_selftest()`（输出 `[wmos] desktop_v68_gm selftest ok ipad_toast=ok shortcuts=ok ibeam=ok ime_pos=ok`）；`apps.rs` 将 `IotApp` 重构为 Apple HomeKit 卡片+`draw_apple_toggle()` 拨片，并为 Finder/TextEdit/App Store/IoT 补齐滚动条点击拖拽定位。
- **ARM64 Golden Master 像素清零（[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)）**：
  - 彻底重绘大小写 `'V'`/`'v'` 点阵字形（根治 `View`/`VirtIO`/`AVF`/`VFS` 误读为 `U`）、新增 UTF-8 字符宽度 `text_width()` 消除中点右对齐偏移、更新标题栏右侧胶囊为 `640x480 · v68.0` 并居中窗口标题、加深菜单栏毛玻璃底色（`alpha=180`）、4 枚状态胶囊对齐全宽、内缩 `1px` `Heap 1%` 胶囊条帽，且 Dock 活跃圆点精准仅点亮 Terminal。
- **集成自检与 CI 覆盖（[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：新增 **`[wmos] h18_v68 selftest ok keyboard_v68=ok daily_apps=ok input_oobe=ok desktop_gm=ok`**，同步纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]` 断言；全栈版本升至 **`68.0.0` / `26M6800`**。

### 5.71 苹果对标全套默认内置应用 Pro 套件升级（`v69.0.0`）

- **日历、时钟与提醒事项 Pro（[kernel/src/gfx/calendar.rs](../kernel/src/gfx/calendar.rs)）**：
  - **定时日程与向后兼容持久化**：`ReminderItem` 扩展 `start_min: Option<u16>`、`duration_min: u16`、`category: u8`（`0=Work #0A84FF` / `1=Personal #30D158` / `2=Urgent #FF453A` / `3=Family #BF5AF2`）、`priority: u8`（`0..=3`）与 `recur: u8`（`None`/`Daily`/`Weekly`/`Monthly`）；`/disk/reminders.cfg` 升级为 11 列格式并无损兼容 6 列与 4 列历史记录；新增 `parse_event_input()`（解析 `HH:MM`、`HH:MM-HH:MM`、`!`/`!1..3`）、`add_reminder_ex()`、`update_reminder_by_id()` 与完成时按日/周/月自动滚推下一期日程（含月末天数钳位）。
  - **四视图日历与键盘日期导航**：顶部分段切换 **`Month` / `Week` / `Day` / `Clock`**（`月`/`周`/`日`/`时钟`）与 `<<`/`<`/`Today`/`>`/`>>` 年月跳转；月视图展示多色分类点，周视图（7 列 `08:00–20:00`）与日视图（`08:00–21:00`，点空小时预填 `HH:00 `、点日程内联编辑）均绘制 `rtc::read()` 驱动的苹果红实时当前时间线；输入框未聚焦时支持方向键（`±1d`/`±7d`）与 `T`/`Ctrl+T` 跳转今日（纯整数 `days_from_civil`/`civil_from_days`/`add_days`/`next_recurrence_date`）。
  - **提醒智能列表与完整苹果时钟套件**：新增 `Day`/`Today`/`Sched`/`All`/`Done` 智能列表徽标计数、时间序排序、逾期红色日期标签与点击内联编辑；`Clock` 视图（及宽屏专注卡）集成 **专注计时器**（`25m`/`5m`/`15m`、`-1m`/`+1m`、`SIN_Q16` 4×4 抗锯齿圆环）、**100 Hz PIT 实时秒表**（`MM:SS.cc`、8 圈计次/最快最慢高亮、`CalendarApp::poll_tick()`）与 **5 城世界时钟**（`compute_world_clocks()`：Cupertino/New York/London/Beijing/Tokyo 含 `Today`/`+1d`/`-1d` 与昼夜指示）；新增 `calendar_v69_selftest()`（输出 `[wmos] calendar_v69 selftest ok views=ok timed_events=ok smart_lists=ok clock_suite=ok`）。
- **六大生产力默认应用全面升级（[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - **`CalculatorApp`**：升级至纯整数 `i128` 9 位定点小数（`CALC_SCALE = 1_000_000_000`，零浮点 `fp_mul`/`fp_div`/`fp_sqrt`）、`.` 小数键、千分位逗号、苹果一元 `%`、两段式 `C`→`AC`、连按 `=` 与 `Ctrl+C`/`Ctrl+V`；新增 **`Basic` | `Sci`**（`x^2`/`x^3`/`sqrt`/`1/x`/`|x|`/`n!`/`MC`/`MR`/`M+`/`M-`）**| `Prog`**（`HEX`/`DEC`/`OCT`/`BIN` + 位运算 `AND`/`OR`/`XOR`/`NOT`/`<<`/`>>`）与 16 条可点击回填的 **`Hist`** 历史纸带抽屉。
  - **`NotepadApp`**：新增可折叠 `[Notes]` 侧栏（`home/wmos/Documents/*.md|*.txt` + `+ New`）、编辑态 Markdown 格式条（`B`/`H1`/`H2`/列表/待办/行内代码）、预览态可点击勾选 `MdLineKind::Check`（`- [ ]` ↔ `- [x]`）、回车智能续写列表、**查找与替换（`Ctrl+H`、`Rep`/`All`/`Aa`）** 及未保存 inline 确认横幅（`Save`/`Discard`/`Cancel`）。
  - **`FilesApp`**：保留默认按名称升序（兼容 `desktop_v66_ux_selftest()`），新增可点击列排序（`Name`/`Type`/`Size`）、`Space`/`[Info]` **Quick Look 与简介预览面板**（路径/字节/读写徽章/图片缩略或 6 行文本预览），以及 `Ctrl+C`/`Ctrl+X`（剪切移动）/`Ctrl+V`/`Ctrl+D`（副本）/`Ctrl+N`（新建文件夹即改名）/`F2`（含 `/disk/` 重命名）/`Delete`（移至废纸篓）。
  - **`SettingsApp`**：新增侧栏搜索（`wants_keyboard`/`handle_key`/`insert_text`）、Network 标签内联可编辑 `Hostname`/`DNS IP` 与 `Renew DHCP`（`SettingsAction::{SetHostname, SetDnsIp, RenewDhcp}`）、General 标签实时分类容量条（`Apps`/`Docs`/`Media`/`System`/`Free`）及纵轴滚轮与 `draw_apple_scrollbar()`（`scroll_by`）。
  - **`AppStoreApp` & `IotApp`**：App Store 新增实时搜索栏、6 类筛选胶囊与点击卡片展开的详情/Ed25519 根证书信任页；Home（`IotApp`）新增 HomeKit 场景栏（`Morning`/`Focus`/`Night`/`Away`）、房间过滤（`All`/`Living`/`Office`/`Lab`）、4 枚传感器概览瓦片（`Climate`/`Active`/`Power`/`Network`）、灯光亮度滑块（`0–100%`）、空调温度步进（`16–30°C`）与自动化规则拨片；新增 `productivity_apps_v69_selftest()`（输出 `[wmos] productivity_apps_v69 selftest ok calc=ok notes=ok finder=ok store=ok home=ok`）。
- **媒体、通讯与创意四大默认应用 Pro（[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[kernel/src/gfx/chat.rs](../kernel/src/gfx/chat.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)、[kernel/src/gfx/image_editor.rs](../kernel/src/gfx/image_editor.rs)）**：
  - **`browser.rs`（Safari Pro）**：新增可切换左侧边栏（`Bookmarks` / 120 条带时间 `History` / `Downloads`）、单标签页整数缩放（`zoom_pct` `75%–150%`、`Ctrl+-`/`Ctrl+=`/`Ctrl+0`）、Safari `Aa` 阅读器外观弹层（`Light`/`Sepia`/`Slate`/`Night` + `A-`/`A+`）、`MAX_TABS=6`、标签固定（`pinned` 防 `Ctrl+W` 误关）、关闭标签恢复（`reopen_closed_tab()`）、`CtrlTab` 切标签与页内查找 `Aa` 大小写/清除按钮。
  - **`chat.rs`（Messages Pro）**：新增对话与消息搜索栏（`InputFocus::Search`）、用户置顶会话（`pinned_channels` + `PINNED` 分组 + 顶栏 `Pin`）、点击气泡唤出的 **Apple Tapback 表情反应**（`+1`/`♥`/`HA`/`!`/`?`）、**引用回复（`reply_to`）** 编排条与最新发送消息 `"Delivered"` / `"Read HH:MM"` 送达/已读回执。
  - **`player.rs`（Music & QuickTime Pro）**：新增右侧 `Up Next` 播放队列抽屉（`+Q`/切歌/`Clear`）、专辑与年份展示（`AudioMetadata.album`/`year`）与按真实 TrueType 像素宽裁剪的 `fit_label_ellipsis_ttf()`、4 模式纯整数频谱（`Bars`/`Mirror`/`Peak`/`Vinyl`）、`Mini` 迷你播放器、照片 `i` EXIF 信息浮层、`Fit`/`100%`/`200%` 缩放、幻灯片间隔（`2s`/`3s`/`5s`/`10s`）及收藏红心（`♥`）与第 5 项 `Favorites` 过滤。
  - **`image_editor.rs`（Photos & Preview Markup Pro）**：新增无损原图快照 `original_pixels` + 6 档苹果滤镜（`Orig`/`Vivid`/`Warm`/`Cool`/`Noir`/`Mono`）+ `Compare` 原图对比、比例裁剪预设（`Free`/`16:9`/`4:3`/`1:1`、`constrain_crop_rect()`）+ 3×3 三分线构图网、实时 64 柱 RGB/亮度直方图 `Histogram64`（`Hist`）+ 一键 `Auto` 自动白平衡/对比度增强，以及 Preview 标注工具 `EditTool::Arrow` 与 `EditTool::Text`（`wants_keyboard`/`insert_text` 光栅化入画布并支持撤销）；新增聚合自检 `media_comms_v69_selftest()`（输出 `[wmos] media_comms_v69 selftest ok photo_pro=ok browser_pro=ok chat_pro=ok player_pro=ok`）。
- **活动监视器 Pro、桌面事件活接线与 ARM64 同步精修（[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)）**：
  - `desktop.rs` 将 0 号窗口重构为有状态 **`ActivityMonitorState`**（`MonitorTab::{Cpu, Memory, Disk, Network}` 固定位置四分段标签、48 采样滚动折线图 `cpu_hist`/`mem_hist`/`net_hist`、合并 `crate::user::proc::list()` + `crate::task::list()` 的可排序/可 `/` 搜索实时进程表、支持 Ring-3 `Force Quit` 与 Ring-0 内核任务保护），新增 `monitor_v69_selftest()`（输出 `[wmos] monitor_v69 selftest ok tabs=ok sparkline=ok proc_table=ok`）；共享 `dispatch_settings_action()`，严格基于 `wants_keyboard()` 路由 `monitor`/`paint`/`store`/`settings` 键盘与中文拼音输入（保留 CLI `open calc` 不抢占终端焦点），并在 `handle_tick` 驱动 `monitor.sample_if_due(ticks)` 与 `calendar.poll_tick()`；同步将 iPadOS 通知 Toast 升级为落于 `y=36..64` 空顶栏走廊的 `340×28` 单行液态玻璃胶囊（与分屏播放器工具栏零遮挡）。
  - `kernel-aarch64/src/apps_ui.rs` 同步将 ARM64 `SysMon` 升级为 `CPU · MEM · BUS` 顶栏 + 分组遥测行 + 渐变柱状图，并将 `Files` 升级为 `KIND`/`NAME`/`SIZE` 列头与斑马底纹行。
- **集成自检与 CI 覆盖（[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：新增 **`[wmos] h19_v69 selftest ok calendar=ok productivity=ok media_comms=ok monitor=ok`**，同步纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]` 断言；全栈版本升至 **`69.0.0` / `26M6900`**。

### 5.72 系统默认内置文本编辑器 Pro 与双架构全链路直达（`v70.0.0`）

- **默认内置文本编辑器 Pro 核心（[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs) `NotepadApp`）**：
  - **多标签文档管理（`MAX_EDITOR_TABS = 6`、`NOTEPAD_TAB_BAR_H = 22`）**：新增 `EditorDocTab` 与文档标签栏（显示文件名、未保存圆点、单标签 `×` 关闭与 `+` 新建标签），实现 `has_multiple_tabs()`、`new_tab()`、`close_active_tab()`、`switch_tab()` 与 `Ctrl+T`/`Ctrl+W` 快捷键；打开已开启文件直接聚焦对应标签。
  - **真局部文本选区（鼠标拖拽 + 双击选词 + `Shift+方向键`）**：新增 `sel_anchor: Option<usize>`、`selection_range()`、`hit_test_editor_byte()`、`word_range_at()`、`handle_mouse_drag()` 与 `end_mouse_drag()`；支持鼠标拖拽框选、`<= 40` tick 双击选词（支持连续 ASCII 标识符与中文词段）及 `Shift+Up/Down/Left/Right/Home/End` 扩展选区；`Ctrl+C`/`Ctrl+X`/`Ctrl+V`、`Backspace`/`Delete` 与 `B`/`` ` `` 格式按钮全面支持局部选区操作。
  - **真正的文件选择器（`Ctrl+O`）与另存为（`SaveAs`）**：工具栏升级为 8 枚紧凑按钮（`Notes`/`New`/`Open`/`Save`/`SaveAs`/`MD`/`PDF`/`Find`）；`open_file_picker()` 提供毛玻璃浮层浏览 RAMFS 与 `/disk/` 文本/代码/配置文件（支持实时搜索、滚轮与语言徽章一键开入标签）；`open_save_as()` 提供内联路径输入条支持保存至任意可写路径并刷新标签名。
  - **纯整数语法高亮与专业编辑增强**：新增 `EditorLang`（`Plain`/`Markdown`/`Rust`/`C`/`JavaScript`/`Python`/`Config`/`Html`/`Shell`）与 `classify_syntax_line()` 浅/深双主题配色；新增 `open_goto_line()`（`Ctrl+G` 跳转行）、`Wrap` 自动换行切换、`Ctrl+/` 注释切换、`Dup` 复制当前行及 `A-`/`A+`（`Ctrl+-`/`Ctrl+=`/`Ctrl+0`）3 档字号缩放，底部状态栏展示行列、字数、选区计数、`Wrap`/`LN` 与 `UTF-8 · LF · <Lang>`；新增 `text_editor_v70_selftest()`（输出 `[wmos] text_editor_v70 selftest ok tabs=ok selection=ok syntax=ok save_open=ok goto=ok`）。
- **键盘 `Shift+导航`、Shell `edit`/`nano`/`vi` 顶层命令与桌面拖拽集成（[kernel/src/drivers/keyboard.rs](../kernel/src/drivers/keyboard.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)）**：
  - `keyboard.rs` 新增 `KeyEvent::{ShiftUp, ShiftDown, ShiftLeft, ShiftRight, ShiftHome, ShiftEnd}` 与 `decode_nav_with_shift()`，同步接入 PS/2 `0xE0` 与 USB HID 协议解码。
  - `shell.rs` 新增顶层命令 **`edit` / `nano` / `vi` / `textedit` / `notepad`**（支持 `[file]` 路径解析与创建打开、`--selftest` 及无参直启文本编辑器，输出 `[wmos] editor open path=<path>` / `[wmos] editor open default`），并新增 `is_text_editor_ext()`（优先于媒体识别将 19 类文本/代码/配置扩展名含 `.ts` 路由至文本编辑器）。
  - `plugin.rs` 将 `TAB_LABELS[3]` 统一为 `"TextEdit"`（中文 `"文本编辑器"`）；`desktop.rs` 接入窗口 3 鼠标拖拽选区状态 `dragging_notepad_sel`、多标签感知 `Ctrl+W`（多标签先关当前标签）、`Ctrl+T`/`Ctrl+O`/`Ctrl+G` 与 `Shift+导航` 路由、`File -> New Document` 与右键新建直开新标签，并新增 `editor_v70_desktop_selftest()`（输出 `[wmos] editor_v70_desktop selftest ok shift_keys=ok shell_edit=ok drag_sel=ok`）。
- **原生 ARM64 零分配内置文本编辑器（[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)、[kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)）**：
  - `apps_ui.rs` 新增 5 号内置应用 `ArmActiveApp::TextEditor`（`"Editor"`、`draw_icon_editor` 超椭圆图标与 `draw_editor_pane` Liquid Glass 编辑器，覆盖 Desktop/Tablet/Phone 三形态与侧栏/Dock），基于 `.bss` 静态 `ArmEditorState`（4 KiB 零堆分配缓冲 + 自旋锁）提供 `editor_open_bytes`/`editor_set_text`/`editor_append_line`/`editor_snapshot`/`editor_mark_saved`，带行号槽、纯整数语法着色与状态栏。
  - `kernel-aarch64/src/main.rs` 新增 ARM64 Shell 命令 **`edit` / `nano` / `editor`**（支持 `edit`、`edit <path>`、`edit write <path> <text>` 实时读写 VFS 并渲染至 VirtIO-GPU）与 `ui editor` 视图切换，开机执行 `editor_vfs_roundtrip_selftest()` 输出 **`[wmos-arm64] editor_v70 selftest ok vfs_edit=ok render=ok`**。
- **集成自检与 CI 覆盖（[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：新增 **`[wmos] h20_v70 selftest ok text_editor=ok desktop_editor=ok`** 及 ARM64 `editor_v70` 标记，全线纳入 UEFI Boot #1、Boot #2 冷重启、Stage `[6e/6]` 与 ARM64 校验；全栈版本升至 **`70.0.0` / `26M7000`**。

### 5.73 Apple 级纯整数解析 SDF 图标与双架构微图标像素精修（`v71.0.0`）

- **纯整数解析 SDF 图形原语引擎（[kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs)）**：
  - 新增 `isqrt_u64()`，将全系统 `draw_line_aa()` 从 2×2（5 级灰度）升级为 256 级解析 SDF（`±0.75px` Q4 平滑坡度），保持原有签名零破坏，同步保留 `squircle_corner_cov_4x4`（`visual_v61`）与 `draw_glass_panel`（`glass_cache_selftest`）不变量。
  - 新增 11 项纯整数解析 SDF 原语：`draw_capsule_seg_aa()`、`draw_capsule_seg_grad_aa()`、`draw_arc_aa()`（支持 `large_arc` 与圆角端点）、`fill_ellipse_aa()`、`draw_circle_shaded_aa()`（偏心左上立体高光球）、`fill_triangle_aa()`、`fill_rounded_triangle_aa()`、`fill_quad_aa()`、`draw_quad_bezier_aa()`（12 段单遍最小距离 SDF 零重叠加深）、`draw_squircle_shadow_aa()` 与 **`fill_squircle_apple_base()`**（4 层接地投影 + 垂直渐变 + 顶部 45% 玻璃圆穹高光 + 方向性弧形 1px 内镜面高光环与底边暗倒角）；新增 `fb_sdf_v71_selftest()`（输出 `[wmos] fb_sdf_v71 selftest ok isqrt=ok capsule=ok arc_tri=ok squircle_apple=ok`）。
- **全套 `x86_64` 13 款应用图标、桌面/套件图标与 14 项系统微图标重绘（[kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs)）**：
  - **`draw_squircle_base()`** 全线切至 `fill_squircle_apple_base()`（深色底自适应 `rim_alpha=68` 在深色 Dock 玻璃上边界清晰）。
  - **13 款系统应用图标全面对标 macOS Sequoia / iOS 18**：`0` 监视器（亮环暗绿玻璃 + 单遍发光无缝顶角 ECG 波形）、`1` 终端（3–4px 拉丝铝外框 + 内凹黑曜石屏 + SDF `>_`）、`2` 访达（Hermite S 型鼻梁+软投影+圆润竖眼+二次贝塞尔微笑）与 iOS `文件`（折角纸张露头 + 柔弧标签肩 + 亮顶唇）、`3` 文本编辑器（金琥珀顶带阴影缝 + 多段 SDF 立体铅笔与纸面投影）、`4` 计算器（暗玻璃屏 + 4×4 立体球形键帽含银/炭/橙分区与宽胶囊 `0` 键）、`5` 画板（肾形象牙调色盘 + 5 枚 3D 高光颜料珠 + 带投影立体画笔）、`6` 应用商店（3 根独立交叠 SDF 圆棒 `'A'` 带交叉阴影与断口）、`7` 设置（暗圆凹槽 + 单遍 12 齿梯形机加工金属齿轮与 3 辐镂空）、`8` 家庭/物联（暖象牙珠光底 + 3 层半透琥珀/金橙叠加屋顶与烟囱）、`9` 浏览器（珠光底 + 切线暗缝 4×4 SSAA 色环 + 3D 蓝球）、`10` 信息（翠绿渐变 + 雕塑感 SDF 白色圆润对话气泡替代旧像素企鹅）、`11` 影音/音乐（珊瑚红粉渐变 + 雕塑感倾斜双八分音符 `♫`）、`12` 日历（红顶带阴影缝 + 加大加粗日期数字，`<30px` 启用 Q4 SDF 矢量数字告别 8×8 位图）。
  - **桌面、访达与套件图标**：`系统磁盘` 升级为 3D 透视拉丝铝 Macintosh HD；`图片壁纸` 升级为 8 瓣半透正片叠底苹果照片花朵；`废纸篓` 升级为 AA 金属丝网锥桶（新增 `draw_icon_trash_state()` 区分空桶与微露白纸的满桶态）；文档升级为 45° AA 折角；8 款 `draw_pkg_icon`（12 刻度世界时钟、240° 仪表盘跑分、多层次磨砂云天气等）全线解析 SDF 化。
  - **14 项系统微图标**：`draw_wmos_emblem` 升级为 14×16 8-bit 抗锯齿苹果徽标、`draw_wifi_icon` 升级为 3 弧圆端 Wi-Fi，新增并导出 `draw_battery_icon_aa`、`draw_signal_bars_aa`、`draw_mini_keyboard_icon_aa`、`draw_play_tri_aa`（光学右偏 `+1px` 居中圆角三角）、`draw_pause_bars_aa`、`draw_next_glyph_aa`、`draw_alias_arrow_aa`、`draw_close_x_aa` 与 `icons_v71_selftest()`（输出 `[wmos] icons_v71 selftest ok apps13=ok desktop=ok micro=ok sizes=ok`）。
- **壳层、桌面与控制中心微图标接入（[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - `plugin.rs` 将 6 项顶栏/状态栏/iOS 音乐小组件微图标全面委托至 `icons::*_aa` 并在 `26px` 菜单栏光学居中 `14×16` 苹果徽标；`desktop.rs` 移除桌面废纸篓违和红点改用 `draw_icon_trash_state()` 满/空拟物态、快捷方式改用 `draw_alias_arrow_aa()`、桌面图标新增椭圆接地投影、iOS 切换器关闭按钮升级为 AA `draw_close_x_aa()`、控制中心 4 瓦片与音量/亮度行升级为 SDF 广播弧/地球/日月/喇叭/太阳微图标，新增 `chrome_icons_v71_selftest()`（输出 `[wmos] chrome_icons_v71 selftest ok micro_chrome=ok trash_state=ok switcher_x=ok`）。
- **原生 ARM64 零堆分配统一苹果图标引擎（[kernel-aarch64/src/icons.rs](../kernel-aarch64/src/icons.rs)、[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)、[kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)）**：
  - 新建零堆分配共享模块 `kernel-aarch64/src/icons.rs` 统一 `ui.rs` 与 `apps_ui.rs` 全部 9 款参数化应用图标（含 24 刻度 Safari 指南针、Hermite S 型鼻梁访达、拉丝铝终端、8 瓣叠底照片、12 齿机加工设置齿轮、立体铅笔编辑器等）与 5 项微图标（12×14 抗锯齿苹果徽标、3 弧 Wi-Fi、电池、信号、芯片），删除 778 行重复图标代码，开机运行 `icons::icons_v71_selftest()` 输出 **`[wmos-arm64] icons_v71 selftest ok squircle=ok dock6=ok micro=ok`**。
- **集成自检与 CI 覆盖（[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：新增 **`[wmos] h21_v71 selftest ok fb_sdf=ok icons=ok chrome_icons=ok`** 与 ARM64 `icons_v71` 标记，纳入 UEFI Boot #1、冷重启 Boot #2、Stage `[6e/6]` 与 ARM64 校验；全栈版本升至 **`71.0.0` / `26M7100`**。

### 5.74 macOS & Linux 全量 POSIX / Bash / Zsh 命令行兼容引擎与双架构统一（`v72.0.0`）

为彻底打通 macOS Sequoia（Darwin/BSD/Zsh）与 Linux（GNU/POSIX/Systemd/iproute2）日常命令行使用习惯，且不令 [kernel/src/shell.rs](../kernel/src/shell.rs) 继续膨胀，`v72.0.0` 在 `x86_64` 新建模块化的 [kernel/src/shell_compat/](../kernel/src/shell_compat/mod.rs) 六文件子系统，并在原生 ARM64 同步落地 [kernel-aarch64/src/shell_compat.rs](../kernel-aarch64/src/shell_compat.rs)（全栈 100% Stable Rust `#![no_std]`、零 `f32`/`f64`）：

- **统一调度骨架（[kernel/src/shell_compat/mod.rs](../kernel/src/shell_compat/mod.rs)）**：
  - 定义 `ShellOut`、`CompatResult`、`ShellContext<'a>`（提供 `resolve_path`、`to_fs_path`、`read_file_bytes`/`read_file_string`（穿透符号链接表与 `/proc`/`/sys`/`/dev`）、`write_file_bytes`/`append_file_bytes`（支持 `/dev/null`）、`load_text_or_stdin`/`load_bytes_or_stdin`、`list_all_paths`）、纯整数 `glob_match`、`format_human_size`、`ALL_COMPAT_COMMANDS`（`192` 条注册命令，与 `shell.rs` `COMMANDS`/`EXTRA_BUILTINS` 合计 **`353`** 条去重注册命令）及 `dispatch()`（`text_utils` → `fs_utils` → `linux_sys` → `macos_cli`，未匹配或保留 WMOS 专有语义时返回 `None` 回落 `TerminalState::execute_legacy_command`）。
- **POSIX / Bash / Zsh 语法解析引擎与 Emacs Readline（[kernel/src/shell_compat/parser.rs](../kernel/src/shell_compat/parser.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - **完整词法/语法树与展开**：单引号 `'...'`、双引号 `"..."`、反斜杠转义、`#` 注释（保留 `qq`/`chat` 的 `#channel` 实参）、花括号展开（`{a,b,c}` / `{1..5}` / `{a..e}`）、波浪线 `~`/`~/...`、参数展开（`$VAR` / `${VAR:-def}` / `${VAR:+alt}` / `${VAR:=def}` / `${#VAR}` / `${VAR#/%}` / `$?` / `$$` / `$0..$9` / `$#` / `$@` / `$*` / `$PWD` / `$OLDPWD`）、纯整数递归下降算术求值 `$((expr))`（完整优先级、三目/位/逻辑/幂运算与除零保护）、限深（`<= 4`）命令替换 `$(cmd)` 与反引号 `` `cmd` ``、跨 RAMFS/`/disk`/`/usb`/`/ext4`/`/proc`/`/sys`/`/dev` 的 VFS 通配符展开（`*`/`?`/`[...]`）。
  - **操作符、重定向与控制流**：`;`、`&&`、`||`、多级管道 `|`、`!` 取反、`>`/`>>`/`2>`/`2>>`/`2>&1`/`1>&2`/`&>`/`&>>`/`<`/`<<<`（支持 `/dev/null` 与 `color::DOT_RED` stderr 分流）、独立及前缀临时环境变量 `VAR=val`、`if/elif/else/fi`、`for ... in ...; do ... done`、`while`/`until`（限 256 步防死循环）、`case ... in ... ;; esac`、`break`/`continue`。
  - **内建命令与脚本执行器**：完整 `test` / `[` / `[[`、`source`/`.`、`sh`/`bash`/`zsh`（`-c`/脚本文件/标准输入/`-n`/`-e`/`-u`/`--version` 及隔离环境变量与目录的子 Shell）、`eval`、`command`、`builtin`、`pushd`/`popd`/`dirs`、`cd -`、`type`、`whereis`、`which`、`printenv`、`set`（`-e`/`-u`/`-o pipefail`）、`umask`、`ulimit`、`alias`/`unalias -a`、`history` + 感叹号历史展开（`!!`/`!n`/`!-n`/`!prefix`）、`exit`/`return`。
  - **Emacs / macOS Readline 与多词 Tab 补全（`shell.rs`）**：新增 `prev_cwd`、`dir_stack`、`last_exit_code`、`kill_ring`、`rsearch_*` 与 `umask_val`（`0o022`）；接入 `Ctrl+K`/`U`/`W`/`Y`/`B`/`F`/`P`/`N`/`D`/`T` 及 `Ctrl+R` 增量反向历史搜索；`autocomplete()` 升级为按光标位置多词补全（首词覆盖 353 条命令 + 别名 + `/disk/bin/*.elf`，后续词覆盖全 VFS 路径与 `~`）。自检 `parser::parser_v72_selftest()` 输出 **`[wmos] parser_v72 selftest ok chains=ok redir=ok expand=ok control=ok script=ok`**。
- **53 项 POSIX 文本、哈希、纯整数数学、JSON 与真实归档工具（[kernel/src/shell_compat/text_utils.rs](../kernel/src/shell_compat/text_utils.rs)）**：
  - **流编辑与正则**：`sed`（`-n`/`-e`/`-i`/GNU&BSD 就地编辑/自定义分隔符/`&` 与 `\1..\9` 回溯引用/行号与正则寻址/`y`/`q`/`=`/`a`/`i`/`c`）、`awk`（`-F`/`-v`/`BEGIN`/`END`/关联数组/`$0..$NF`/`NR`/`FNR`/`NF`/`FS`/`OFS`/`ORS`/循环分支与内建字符串函数）、纯整数正则引擎驱动的 `grep`/`egrep`/`fgrep`（`-i`/`-v`/`-n`/`-c`/`-l`/`-L`/`-r`/`-E`/`-F`/`-o`/`-w`/`-x`/`-q`/`-A`/`-B`/`-C`/`-m`）、`cut`、`tr`、`sort`（含 `-h` 人类可读大小排序）、`uniq`、真实 LCS 动态规划 `diff -u`、`cmp`、`comm`、`paste`、`tee`、`xargs`。
  - **核心文本、二进制与编码校验**：`echo`（`-n`/`-e`/`-E`）、`printf`、`cat`（`-n`/`-b`/`-s`/`-A`/`-E`/`-T`/`-v`，显式读文件严格保留 `[wmos] fs cat <norm> ok` 串口契约）、`head`、`tail`、`wc`、`tac`、`rev`、`nl`、`fold`、`column`、`yes`、`seq`、`shuf`、`strings`、`hexdump -C`、`xxd`（含 `-r` 逆向转字节）、`od`、`base64`（`-d`/`-D`）、纯 Rust RFC 1321 `md5sum`/`md5`、`sha1sum`、`sha256sum`、`sha512sum`、`shasum`（`-a`/`-c`）、POSIX CRC-32 `cksum`、`expr`、`i128` 定点任意精度 `bc`（`scale=`/`ibase`/`obase`/牛顿 `sqrt`/`^`）、`u128` 质因数分解 `factor`。
  - **JSON 与真实压缩归档**：零浮点 `jq` 过滤器引擎、512 字节 POSIX USTAR `tar`（`-c`/`-x`/`-t`/`-v`/`-z`/`-f`/`-C`）、完整 RFC 1952 `gzip`/`gunzip`/`zcat`（含 RFC 1951 Stored + 静态/动态哈夫曼完整 Inflate）、真实 PKZIP `zip`/`unzip`（支持 STORE 与 DEFLATE 解压及 IEEE CRC-32 校验）与 `dd`（支持 `/dev/zero`/`/dev/urandom`/`/dev/null`）。自检 `text_utils::text_utils_v72_selftest()` 输出 **`[wmos] text_utils_v72 selftest ok sed_awk=ok grep_diff=ok hash_b64=ok jq_tar=ok`**。
- **30 项 POSIX / GNU / BSD / macOS 文件系统与路径工具（[kernel/src/shell_compat/fs_utils.rs](../kernel/src/shell_compat/fs_utils.rs)）**：
  - 由单把 `TicketSpinLock` 保护的持久化符号链接表（`resolve_symlink_path` 支持最多 8 跳及防环检测）、扩展属性 `xattr` 存储与 macOS/BSD 文件标志 `chflags`（`hidden`/`uchg` 防删除保护）。
  - 实现 `ls`/`ll`/`la`/`dir`（全套 `-l`/`-a`/`-A`/`-h`/`-R`/`-1`/`-r`/`-S`/`-t`/`-d`/`-F`/`-G`/`-O` 与符号链接箭头显示）、`find`（`-name`/`-iname`/`-path`/`-type`/`-maxdepth`/`-mindepth`/`-size`/`-empty`/`-not`/`-a`/`-o`/`-delete`）、`du`、`df`、`stat`（GNU `-c` 与 macOS `-f`）、真实魔数探测器 `file`（ELF/PNG/JPEG/GIF/WebP/WAV/BMP/PDF/MP4/MP3/ZIP/GZIP/TAR/SQLite/WASM/`.wapp`/PE/Shebang/JSON/源码等）、`basename`、`dirname`、`realpath`、`readlink`、`ln -s`、`mktemp`、`tree`、`cp -r`、`mv`、`rm -rf`（`-f` 缺路径返回 0）、`mkdir -p`、`rmdir -p`、`touch`、符号+八进制 `chmod`（保留 `[wmos] chmod ok`）、POSIX `user[:group]` + 历史 3 参 `chown`（保留 `[wmos] chown ok`）、`mount`/`umount`/`sync`/`xattr`/`chflags`/`ditto`。自检 `fs_utils::fs_utils_v72_selftest()` 输出 **`[wmos] fs_utils_v72 selftest ok ls_find=ok du_stat_file=ok ln_xattr=ok chmod_cp=ok`**。
- **Linux 系统、Systemd 守护进程监督器、网络与多发行版包管理（[kernel/src/shell_compat/linux_sys.rs](../kernel/src/shell_compat/linux_sys.rs)）**：
  - 建立全局 `SERVICES` 单例（基于 `task::launchd::ServiceSupervisor` 管理 9 个 WMOS 守护进程，暴露 `service_list_rows()` 与 `service_control()` 供 `systemctl`/`service` 与 macOS `launchctl` 共享），并将 `wmos-httpd.service` 与 `net::httpd::set_enabled` 联动。
  - 实现 `uname` 组合参数、`nproc`、`arch`、`getconf`、`dmesg`（读取 `arch::serial::tail_string`）、`lsb_release`、`hostnamectl`、`timedatectl`、纯整数 Hinnant 公历 `date +FORMAT`/`-d @epoch`、Sakamoto 公历 `cal`、`sleep`（安全限幅 3000ms）、`time`/`timeout`/`watch`、`free`、`vmstat`、`lsblk`/`blkid`/`fdisk -l`、`lsmod`、Linux+macOS 双键空间 `sysctl`、`id`/`who`/`w`/`users`/`groups`/`logname`、`ps aux`/`-ef`、`pgrep`/`pkill`/`killall`/`kill -l`、`top`/`htop`、`systemctl`/`service`/`journalctl`、`ip`（`addr`/`link`/`route`/`neigh`）、`ss`/`netstat`/`route`/`arp`、`dig`/`host`/`traceroute`/`tracepath`、`wget`/`nc`/`netcat`、`nmcli`/`iwconfig`，以及 `pacman`/`dnf`/`yum`/`apk` 与 CI 安全扩展的 `apt`/`dpkg`。自检 `linux_sys::linux_sys_v72_selftest()` 输出 **`[wmos] linux_sys_v72 selftest ok sys_date_cal=ok proc_systemd=ok net_ip_ss=ok pkg_cli=ok`**。
- **macOS Sequoia / Darwin 完整原生 CLI（[kernel/src/shell_compat/macos_cli.rs](../kernel/src/shell_compat/macos_cli.rs)）**：
  - 实时接入内核硬件、内存、电源、网络、音频、Spotlight 与安全子系统：实现 `sw_vers`、`system_profiler`（8 项 `SP*DataType`）、`ioreg`、`vm_stat`、`lsof`、`launchctl`（共享 `ServiceSupervisor`）、持久化 plist 域存储 `defaults`（保留 `theme`/`ui`/`wallpaper` 快捷操作）、`diskutil`、`scutil`、`networksetup`、`dscacheutil`、`pmset`、`mdfind`（严格保留 `[wmos] mdfind ok docs=`）、`mdls`、`tmutil`、`say`（接入 `drivers::tts` + `drivers::audio`）、`softwareupdate`、`csrutil`、`spctl`、`plutil`、`xcode-select`、`caffeinate`、`screencapture`、`pbcopy`/`pbpaste`，并无损扩展 `open -a/-e/-t/-R`、`osascript`（保留未加引号 `display notification`）、`brew` 与 `hdiutil`。自检 `macos_cli::macos_cli_v72_selftest()` 输出 **`[wmos] macos_cli_v72 selftest ok profiler_sw=ok disk_net_pm=ok defaults_plist=ok vm_lsof_tm=ok`**。
- **原生 ARM64 Mac + Linux POSIX 命令行统一（[kernel-aarch64/src/vfs.rs](../kernel-aarch64/src/vfs.rs)、[kernel-aarch64/src/shell_compat.rs](../kernel-aarch64/src/shell_compat.rs)、[kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)）**：
  - `vfs.rs` 补齐 `VfsStat`/`stat`/`append`/`mkdir_p`/`rename`/`copy_file`/`copy_recursive`/`remove_recursive`/`usage_bytes`/`resolve_path`；新建 5,011 行 `shell_compat.rs` 提供递归下降 AST 解析器（限深 16 保护 64 KiB EL1 栈）、引号/变量/`$((expr))`/管道/重定向/`if`/`for`/`test`/`[`/`[[` 与 60+ 项真实 Linux+macOS 命令（含纯 Rust MD5/SHA256、`sw_vers`/`sysctl`/`vm_stat`/`diskutil`/`ip`/`ifconfig`/`ps`/`free`/`grep`/`sed`/`awk` 级工具），保留全部 38 项 `[wmos-arm64]` 硬件命令与串口契约，开机输出 **`[wmos-arm64] shell_compat_v72 selftest ok parser=ok linux_cmds=ok macos_cmds=ok`**。
- **集成自检与 CI 覆盖（[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：在 `main.rs` 新增 Limine **`STACK_SIZE_REQUEST`（`256 KiB` 内核栈）** 为嵌套 Shell 脚本文法树与存储热路径自检提供 4× 栈裕量，新增 **`[wmos] h22_v72 selftest ok parser=ok text_utils=ok fs_utils=ok linux_sys=ok macos_cli=ok`**（串联全部 5 项 `x86_64` 子自检）与 ARM64 `shell_compat_v72` 标记，全线纳入 UEFI Boot #1、冷重启 Boot #2、Stage `[6e/6]` 与 ARM64 校验；全栈版本升至 **`72.0.0` / `26M7200`**。

### 5.75 Apple 发布级图标、高精壁纸母版与双架构交互体验精修（`v73.0.0`）

基于对 `v72.0.0` 五屏实机截图的 4× 像素级视觉体检，全面精修双架构壁纸资产、全套图标/微图标、液态玻璃层次与日常微交互体验（100% Stable Rust `#![no_std]`、零浮点、0 警告）：

- **全新 Apple 发布级 Studio 壁纸母版与保护性暗角管线（[kernel/assets/](../kernel/assets/)、[kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs)）**：
  - 全面重制 4 项纯 Baseline `SOF0` `4:4:4` JPEG 母版：`sequoia_4k.jpg`（`3840×2160`，暮光雪山红杉高精摄影，全局均值亮度由 `30.3` 提至 `67.7`、零噪点星空、对称平静湖面倒影衬托 Dock）、`ios18_silk.jpg`（`1920×1200`，3D 液态玻璃流光丝绸雕塑，iOS 18 竖屏引导默认自动启用）、`arm64_sequoia_640x480.jpg`（`640×480`，均值亮度 `79.5`）与新增 `arm64_silk_640x480.jpg`（`640×480`）。
  - `wallpaper.rs` 新增 `draw_protective_scrim()`（二次方衰减暮光靛蓝保护暗角）、无锁解码 `TicketSpinLock` 缓存的 `draw_album_art_thumb()`（`64×64` 圆角 `Sequoia Nocturne` 专辑封面缩略图）、4 色停靠点 + 3 光晕 + 4×4 Bayer 抖动的 Sequoia Mesh Aurora `"gradient"` 预设及独立 `"4k"` 裁切与 `"4K"` 徽标缩略图；同步精修 [kiosk.rs](../kernel/src/gfx/kiosk.rs)（统一暗度薄纱与无杂线 Bento 卡片、精炼商用看板标语）与 [player.rs](../kernel/src/gfx/player.rs)（去除侧栏重复红心、统一 `库|相册|待播|迷你` 苹果分段控件、标准 `"…"` 省略号与 `3px` 细滑块）。自检 `wallpaper_kiosk_v73_selftest()` 输出 **`[wmos] wallpaper_kiosk_v73 selftest ok scrim=ok album_art=ok kiosk_clean=ok player_ui=ok`**。
- **Bayer 防色带渐变、焦点光环、48 槽图标精灵缓存与全套图标 4× 像素精修（[kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs)、[kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs)）**：
  - `fb.rs` 将 `fill_gradient_rows()` 升级为 Q16 4×4 Bayer 有序抖动（消除 8-bit 水平色带），实现 3 层柔和半透明焦点光环 `draw_focus_ring_aa()`，强化暗色图标顶部 `1px` 镜面亮环与浅色瓷砖珠光微边阴影。
  - `icons.rs` 新增 48 槽锁外双背景预乘 Alpha **图标精灵缓存**（`MAX_ICON_CACHE_SLOTS = 48`，日历键绑定 RTC 月/日与 TTF 可用状态，保持 `lockstats viol=0`）；全面精修 13 款应用图标与全部套件图标（单遍统一 `24%` 超椭圆圆角的 `Calendar`/`Notes`、亮金属亮环 `Calculator`、细钛金框 `Terminal`、右瓷面蓝灰投影 `Finder`、高对比暖橙 `Home`、3D 分层天蓝渐变 `iOS Files`、各向异性拉丝金属 `Settings`、紧凑 `10×10` 半透明桌面快捷角标 `draw_alias_arrow_aa`），新增扩展名感知文件类型 SDF 图标 `draw_finder_item_icon_for_name()`（Code/Audio-Video/Archive/Config/Markdown）与 5 项 SF 微图标（`draw_moon_icon_aa`、`draw_nightshift_icon_aa`、`draw_check_icon_aa`、`draw_math_icon_aa`、`draw_lock_icon_aa`）。自检 `icons_v73_selftest()` 输出 **`[wmos] icons_v73 selftest ok cache=ok sf_micro=ok file_types=ok focus_ring=ok`**。
- **连续抛物线 macOS Dock 放大/按压/弹跳、统一运行圆点与多形态壳层精修（[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)、[kernel/src/gfx/ui.rs](../kernel/src/gfx/ui.rs)）**：
  - `plugin.rs` 新增原子反馈状态 `set_dock_feedback()` 与 `set_tray_indicators()`；macOS Dock 升级为基于像素距离的连续抛物线放大波与动态胶囊宽扩张、按压微缩与 6 帧启动弹跳；macOS/iPadOS Dock 运行指示灯统一为纯粹 4px 柔和磨砂白圆点（去除活跃态横向光晕）并修复分隔线左右对称间距；顶栏支持半粗体活跃应用名、柔化底边线、可点击 Wi-Fi/专注月亮/夜览微图标；iPadOS `work_area` 顶边距升至 `IPADOS_STATUS_H + 38` 彻底隔离接力胶囊与分屏 `•••` 手柄碰撞并柔化 `分屏` 磨砂胶囊；iOS 18 灵动岛新增 `1px` 暗岩灰外高光环、音乐小组件接入真实专辑封面、3×3 标签衬底暗角与竖屏节奏重平衡；`ui.rs` 强化活跃/非活跃窗口 3 层投影与顶缘高光反差、精修交通灯球面微边。自检 `plugin_dock_v73_selftest()` 输出 **`[wmos] plugin_dock_v73 selftest ok dock_mag=ok feedback=ok ios_chrome=ok win_depth=ok`**。
- **桌面橡皮筋多选/拖拽虚影、双栏 Spotlight 实时计算器、控制中心 Pro 与「关于本机」弹窗（[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)）**：
  - `desktop.rs` 新增空白桌面橡皮筋多选框（`marquee_drag` + `selected_icons`）、桌面图标悬停胶囊与拖拽半透明虚影/废纸篓红晕高亮、11px 完整防裁切 TrueType 阴影桌面标签、桌面右键 `New Folder`/`Clean Up Icons`/`About This WMOS`；Spotlight 升级 `520×286` 双栏液态玻璃布局（内置纯整数递归计算器 `eval_spotlight_math` 支持四则/括号/`0x` 十六进制、模糊子序列排序、18px 微图标+壁纸色块与右侧 Quick-Look 预览）；控制中心新增真屏幕暖光 **Night Shift**、真实拦截弹窗的 **Focus / Do Not Disturb**、6 色块内联壁纸速切条，控制中心/启动台/音量 HUD 全线 TrueType 化；`draw_toast_overlay_ex` 统一将所有 Continuity 浮层中的 ` -> ` 自动渲染为 Unicode `→` 并配居中 AA `×`；苹果菜单新增居中 `340×310` 液态玻璃 **「关于本机 (About This WMOS)」** 弹窗。自检 `desktop_ux_v73_selftest()` 输出 **`[wmos] desktop_ux_v73 selftest ok spotlight_math=ok night_dnd=ok marquee=ok about_modal=ok`**。
  - `apps.rs` 将系统设置显示页升级为 `16:10` Hero 预览卡 + `48px` 高清圆角壁纸画廊（选中蓝环+对勾徽标+TrueType 标签）+ Night Shift / Focus 开关，并在 Settings/Finder/Calculator/TextEdit/App Store 全面补齐焦点光环与按键微交互。自检 `apps_v73_selftest()` 输出 **`[wmos] apps_v73 selftest ok gallery=ok display_toggles=ok focus_ux=ok`**。
- **原生 ARM64 苹果硅片级视觉与交互全面对标（[kernel-aarch64/src/icons.rs](../kernel-aarch64/src/icons.rs)、[kernel-aarch64/src/font_aa.rs](../kernel-aarch64/src/font_aa.rs)、[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)、[kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)）**：
  - 新增零分配、纯整数 **256 级抗锯齿无衬线比例字库 [font_aa.rs](../kernel-aarch64/src/font_aa.rs)**（Regular + Bold 双字重 `14px` 字形图集与精确 `text_width`），彻底替代 `8×8` 像素块位图字体并接入全屏菜单栏、窗口标题、遥测卡片与状态胶囊；`icons.rs` 扩宽 SDF AA 至 `1.5px`（`[-12..+12]`）、对齐 `24%` 超椭圆圆角与二次方径向穹顶高光、重修 Safari/Finder/Terminal/Settings/Activity/Files 与 `14×16` 苹果徽标并新增纯整数矢量时钟数字 `draw_vector_digits_aa()`；`ui.rs` 落地 `Sequoia`/`Silk`/`Gradient` 三预设多壁纸、4×4 Bayer 去色带、`Dark`/`Light`/`Vibrant` 三套曲角高光液态玻璃主题、256 级真平滑字体 `draw_text_aa()` 与磨砂白圆点 Dock 指示；`apps_ui.rs` 消除重复 `FONT_8X8` 并修复文本编辑器与访达 `r=9` 圆角溢色、补齐侧栏微图标与实时命令日志；`main.rs` 扩展 `ui <form> [app]`、`wallpaper`、`theme`、`edit append` 及串口退格回显/方向键历史/清屏，开机输出 **`[wmos-arm64] glass_v73 selftest ok wallpaper=ok glass_themes=ok icons_aa=ok clip=ok`**。
- **集成自检与 CI 覆盖（[kernel/src/main.rs](../kernel/src/main.rs)、[kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：将内核堆分配器由 first-fit 升级为 **best-fit 地址有序合并分配器**并将堆配额由 33% 提至 **45%**（上限仍为 `MAX_PAGES = 32768` / `128 MiB`），彻底避免图标/毛玻璃/壁纸缓存与多 MiB 编解码器并发分配时的碎片 OOM；新增 **`[wmos] h23_v73 selftest ok icons=ok wallpaper_kiosk=ok plugin_dock=ok desktop_ux=ok apps=ok`** 与 ARM64 `glass_v73` 标记，全线纳入 UEFI Boot #1、冷重启 Boot #2、Stage `[6e/6]` 与 ARM64 校验；全栈版本升至 **`73.0.0` / `26M7300`**。

### 5.76 Wave 1 桌面交互、苹果全家桶应用与系统浮层全面补齐（`v74.0.0`）

面向 macOS Sequoia / iPadOS 18 / iOS 18 日常基础功能缺口，通过 5 路并行 Swarm 零冲突补齐窗口管理、系统浮层、富剪贴板与 10 项原生日常应用/实用工具（100% Stable Rust `#![no_std]`、零浮点、0 警告）：

- **Sequoia 7 区窗口平铺、跨窗口拖放、20 槽富剪贴板与交互闭环（[kernel/src/gfx/clipboard.rs](../kernel/src/gfx/clipboard.rs)、[kernel/src/gfx/ui.rs](../kernel/src/gfx/ui.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)）**：
  - `clipboard.rs` 保留 `set`/`get` 向后兼容并升级为 `ClipKind`/`ClipPayload`（`Text` / `Image` / `FilePaths`）+ 20 槽去重保固定历史环（`history_snapshot`、`select_history`、`toggle_pin`、`clear_unpinned`、`clipboard_v74_selftest()`）。
  - `ui.rs` 与 `desktop.rs` 扩展 `SnapZone` 至 7 区磁吸平铺 + `Center`（`compute_tile_rect`）、绿灯悬停/右键液态玻璃平铺弹层（`draw_tile_popover_menu`）、多窗口合并标签条（`draw_tab_strip_themed` / `Ctrl+Alt+N`）、跨窗口 `DragDropManager` 拖放（访达/桌面图标直拖至文本编辑器/画板/终端/邮件附件/废纸篓）、`Ctrl+Shift+V` 剪贴板历史浮窗、`Cmd+Shift+5` 截屏 BMP24 & RLE 录屏闭环（含可点击右下角缩略图 Toast）、4 角可配置热角与屏保、应用上下文动态顶栏菜单与全局 `Undo`/`Redo`、以及基于 `auth::list_users()` 的多用户头像锁屏切换。自检 `desktop_ux_v74_selftest()` 输出 **`[wmos] desktop_ux_v74 selftest ok tiling=ok dnd=ok clip_hist=ok capture_hud=ok hot_corners=ok`**。
- **苹果四大日常内置套件（[kernel/src/gfx/apple_suite.rs](../kernel/src/gfx/apple_suite.rs)）**：
  - 统一 `780×520` 液态玻璃浮动工作区，集成 **邮件（Mail）**（接入 `office_suite` RFC 5322 与 `.mbox` 持久化、三栏收件箱/已发送/草稿/VIP/废纸篓与附件撰写）、**通讯录（Contacts）**（实时搜索、A–Z 头像列表、vCard 3.0 导入导出 `/disk/contacts.vcf`、一键联动邮件/聊天）、**天气（Weather）**（同步 `drivers::location` 定位 + 5 城切换、动态天空渐变、8 小时预报、7 日纯整数多色温差条与 UV/风向/湿度/AQI 2×2 Bento 卡）与 **地图（Maps）**（纯整数裁剪矢量瓦片、水系/公园/高速路网、POI 检索、脉冲蓝点定位与 A→B 路线规划距离/ETA）。自检 `apple_suite_v74_selftest()` 输出 **`[wmos] apple_suite_v74 selftest ok mail=ok contacts=ok weather=ok maps=ok`**。
- **苹果六大媒体与系统实用工具（[kernel/src/gfx/apple_utils.rs](../kernel/src/gfx/apple_utils.rs)）**：
  - 统一 `800×530` 液态玻璃工具工作区，集成 **照片库（Photos）**（分栏相簿、`72×54` 有界缩略图缓存、Lightbox 灯箱 EXIF 与一键送入画板编辑）、**预览 / PDF 阅读器（Preview）**（接入 `productivity` 真 PDF 1.4 编码/解析、多页缩略条、缩放、全文检索高亮、批注/签名与导出打印）、**语音备忘录（Voice Memos）**（16 kHz RIFF/WAVE 录音、64 柱波形与回放裁剪）、**磁盘工具 GUI（Disk Utility）**（分段空间条、S.M.A.R.T. 与真 `fs::fsck` 急救）、**归档工具（Archive Utility）**（真 USTAR `.tar`/`.gz`/`.zip` 解压与打包）及 **时间机器 GUI（Time Machine）**（接入 `fs::snapshot` + `cowfs` 3D 快照时间轴、差分预览与 SHA-256 还原）。自检 `apple_utils_v74_selftest()` 输出 **`[wmos] apple_utils_v74 selftest ok photos=ok pdf_preview=ok voice_memos=ok disk_archive_tm=ok`**。
- **32 枚彩色 Emoji、拼音输入法 Pro 与系统级浮层（[kernel/src/gfx/richtext.rs](../kernel/src/gfx/richtext.rs)、[kernel/src/gfx/ime.rs](../kernel/src/gfx/ime.rs)、[kernel/src/gfx/sys_overlays.rs](../kernel/src/gfx/sys_overlays.rs)）**：
  - `richtext.rs` 扩展 32 枚 16×16 纯整数彩色 SDF Emoji 图集（`EXTENDED_EMOJIS` + `draw_emoji_16x16_aa`）；`ime.rs` 扩展 240+ 多音节词组与整句切分、持久化自学习用户词库 `/disk/ime_user.dict`、小鹤双拼与智能中英文标点配对；`sys_overlays.rs` 实现 Emoji 选择器、打印/另存 PDF 1.4 对话框（接入 `net::ipp`）、局域网 AirDrop 雷达互传（接入 `superdev`/`softbus`）、分应用音量混音器与输出设备切换（接入 `coreaudio` + 纯整数 PCM 提示音合成 `play_ui_chime`）以及 `Cmd+Shift+5` 截屏录屏悬浮栏。自检 `sys_overlays_v74_selftest()` 输出 **`[wmos] sys_overlays_v74 selftest ok emoji32=ok ime_phrase=ok print_pdf=ok airdrop=ok audio_mixer=ok`**。
- **12 枚套件 SDF 图标、访达/设置深度串联与集成校验（[kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)、[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)、[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - `icons.rs` 实现全部 12 枚新套件/浮层苹果 SDF 图标 `draw_suite_icon_aa()`；`apps.rs` 打通访达双击 `.pdf`/`.tar`/`.gz`/`.zip` 及 `AirDrop`/`Print`/`Archive` 胶囊与设置中心热角矩阵/声音混音器/磁盘工具/时间机器/多账户卡片；`plugin.rs` 新增 `active_app_menu_labels()` 动态菜单元数据与托盘状态钩子；自检 `apps_integration_v74_selftest()` 与聚合自检 **`[wmos] h24_v74 selftest ok desktop_ux=ok apple_suite=ok apple_utils=ok sys_overlays=ok apps_integ=ok`** 全线纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]`，全栈版本升至 **`74.0.0` / `26M7400`**。

### 5.77 Wave 2 原生 ARM64 手机/平板/桌面全功能与中文体验追平 `x86_64`（`v75.0.0`）

全面补齐原生 ARM64 内核（[kernel-aarch64/](../kernel-aarch64/)）与 `x86_64` 在中文排版输入、10 款内置应用、多点触控系统浮层、网络浏览/音频混音及动态 HiDPI/功耗遥测上的核心差距（100% Stable Rust `#![no_std]`、零浮点、0 警告）：

- **零分配 689 字抗锯齿中文字库、双语切换、拼音/小鹤双拼 IME 与液态玻璃软键盘（[kernel-aarch64/src/cjk_ime.rs](../kernel-aarch64/src/cjk_ime.rs)）**：内置 `689` 枚 12×12 真实宋体抗锯齿字形（`.rodata` 仅 `18.8 KiB`）、`ArmLocale::{En, Zh}` 无锁双语 `tr()`、接入 `wmos_core::pinyin_ime` 的 146 词组 + 249 音节 + 小鹤双拼 + 自学习用户词频引擎，以及 5 布局液态玻璃触控软键盘（`draw_touch_vkb()`，`cjk_ime_v75_selftest()`）。
- **10 款完整原生 ARM64 苹果液态玻璃应用套件（[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)）**：在桌面/平板分屏/手机三形态下将 `ArmActiveApp` 扩充至 11 态（`Overview` + `Terminal` / `Files` / `SystemMonitor` / `TextEditor` / **`Calculator`** [`i128` 定点+历史纸带] / **`Calendar`** [Sakamoto 月历+提醒+4 城世界时钟] / **`Notes`** [Markdown 清单+VFS 持久化] / **`Settings`** [6 栏实时壁纸/主题/语言/HiDPI/网络/电池] / **`Browser`** [Safari 工具栏+结构化 HTML 渲染] / **`MediaPlayer`** [专辑封面+16 频段频谱]，`apps_v75_selftest()`）。
- **多点触控手势引擎与液态玻璃系统浮层（[kernel-aarch64/src/shell_ux.rs](../kernel-aarch64/src/shell_ux.rs)）**：纯整数实现 9 类触控手势（`Tap`/`LongPress`/`SwipeUpHome`/`SwipeUpSwitcher`/`SwipeDownControlCenter`/`SwipeDownNotifCenter`/`EdgeSwipeBack`/`PinchZoom`/`SplitViewDrag`）、控制中心（Wi-Fi/蓝牙/夜览暖光/专注模式/亮度音量滑块/壁纸与主题速切）、Spotlight 递归纯整数实时计算器与模糊搜索、通知中心及应用切换器（`shell_ux_v75_selftest()`）。
- **原生 ARM64 网络协议栈与 48 kHz 纯整数音频引擎（[kernel-aarch64/src/net_audio.rs](../kernel-aarch64/src/net_audio.rs)）**：基于 `wmos_core::net_proto` + `virtio_net.rs` 实现零 `unsafe` 的 Ethernet/ARP/IPv4/ICMP/UDP/RFC 1035 DNS/TCP/HTTP 1.1 编解码、`ping_ipv4` 与 `http_fetch`（提供实时 `http://wmos.local/` 状态页与非阻塞远端抓取），配套 4 声纯整数 48 kHz PCM 提示音、4 通道软限幅混音器、44 字节 RIFF/WAVE 编码与 16 频段频谱（`net_audio_v75_selftest()`）。
- **动态 DTB 分辨率、Retina HiDPI 缩放、功耗/DVFS 遥测与顶栏电池胶囊（[kernel-aarch64/src/gpu.rs](../kernel-aarch64/src/gpu.rs)、[kernel-aarch64/src/soc.rs](../kernel-aarch64/src/soc.rs)、[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：支持 `640×480 @1x` / `1024×768 @1.5x` / `1280×800 @2x` / `544×960 @2x` 四档模式与纯整数 `scale_px`、`lowpower`/`balanced`/`performance` DVFS 功耗档位、`ui.rs` 中英混排 AA 文本与顶栏苹果电池胶囊（`640px` 保留 `59px` 净距）、终端新增 `lang`/`hidpi`/`power`/`fetch`/`ping`/`spotlight`/`cc`/`gesture`/`vkb`/`calc`/`cal`/`note`/`browse`/`play` 命令，开机输出 **`[wmos-arm64] parity_v75 selftest ok cjk_ime=ok apps10=ok gestures_ux=ok net_audio=ok hidpi_power=ok`** 并纳入 CI Stage `[7/7]` 校验；全栈版本升至 **`75.0.0` / `26M7500`**。

### 5.78 Wave 3 实体机硬件日用攻坚、多屏 HiDPI 与现代 Web/云同步/签名商店（`v76.0.0`）

针对真实物理机日用、外设即插即用与现代云/应用生态核心缺口，通过 4 路并行 Swarm 零冲突落地无线加密配网、多显示器独立缩放、精确触控板、合盖休眠、USB 自动挂载安全弹出、UVC 拍照、多声卡热切换与现代 Web/E2EE 云同步/签名依赖商店（100% Stable Rust `#![no_std]`、零浮点、0 警告）：

- **实体无线驱动硬化与蓝牙配对音频管线（[kernel/src/drivers/wifi_hw.rs](../kernel/src/drivers/wifi_hw.rs)、[kernel/src/drivers/bt.rs](../kernel/src/drivers/bt.rs)）**：
  - `wifi_hw.rs` 实现 IEEE 802.11 Beacon/Probe-Response 管理帧扫描与 WPA2/WPA3-SAE/Wi-Fi 6 解析（`scan_networks`）、基于 PBKDF2-HMAC-SHA256 + SHA-256 CTR + Encrypt-then-MAC（`WMOS-WIFI1:` 零明文）的加密 Wi-Fi 钥匙串持久化与防降级自动重连（`/disk/wifi_profiles.enc`），以及 Intel `iwlwifi` TLV 校验与 Realtek `rtw88` DMA 固件描述符环构造。
  - `bt.rs` 实现 HCI Inquiry/EIR 扫描、SSP 6 位数字比对安全配对码派生、`/disk/bt_bonded.cfg` 绑定与键鼠/耳机自动重连，以及 A2DP SBC 44.1/48 kHz Joint Stereo 码流协商与 MTU 分帧。自检 `wifi_bt_v76_selftest()` 输出 **`[wmos] wifi_bt_v76 selftest ok scan_wpa3=ok profiles_enc=ok bt_ssp_a2dp=ok`**。
- **多显示器独立 Retina HiDPI、精密多指触控板与笔记本合盖 S3/S0ix 电源管理（[kernel/src/drivers/edid.rs](../kernel/src/drivers/edid.rs)、[kernel/src/drivers/i2c_hid.rs](../kernel/src/drivers/i2c_hid.rs)、[kernel/src/drivers/acpi_ec.rs](../kernel/src/drivers/acpi_ec.rs)、[kernel/src/gfx/compositor_v2.rs](../kernel/src/gfx/compositor_v2.rs)）**：
  - `edid.rs` + `compositor_v2.rs` 落地 4 屏 `DisplayTopology`（ExtendedRight/ExtendedLeft/Mirror、独立 100%/150%/200% Retina HiDPI 缩放、虚拟桌面坐标映射与热插拔主屏自动晋升）；`i2c_hid.rs` 新增 Q8 指数衰减双指惯性滚动、防掌心误触、捏合缩放、三指调度中心/桌面切换与四指显示桌面；`acpi_ec.rs` 新增纯整数电池放电功耗与剩余分钟续航估算、合盖 S3/S0ix 休眠唤醒令牌保存恢复及严格单调二次方感知 PWM 背光曲线。自检 `hw_display_power_v76_selftest()` 输出 **`[wmos] hw_display_power_v76 selftest ok multi_disp_hidpi=ok touchpad_gestures=ok s3_backlight=ok`**。
- **xHCI 热插拔自动挂载安全弹出、UVC 摄像头拍照与多声卡路由/麦克风环（[kernel/src/drivers/xhci.rs](../kernel/src/drivers/xhci.rs)、[kernel/src/drivers/uvc_cam.rs](../kernel/src/drivers/uvc_cam.rs)、[kernel/src/drivers/coreaudio.rs](../kernel/src/drivers/coreaudio.rs)）**：
  - `xhci.rs` 实现 `TRB_PORT_STATUS_CHANGE` 监控、FAT32/exFAT/ext4 引导扇区自动识别并挂载 `/Volumes/<Label>`（含重名去重）以及刷脏 + SCSI `0x1B` (`LOEJ=1`) 安全弹出；`uvc_cam.rs` 实现双缓冲 YUY2→XRGB8888 采集、Q8 曝光/色温控制与 Photo Booth BMP24 拍照导出；`coreaudio.rs` 新增 `UsbAudio` 端点与 5 端点平滑交叉淡入热切换及 16/48 kHz 纯整数 `MicCaptureRing` RIFF/WAVE 录音环。自检 `usb_media_hw_v76_selftest()` 输出 **`[wmos] usb_media_hw_v76 selftest ok xhci_automount_eject=ok uvc_capture=ok audio_route_mic=ok`**。
- **Web Engine v7、7 域 E2EE 云账号同步与签名依赖应用商店（[kernel/src/gfx/web_engine.rs](../kernel/src/gfx/web_engine.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[kernel/src/net/cloud.rs](../kernel/src/net/cloud.rs)、[kernel/src/pkg/mod.rs](../kernel/src/pkg/mod.rs)、[kernel/src/main.rs](../kernel/src/main.rs)、[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - `web_engine.rs` + `browser.rs` 补齐 CSS Grid、DOM 冒泡点击事件与跨源隔离持久化 `localStorage`，并新增重度 SPA 自动识别条一键移交离线 VT-x Linux Chrome MicroVM；`cloud.rs` 实现壁纸/备忘录/日历/通讯录/邮件/钥匙串 Passkeys/通用剪贴板 7 域 `WMOS-SYNC2:` 端到端加密信封与 SHA-256 增量差分同步；`pkg/mod.rs` 实现 `SemVer`、Ed25519 仓库索引验签、迭代拓扑依赖解析（环检测）与原子升级回滚状态机。自检 `web_cloud_store_v76_selftest()` 与聚合自检 **`[wmos] h25_v76 selftest ok wifi_bt=ok display_power=ok usb_media=ok web_cloud_store=ok`** 全线纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]`，全栈版本升至 **`76.0.0` / `26M7600`**。

### 5.79 Chrome 级真实网页 2D 排版、开箱内置 MP3/MP4 与系统粗糙图片彻底清零（`v77.0.0`）

- **PNG 完整 8 位 RGBA 透明通道与 Chrome CSS 引擎（[kernel/src/gfx/png.rs](../kernel/src/gfx/png.rs)、[kernel/src/gfx/web_engine.rs](../kernel/src/gfx/web_engine.rs)）**：
  - `png.rs` 新增 `RgbaImage` 与 `decode_png_rgba_to_dims`，支持 PNG ColorType `0`/`2`/`3+tRNS`/`4`/`6` 保留完整 8 位 Alpha 通道并采用 `u64` Alpha 加权盒式滤波下采样，彻底消除透明头像/Logo 黑底方块；公开 `inflate_zlib` 与 `inflate_gzip`。
  - `web_engine.rs` 新增 `BrowserCssEngine`（支持 `<style>` 与外链 `<link rel="stylesheet">` 规则级联、`display: none/flex/grid/inline`、`visibility: hidden`、颜色/边框/圆角/字号/宽高/间距解析）、`decode_html_entities_full` 完整实体解码与 `maybe_decompress_http_body` 自动 GZIP/zlib 解压（新增 `browser_css_v77_selftest()`）。
- **真实 Chrome 网页渲染净化与 2D 排版（[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)）**：
  - 移除网页正文顶部强插的 `TLS 1.3 TOFU` 调试框（改为点击地址栏锁徽章弹出 `TlsSiteInfo` 证书安全浮层）与网页 `<img>` 下方内联 `设为桌面壁纸` 按钮/原始 URL/厚重深色卡片边框（改为右键图片上下文菜单，仅 `file://` 单图模式保留内联壁纸按钮）。
  - 外网 `http://`/`https://` 页面默认采用标准 Google Chrome 纯白画布（`#FFFFFF` 底、`#1F2328` 主文、`#0969DA` 链接，继承页面 `body` CSS 配色），透明 PNG 实时 Alpha 混合；单页远程图片上限升至 `24`（去重缓存 + 跳过 `<4px` 追踪像素）；新增 `NavRow` 水平导航栏、`FormRow` 并排搜索表单、`RichLine` 行内图文流、`CardGrid` 多列响应式新闻网格与 `Table` HTML 表格（新增 `browser_chrome_v77_selftest()` 与 CI 实拍 `chrome-preview.png`）。
- **零磁盘 Live ISO 开箱即用内置 MP3/MP4 音视频与播放器联动（[boot/limine.conf](../boot/limine.conf)、[scripts/build-images.sh](../scripts/build-images.sh)、[kernel/src/main.rs](../kernel/src/main.rs)、[kernel/src/installer.rs](../kernel/src/installer.rs)、[kernel/src/gfx/media.rs](../kernel/src/gfx/media.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)）**：
  - `build-images.sh` 彻底移除全部 `testsrc2`/`smptebars` 测试彩条，基于高清摄影母片合成 Ken Burns 电影 `demo_h264.mp4`（H.264 Baseline + 立体声 MP3 音轨）与 `clip_mjpeg.mp4`（MJPEG + 立体声 MP3 音轨），升级 `music.mp3`（`Sequoia Nocturne`）与 `aurora_chill.mp3`（`Aurora Chill`）为多和弦立体声音乐并同步拷贝入 `iso_root/Media/`。
  - `boot/limine.conf` 与 `main.rs` 注入 6 个零盘 Limine 引导模块（`mp3dec.elf`、`h264dec.elf`、`music.mp3`、`aurora_chill.mp3`、`demo_h264.mp4`、`clip_mjpeg.mp4`）直落 RAMFS `/bin/`、`/home/wmos/Music/` 与 `/home/wmos/Videos/`，`installer.rs` 同步兜底写入独立安装盘；`media.rs` 新增 `scan_library()` 与 MP4 内嵌 MP3 音轨提取解码，`player.rs` 支持开箱自动加载播放与连续音频流（新增 `media_builtin_v77_selftest()` 并在 Stage `[6c/6]` 0 盘 Live ISO 实机解码验收）。
- **全系统粗糙/低清图片清零与母片重制（`kernel/assets/`、[kernel/src/gfx/wallpaper.rs](../kernel/src/gfx/wallpaper.rs)、[kernel/src/gfx/apple_utils.rs](../kernel/src/gfx/apple_utils.rs)、[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/image_editor.rs](../kernel/src/gfx/image_editor.rs)）**：
  - 永久删除 8 位颗粒感 `cupertino_photo.png` 与失真 `ocean_wave.gif`（减少 288 KiB），Lanczos `-q:v 2` 重制 ARM64 双壁纸，停止生成 320×180 `*.bmp` 与 `paint.bmp`，`/home/wmos/Pictures/` 仅保留 6 张 4K/1080p 真实摄影母片并保持旧别名无损解析；新增 `clean_assets_v77_selftest()` 与聚合自检 **`[wmos] h26_v77 selftest ok css_rgba=ok chrome_2d=ok builtin_media=ok clean_assets=ok`**，全栈版本升至 **`77.0.0` / `26M7700`**。

### 5.80 Wave 1 现代浏览器深度兼容（WebP/内联 SVG/GBK/Blink CSS/SPA/离线 Chromium 构建器）与 1080p 流式音视频/FLAC/真机 HDA 声卡矩阵（`v78.0.0`）

- **纯整数 WebP (`VP8L`/`VP8`/`VP8X+ALPH`)、内联 SVG RGBA 光栅化与 9,098 字 GBK/GB18030 转码（[kernel/src/gfx/webp_gbk.rs](../kernel/src/gfx/webp_gbk.rs)、[kernel/src/gfx/svg.rs](../kernel/src/gfx/svg.rs)）**：
  - `webp_gbk.rs` 原生实现 RFC 9649 `VP8L` 无损 WebP（4 类逆变换 + LZ77 2D 平面距离码 + 颜色缓存）与 RFC 6386 `VP8 ` 帧内关键帧有损 WebP（布尔算术解码 + 16×16/4×4 亮度与 8×8 色度预测 + 4×4 IDCT/WHT + `ALPH` 透明平面），以及 `detect_and_decode_html_charset` 自动识别 HTTP 头/BOM/`<meta charset>` 将 GB2312（一级 3,755 + 二级 3,008 字）、GBK 扩展 2,335 字与 GB18030 四字节序列无损转码为 UTF-8（新增 `webp_gbk_v78_selftest()`）。
  - `svg.rs` 扩展 `<ellipse>`、`<polyline>`、椭圆弧 `A/a`、`currentColor`、`rasterize_svg_rgba` 与 `decode_svg_data_uri_rgba`（支持 `%XX` 与 `;base64,` 直出 8 位直通 Alpha `RgbaImage`）。
- **Blink/Servo 级 CSS 引擎、SPA 动态运行时与浏览器 HTML5 媒体/离线 Chromium 镜像构建（[kernel/src/gfx/web_engine.rs](../kernel/src/gfx/web_engine.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[tools/wmos_build_chromium_vm.py](../tools/wmos_build_chromium_vm.py)）**：
  - `web_engine.rs` 新增 3 层 CSS 自定义属性 `--*` / `var(--token, fallback)`、`CssPositionMode`（`Static/Relative/Absolute/Fixed/Sticky`）、`z_index` 层叠排序、`:hover`/`:first-child`/`:last-child`/`:nth-child(An+B)`/`::before`/`::after`、`box-shadow`、`linear-gradient`，以及 `MutationObserverHub`、`compute_viewport_intersections`（`IntersectionObserver`）、`IndexedDbStore`、`SessionStorageStore` 与 RFC 6455 `WebSocket` 握手/掩码帧编解码（新增 `web_spa_css_v78_selftest()`）。
  - `browser.rs` 全面打通远程/内联 `<svg>`、`data:image/svg+xml`、`.webp`、GBK 网页、HTML5 `<video>`/`<audio>` 网页内联交互播放器（`PageBlock::MediaEmbed`）、`position: sticky` 吸顶导航栏与无 VT-x 环境引导回退；配套 `tools/wmos_build_chromium_vm.py` 一键生成离线 Linux Chromium MicroVM 镜像（新增 `browser_v78_selftest()`）。
- **1080p 低内存流式环形缓冲、纯 Rust 无损 FLAC 与零盘 MKV/WebM 容器解码（[kernel/src/gfx/media.rs](../kernel/src/gfx/media.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)）**：
  - 实现 8 槽位循环复用 `1920×1080` `VideoStreamRing`（按可用堆空间自适应预算、零每帧重分配与黑边等比 `blit_stream_frame_letterboxed`），原生实现 RFC 9639 `.flac` 无损音频编解码（`STREAMINFO`/`VORBIS_COMMENT`/`PICTURE`、`Constant`/`Verbatim`/`Fixed 0..4`/`LPC 1..32`、Rice/Rice2 残差与 Mid-Side 立体声解相关）及零盘 EBML `.mkv`/`.webm` VINT 解复用（新增 `media_hd_flac_v78_selftest()`）。
- **12 款实体机 HDA 声卡 EAPD 解静音矩阵、耳机插拔自动切换与 UAC/蓝牙 A2DP SBC 编码（[kernel/src/drivers/audio.rs](../kernel/src/drivers/audio.rs)、[kernel/src/drivers/coreaudio.rs](../kernel/src/drivers/coreaudio.rs)）**：
  - `audio.rs` 内置 Realtek `ALC256/269/285/295/897/1220`、Cirrus `CS8409`、Conexant `CX20751` 及 Intel/AMD HDMI 的 `HDA_CODEC_MATRIX`（自动下发 `D0`、COEF、`EAPD 0x70C02`、Pin 控制、0dB 解静音与 Unsolicited Jack-Sense `0x70881`）；`coreaudio.rs` 实现 3.5mm `Jack Sense` 自动平滑热切、USB Audio Class `192 B/ms` 同步分包与 80 阶 PQMF 8 子带蓝牙 A2DP `0x9C` SBC 帧编码 + AVDTP RTP 封包（新增 `hda_codec_a2dp_v78_selftest()` 与 `h27_v78` 聚合自检）。

### 5.81 Wave 2 真机裸金属硅片显示/射频/ACPI 驱动与原生移动 ARM64 SoC 栈（`v79.0.0`）

- **Intel Gen9/Xe 与 AMD DCN 裸金属显示管线、三缓冲 VSync、硬件光标层与 DP/HDMI 热插拔链路训练（[kernel/src/drivers/virtio_gpu.rs](../kernel/src/drivers/virtio_gpu.rs)、[kernel/src/drivers/edid.rs](../kernel/src/drivers/edid.rs)、[kernel/src/gfx/compositor_v2.rs](../kernel/src/gfx/compositor_v2.rs)）**：
  - `virtio_gpu.rs` 抽象 `GpuDisplayPipeArch`（`IntelGen9XePipeA`、`AmdDcnPipe0`、`VirtioGpuScanout`、`EfifbLinearFallback`）、三缓冲无撕裂 `VsyncFlipRing`（仅在 VBlank 消隐期锁存页面翻转）及 `64×64` ARGB8888 `HwCursorPlane`（支持 Intel `CUR_POS` / AMD `CUR_POSITION` 符号-幅值寄存器编码与负边缘热点裁剪）。
  - `edid.rs` + `compositor_v2.rs` 实现 DisplayPort DPCD (`0x00100..0x00207`) 时钟恢复 `TPS1` + 信道均衡 `TPS2`/`TPS3` 链路训练（支持 RBR/HBR/HBR2/HBR3 带宽自动降档与拔线 `1024×768@60` 安全回退）、CEA-861 扩展块 VIC 模式解析与 `CompositorVsyncPacer` 光标零脏块直通快径（新增 `gpu_vsync_hpd_v79_selftest()`）。
- **物理 Wi-Fi/蓝牙固件合法打包器、4 KiB DMA 环固件上传、802.11ax HE 与 WPA2/WPA3 四次 EAPOL 握手（[tools/wmos_pack_linux_fw.py](../tools/wmos_pack_linux_fw.py)、[kernel/src/drivers/wifi_hw.rs](../kernel/src/drivers/wifi_hw.rs)、[kernel/src/drivers/bt.rs](../kernel/src/drivers/bt.rs)）**：
  - `wmos_pack_linux_fw.py` 校验 `WHENCE` 再分发许可并将 `iwlwifi-*.ucode` TLV、`rtw88`/`rtw89` 与 Intel/Realtek 蓝牙固件打包为 SHA-256 索引 `WMFWBND1` 容器；`wifi_hw.rs` 实现 `WmfwBundleView`、4 KiB 页对齐 `WifiFwDmaRingLoader`、802.11ax Wi-Fi 6 HE 160MHz MCS11（`2402 Mbps`）能力协商及完整 WPA2-PSK / WPA3-SAE 四次 EAPOL-Key 握手（含 RFC 3394 GTK 解包与防篡改 MIC 校验）；`bt.rs` 实现 Intel `0xFC09` `.sfi` / Realtek `0xFC20` / Broadcom `0xFC2E` HCI 补丁流式下发、AVDTP 5 阶信令与 HFP 1.8 `mSBC` 16kHz 宽带语音协商（新增 `wifi_dma_fw_v79_selftest()` 与 `bt_hci_patch_v79_selftest()`）。
- **真机笔记本 DSDT AML 动态控制方法执行器、5 档迟滞风扇温控、`_Qxx` 热键与 S3/S0ix 显存防花屏恢复（[kernel/src/arch/aml.rs](../kernel/src/arch/aml.rs)、[kernel/src/drivers/acpi_ec.rs](../kernel/src/drivers/acpi_ec.rs)）**：
  - `aml.rs` 扩展 `EmbeddedControl (0x03)` `OperationRegion` + 1..64 位非对齐 `Field` 读写、动态 `Package`/`Local0..7`/`Arg0..6`/算术位运算/有界 `If-Else-While`/`Return`，原生动态求值真机 `_BST`（实时 mV/mW/mWh/%/剩余分钟）、`_PSR`、`_TMP`/`_CRT`/`_PSV`、`_LID` 与 `_PTS`/`_WAK`；`acpi_ec.rs` 打通 256 字节 EC-AML 实时桥接、5 档迟滞 PWM 风扇曲线、`_Q10.._Q1B` SCI 物理热键队列及 `S3VramShadowVault`（32 位 RLE + CRC-32 显存快照与唤醒逐位防花屏恢复，新增 `acpi_dsdt_s3_v79_selftest()` 与 `h28_v79` 聚合自检）。
- **原生移动 ARM64 SoC 设备树发现与 MIPI-DSI / 10 点电容触控 / SDHCI+UFS / PMIC / 5G QMI 硬件栈（`kernel-aarch64/src/{dtb,gpu,virtio_blk,soc,main}.rs`）**：
  - `dtb.rs` 探测 Snapdragon (`qcom,sm8550`/`sdm845`)、Dimensity (`mediatek,mt6989`)、RK3588 与树莓派 5 (`brcm,bcm2712`) 移动节点；`gpu.rs` 实现 MIPI-DSI DCS 短/长包帧化（6 位 Hamming ECC + CCITT CRC-16）与 4 向旋转映射；`virtio_blk.rs` 新增 64 位 SDHCI ADMA2 描述符表与 UFS 3.1/4.0 Command/Response UPIU + `UTRD` 环；`soc.rs` 实现 Goodix `GT911`/FocalTech `FT5x06` I2C 10 点多指触控与手势识别、RK806/BQ27441 USB-PD 库仑电量计及 4G/5G QMI PDN 数据承载与 GSM-7/UCS-2 短信编解码（新增 `[wmos-arm64] mobile_soc_v79` 聚合自检）。

### 5.82 Wave 3 第三方应用生态（Linux ABI `io_uring`/Wayland + Win64 PE32+ & Android APK/DEX 容器）、真实互联网协议套件与商业生产高可用基建（`v80.0.0`）

- **Linux ABI 深度扩展：`io_uring`、`inotify`、`memfd_create` 密封共享内存、`AF_UNIX` `SCM_RIGHTS` 与 `AF_NETLINK`（[kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs)、[kernel/src/fs/procfs.rs](../kernel/src/fs/procfs.rs)）**：
  - 实现 `io_uring_setup/enter/register` (`425..427`，64B SQE + 16B CQE 环与 `mmap` 共享物理页帧)、`inotify_init1/add_watch/rm_watch` (`294/254/255` 联动 VFS 全路径变更通知)、`memfd_create (319)` + `F_ADD_SEALS/F_GET_SEALS`、`AF_UNIX` `sendmsg/recvmsg` `SCM_RIGHTS` 跨进程文件描述符传递、`AF_NETLINK` (`NETLINK_ROUTE` `RTM_GETLINK`/`RTM_GETADDR` 支撑 `getifaddrs`)、`eventfd2`/`signalfd4`/`timerfd` 及 `/proc/sys/kernel/io_uring_disabled`、`/proc/net/netlink`（新增 `linux_abi_v80_selftest()`）。
- **跨生态轻量级应用容器：Windows PE32+ (`.exe`) Win32 桥接与 Android `.apk`/`classes.dex` Dalvik 字节码沙箱（[kernel/src/user/pe_apk.rs](../kernel/src/user/pe_apk.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - `pe_apk.rs` 实现 `WinPeContainer`（PE32+ `0x8664` 段映射、`IMAGE_REL_BASED_DIR64` 重定位、`KERNEL32.dll`/`USER32.dll`/`MSVCRT.dll` IAT 桩与有界 x86_64 指令解释器）及 `AndroidApkContainer`（PKZIP + AXML 清单提取 + `classes.dex` Adler-32/ULEB128 校验 + 32 寄存器有界 Dalvik 沙箱 VM），终端开放 `pe-run`（别名 `wine-lite`）与 `apk-run` 命令（新增 `pe_apk_container_v80_selftest()`）。
- **内置默认应用全面接入真实标准互联网协议（[kernel/src/gfx/apple_suite.rs](../kernel/src/gfx/apple_suite.rs)、[kernel/src/gfx/calendar.rs](../kernel/src/gfx/calendar.rs)、[kernel/src/gfx/chat.rs](../kernel/src/gfx/chat.rs)）**：
  - 邮件落地 RFC 5321 ESMTP（`EHLO`/`AUTH PLAIN`/点填充）+ RFC 3501 IMAP4rev1（`{N}\r\n` 字面量重组导入收件箱）；日历落地 RFC 5545 `.ics`（`VEVENT`/`RRULE`/`VALARM` 75 字节折叠）与 RFC 4791 CalDAV `REPORT`/`PUT`/`multistatus` 双向同步；天气落地 Open-Meteo HTTPS JSON 纯整数十分位解析与本地缓存；地图落地 172 项 Q30 墨卡托查表 OSM XYZ 瓦片投影与 16 槽 PNG LRU 缓存；聊天落地多账号 HMAC 会话切换、持久化离线发件队列 `/disk/chat_outbox.q` 与 `ACK`/`SYNC_HIST` 幂等同步（新增 `live_net_apps_v80_selftest()`）。
- **UEFI Secure Boot PE32+ Authenticode 正式签名器、SQLite-WAL 生产高可用云后台与 NTFS 双系统无损缩容 / 200 轮掉电 JBD2 烤机（[tools/wmos_uefi_authenticode.py](../tools/wmos_uefi_authenticode.py)、[scripts/build-images.sh](../scripts/build-images.sh)、[tools/wmos_prod_cloud_ha.py](../tools/wmos_prod_cloud_ha.py)、[deploy/docker-compose.prod.yml](../deploy/docker-compose.prod.yml)、[tools/wmos_ntfs_powerloss_burnin.py](../tools/wmos_ntfs_powerloss_burnin.py)、[kernel/src/installer.rs](../kernel/src/installer.rs)、[kernel/src/fs/fsck.rs](../kernel/src/fs/fsck.rs)）**：
  - `wmos_uefi_authenticode.py` 实现纯标准库 RSA-2048 + X.509v3 DER + PKCS#7 `SignedData` (`SpcIndirectDataContent`) PE32+ Authenticode 签名验签与 `PK/KEK/db.esl` MOK 注册套件，并在 `build-images.sh` 自动对 `BOOTX64.EFI` 签名验签（经 OpenSSL 3.5 与 Windows `WinVerifyTrust` 交叉验证）；`wmos_prod_cloud_ha.py` + `docker-compose.prod.yml` 提供 SQLite-WAL 商店 `206 Range` CDN、`WMDELTA2` 灰度熔断 OTA、`WMOS-SYNC2:` 乐观锁零知识库与 `WMOSDUMP1` 崩溃符号化；`wmos_ntfs_powerloss_burnin.py` + `installer.rs` + `fsck.rs` 实现 NTFS `$Boot`/`$Bitmap` 无损缩容规划、`WMBCDKP1` GPT+BCD 一键原子回滚胶囊与突发掉电 JBD2 日志重放零损坏自检（新增 `ntfs_powerloss_v80_selftest()` 与 `h29_v80` 聚合自检）。

### 5.83 双架构 256 GiB / 32 GiB 超大物理内存伙伴体系、2 GiB 分片页缓存 / 4 GiB Zswap 与免 VT-x 原生现代 Web 引擎（`v81.0.0`）

- **`x86_64` 256 GiB 64 区段动态高位物理内存 + Order 0..9 2 MiB 伙伴分配器 + `4 GiB` 按需扩容内核堆（[kernel/src/mem/pmm.rs](../kernel/src/mem/pmm.rs)、[kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs)、[kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs)）**：
  - `pmm.rs` 保留低 4 GiB Zone 0 静态快速位图（含 `alloc_frame_dma32()` 32 位外设 DMA 保障），并新增 Zones 1..=63（`MAX_PHYS_256G = 256 GiB`、`67,108,864` 物理页帧）：`vmm::init(hhdm_offset)` 自动调用 `pmm::activate_high_zones` 从各活跃高位区自身可用 RAM 经 HHDM 自举切出 128 KiB 位图与 2 MiB `AtomicU16` CoW 引用计数板，支持跨全 256 GiB 的 Order 0..=9（4 KiB..2 MiB）连续伙伴页帧分配（`alloc_huge_2m_frame`）；`vmm.rs` 同步支持 `map_huge_page_2m` / `unmap_huge_page_2m` 2 MiB 大页 PDE 映射与翻译；`heap.rs` 升级为 `MAX_DYNAMIC_HEAP_BYTES = 4 GiB` 按需以 `1 MiB` 步进自动增长内核堆（新增 `mem_256g_v81_selftest()`）。
- **2 GiB 16 分片统一页缓存与 4 GiB 稀疏两级 `ZswapPool` 内存压缩交换引擎（[kernel/src/mem/pagecache.rs](../kernel/src/mem/pagecache.rs)、[kernel/src/mem/swap.rs](../kernel/src/mem/swap.rs)）**：
  - `pagecache.rs` 实现 `ShardedUnifiedPageCache`（16 个独立 `TicketSpinLock` 哈希分片，按 RAM 比例自适应扩展至 `524,288` 页 = `2 GiB`，支持 `4 -> 64` 页自适应顺序预读与高低水位块电梯脏页写回）；`swap.rs` 实现 `SparseSwapTable`（`1,048,576` 页 = `4 GiB` 两级稀疏基数表，空表仅占 ~2.1 KiB）与 `WZR1` 纯整数内存实时压缩前端池 `ZswapPool`（新增 `pagecache_zswap_v81_selftest()`）。
- **原生 ARM64 32 GiB DTB `/memory` 动态页表映射、2 MiB L2 大块 W^X 与多 Arena 动态堆扩容（`kernel-aarch64/src/{mmu_live,mmu,alloc_heap,main}.rs`）**：
  - `mmu_live.rs` 自动解析 1-cell/2-cell 64 位 FDT `/memory` 节点，动态填充 `LIVE_L1[1..=32]` 覆盖最高 **`32 GiB`** 物理 RAM 并结合 `ID_AA64MMFR0_EL1.PARange` 自适应升级 `TCR_EL1.IPS`；`mmu.rs` 新增 `BLOCK_2M_SIZE` L2 2 MiB 大块 W^X 映射与动态页表池扩展；`alloc_heap.rs` 升级为 8-Arena 多区段合并堆与 32 GiB `Arm64HighFramePool`（新增 `[wmos-arm64] mem_scale_v81` 聚合自检）。
- **免 VT-x 原生现代 Web 引擎（Flex/Grid/`calc()` 盒求解器 + `<script>` DOM/Wasm + WebGL-Q16 3D 着色器 + WebRTC SRTP）与随盘内置运行包（[kernel/src/gfx/web_engine.rs](../kernel/src/gfx/web_engine.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[scripts/build-images.sh](../scripts/build-images.sh)）**：
  - `web_engine.rs` 实现 Q16.16 定点 `CssBoxLayoutSolver`（嵌套 Flexbox/Grid/`minmax`/`calc()`）、实时 `<script>` DOM + 内联 `WebAssembly.instantiate` (`crate::wasm`) 运行时 `NativeSpaRuntime`、`<canvas>` `WebGlLiteContext` Q16 矩阵/Z-buffer 3D 着色器光栅化以及 WebRTC（SDP + RFC 8445 STUN + RFC 3711 SRTP + SCTP DataChannel）；`build-images.sh` 随 ISO/IMG 开箱预置 `/system/browser/manifest.json` 与 WebGL+Wasm 演示包（新增 `native_web_v81_selftest()` 与 `h30_v81` 聚合自检）。

### 5.84 裸金属 GPU 3D 命令环 / SPIR-V Q16 着色器 / DMA-BUF 零拷贝、4K60 HEVC/AV1/HDR10 硬解管线、随盘内置无线固件 / OEM BIOS AML 方言与 1080p UVC / IPP 免驱打印（`v82.0.0`）

- **Intel Xe GuC/RCS & AMD RDNA PM4 3D 命令环、Khronos SPIR-V (`0x07230203`) Q16 着色器编译与 DMA-BUF 零拷贝瓦片合成（[kernel/src/drivers/virtio_gpu.rs](../kernel/src/drivers/virtio_gpu.rs)、[kernel/src/gfx/compositor_v2.rs](../kernel/src/gfx/compositor_v2.rs)）**：
  - `virtio_gpu.rs` 实现 4 KiB 对齐 `XeRcsCommandRing`（`MI_BATCH_BUFFER_START`、`3DSTATE_VS`/`PS`、`3DPRIMITIVE`、`PIPE_CONTROL` 64 位围栏回写与 GuC 门铃）和 `AmdRdnaPm4Ring`（`PACKET3_SET_SH_REG`、`DRAW_INDEX_AUTO`、`RELEASE_MEM` EOP 围栏），以及 `DmaBufRegistry` 零拷贝 `sg_table` 表面跨引擎共享；`compositor_v2.rs` 原生实现 `SpirvQ16Module`（验证并把 SPIR-V SSA 位模式降低为 Q16.16 纯整数 IR）与 `Gpu3dTileCompositor` 64×64 瓦片卸载管线（新增 `gpu_3d_spirv_dmabuf_v82_selftest()`）。
- **4K60 VA-API 硬解描述符环与纯整数 HEVC (H.265) / AV1 OBU / 10-bit HDR10 逐扫描线解码（[kernel/src/gfx/codec.rs](../kernel/src/gfx/codec.rs)、[kernel/src/gfx/media.rs](../kernel/src/gfx/media.rs)）**：
  - `codec.rs` 扩展 `VaApiBackendKind`（Intel QuickSync VDBOX `HCP`/`AVP`/`MFD`、AMD VCN 3/4 IB 与 VirtIO-Video 队列封包）；`media.rs` 原生实现 HEVC Annex-B SPS + 35 模式帧内 CTU 解码器、AV1 OBU LEB128 `SequenceHeader` + `OBU_FRAME` 帧内解码器，以及 64 项单调 PQ→ACES/Reinhard→sRGB 查表逐扫描线将 `3840×2160` 4K `P010` HDR10 零全帧重分配降采样输出至 `1920×1080`（新增 `vaapi_4k_hevc_av1_v82_selftest()`）。
- **随盘内置 12 项 `WMFWBND1` 无线固件、802.11 频谱/射频校准与零售品牌笔记本 DSDT `_OSI`/`LPS0` 方言引擎（[scripts/build-images.sh](../scripts/build-images.sh)、[kernel/src/drivers/wifi_hw.rs](../kernel/src/drivers/wifi_hw.rs)、[kernel/src/arch/aml.rs](../kernel/src/arch/aml.rs)）**：
  - `build-images.sh` 构建时自动打包校验 12 项 `WHENCE` 无线与蓝牙微码写入 ISO/IMG `/lib/firmware/wmos-linux-fw.wmfw`；`wifi_hw.rs` 实现开箱固件自动匹配、`CN/US/EU/JP` DFS 雷达信道规制、Q14 射频 IQ/PA 热补偿与 PCIe ASPM L1.1/L1.2 恢复；`aml.rs` 新增 ThinkPad/Dell/HP/ASUS/MacBook `OemAcpiProfile`、`_OSI` 识别、`_REG(3,1)`、`Mutex`/`Acquire`/`Release`、`Mid`/`SizeOf`/`ToInteger` 与 `LPS0` `_DSM` Modern Standby 序列（`oem_aml_osi_v82_selftest()` 通过 RAII 暂存并自动还原全局 `AML_EC_BRIDGE` 以隔离沙箱 DSDT 验证；新增 `silicon_fw_quirks_v82_selftest()`）。
- **USB 3.x 高速等时 1080p30/60 UVC 1.5 摄像头与 RFC 8010/8011 IPP/2.0 (AirPrint/CUPS) 免驱打印（[kernel/src/drivers/uvc_cam.rs](../kernel/src/drivers/uvc_cam.rs)、[kernel/src/net/ipp_cups.rs](../kernel/src/net/ipp_cups.rs)、[kernel/src/gfx/sys_overlays.rs](../kernel/src/gfx/sys_overlays.rs)）**：
  - `uvc_cam.rs` 实现 48 字节 `UvcProbeCommitControl`、`UvcIsocFrameAssembler`（`FID`/`EOF`/`PTS`/`SCR`/`ERR` 防撕裂微帧重组与 1080p MJPEG/YUY2/H.264 解析）及 CT/PU 自动曝光/自动对焦/白平衡控制；`ipp_cups.rs` 实现完整二进制 IPP/2.0 编解码、PDF 1.4 与 `"RaS2"` 300dpi PWG-Raster PackBits 页面生成、mDNS `_ipp._tcp.local` / USB IEEE-1284 发现并直通系统打印对话框（新增 `uvc1080_ipp_print_v82_selftest()` 与 `h31_v82` 聚合自检）。

### 5.85 Linux `glibc`/`musl` `PT_INTERP` + Ring-3 `vDSO` + 二进制 Wayland 合成器、深度 Win64 Wine 多 DLL + Android ART/Binder/SurfaceFlinger、多核无锁 Epoch-RCU/SeqLock/IrqWaitQueue 与双架构 `wmos-core` 24 应用统一及微软 UEFI CA 工具链（`v83.0.0`）

- **Linux `glibc`/`musl` `PT_INTERP` Sysroot 动态链接、W^X Ring-3 `linux-vdso.so.1` 与真实二进制 Wayland `wl_shm`/`xdg_wm_base` 合成器（[kernel/src/user/wayland_sysroot.rs](../kernel/src/user/wayland_sysroot.rs)、[kernel/src/user/elf.rs](../kernel/src/user/elf.rs)）**：
  - `elf.rs` 扩展 `PT_INTERP`（`/lib64/ld-linux-x86-64.so.2`、`/lib/ld-musl-x86_64.so.1`）解析、`R_X86_64_DTPMOD64`/`DTPOFF64`/`TPOFF64` TLS 重定位与 `AT_SYSINFO_EHDR` (`33`) 栈辅助向量；`wayland_sysroot.rs` 内置 `libc.so.6`/`libm.so.6`/`libpthread.so.0`/`libwayland-client.so.0` Sysroot `.so` 合成器、严格 W^X 映射的 4 KiB Ring-3 `linux-vdso.so.1` ELF64 页（`__vdso_clock_gettime`/`__vdso_gettimeofday`/`__vdso_getcpu`）以及真实 32 位小端二进制 Wayland 线协议合成器 `WaylandWireCompositor`（`wl_display`/`wl_registry`/`wl_shm_pool` `SCM_RIGHTS` `memfd` `ARGB8888`/`wl_surface` 双缓冲提交与 `xdg_wm_base`/`xdg_toplevel`；新增 `glibc_vdso_wayland_v83_selftest()`）。
- **深度 Win64 Wine 多 DLL 子系统（`GS` TEB/PEB + NTDLL/注册表/USER32/GDI32 + D3D11/DXGI Q16 3D）与 Android ART `.oat` / `/dev/binder` / `SurfaceFlinger`（[kernel/src/user/pe_apk.rs](../kernel/src/user/pe_apk.rs)）**：
  - `Wine64Subsystem` 构建字节级 64 位 Windows `TEB`（`GS:[0x30]` 自指针、`GS:[0x60]` PEB、`TlsSlots`）与 `PEB`（7-DLL `PEB_LDR_DATA`），实现 `ntdll.dll`、`advapi32.dll` 层级注册表（支持导出 `/etc/wine/system.reg`）、`user32.dll`+`gdi32.dll` 离屏 `ARGB8888` 窗口/文本/位图渲染，以及 `d3d11.dll`+`dxgi.dll` Q16.16 Z-buffer 3D 三角形光栅化与 `Present` 合成；Android 容器升级支持 `OatArchive` (`oat\n088\0` 多类方法表分派)、4 字节对齐 UTF-16LE `BinderParcel`/`BinderIpcBus`（`IServiceManager` `activity`/`window`/`package`/`SurfaceFlinger`）及 4×4 超采样抗锯齿 `AndroidSurfaceCanvas`（新增 `wine64_art_binder_v83_selftest()`）。
- **多核无锁 Epoch-RCU、`SeqLock`、Per-CPU 对象弹匣、无锁 RCU VFS Dentry 缓存与 MSI-X 中断驱动 `IrqWaitQueue`（[kernel/src/arch/sync.rs](../kernel/src/arch/sync.rs)、[kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs)、[kernel/src/net/mod.rs](../kernel/src/net/mod.rs)）**：
  - `sync.rs` 实现 64 字节缓存行对齐的 `RcuDomain`/`RcuReadGuard` 宽限期回收、三缓冲无等待 `RcuSnapshotCell`、零锁读 `SeqLock<T>`、`PerCpuMagazine<T, CAP>` 以及 ISR 无锁唤醒的 `IrqWaitQueue`（全程保持 `hierarchy_violations == 0`）；`fs/mod.rs` 接入 64 槽 4 路组相联无锁 RCU/SeqLock Dentry 缓存（栈上 64 字节零堆分配路径归一化，覆盖全部 20 条 VFS 写/删/挂载失效路径）；`net/mod.rs` 接入 `NET_RX_IRQ_WQ` (`0x61`) / `NET_TX_IRQ_WQ` (`0x62`) MSI-X 中断完成队列（新增 `smp_rcu_async_io_v83_selftest()`）。
- **双架构 `wmos-core` 24 款商业应用全量统一接入 ARM64 与微软 UEFI 第三方 CA `.sbat` / `.cab` / PKCS#7 / TPM2 `PCR0..7` 工具包（[wmos-core/src/unified_suite.rs](../wmos-core/src/unified_suite.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)、[tools/wmos_msft_uefi_ca_kit.py](../tools/wmos_msft_uefi_ca_kit.py)）**：
  - `#![forbid(unsafe_code)]` 的 `wmos_core::unified_suite` 统一定义全部 24 款苹果对标商业应用（`UNIFIED_APP_COUNT = 24`）、交互状态控制器与跨形态（Desktop/Tablet/Phone）Liquid Glass 场景绘制指令流，并原生接入 `kernel-aarch64` 实现双架构 24 应用 100% 追平（同步将 Kiosk 看板横幅、Chrome 关于页及 ARM64 顶栏分辨率胶囊升级为 `v83.0.0` / `WMOS 83`，新增 `[wmos-arm64] unified_24apps_v83` 与 `x86_64` `h32_v83` 聚合自检）；`wmos_msft_uefi_ca_kit.py` 提供 `PE32+` `.sbat` 节注入/校验、Microsoft Hardware Dev Center `MSCF` `.cab` 提交档案打包、外部 EV/微软 PKCS#7 签名无损拼接与 TPM 2.0 `PCR0..PCR7` UEFI 安全启动事件链校验。

### 5.86 异步非阻塞现代浏览器协议长尾、跨生态桌面活窗口、Photo Booth 相机与 TCP `:631` IPP/2.0 实时打印（`v84.0.0`）

- **分帧异步浏览器状态机、`chunked`/`deflate`/`Brotli`、RFC 6265 Cookie 与 `@media` 响应式排版（[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[kernel/src/gfx/web_engine.rs](../kernel/src/gfx/web_engine.rs)、[kernel/src/net/cookie.rs](../kernel/src/net/cookie.rs)）**：
  - `browser.rs` 实现 `AsyncLoadPhase` / `AsyncNavJob` 非阻塞分帧导航状态机与顶部 3px 加载进度条（同时保留同步 CLI `chrome open <url>` 兼容校验）；补齐最多 8 跳防环跨域名及 `HTTP -> HTTPS` `301/302/303/307/308` 重定向、`Transfer-Encoding: chunked`、`deflate`/`zlib` 与纯整数 RFC 7932 `Brotli` (`br`) 解码、外链 `<script src>` 提取执行，以及 `chrome://linux-vm` `.wmvm` 扩展包检查/挂载面板；`cookie.rs` 升级完整 RFC 6265（`Domain`/`Path`/`Secure`/`HttpOnly`/`Max-Age`/`SameSite` 并兼容旧 3 字段持久化格式）；`web_engine.rs` 新增实时视口 `@media` 规则过滤（新增 `async_browser_liveweb_v84_selftest()`）。
- **跨生态桌面独立浮窗管理器（Win64 Wine / Android APK / Wayland `xdg_toplevel`）（[kernel/src/gfx/xplatform_win.rs](../kernel/src/gfx/xplatform_win.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - `XPlatformWindowManager` 在桌面原生渲染可拖动、聚焦、关闭并转发键鼠事件的三类浮窗：`Wine64Exe`（`USER32`/`GDI32` + `D3D11` SwapChain）、`AndroidApk`（圆角钛金属竖屏手机框 + `BinderIpcBus` + `SurfaceFlinger` `Canvas`）与 `WaylandClient`（二进制 `wl_shm` + `xdg_toplevel` 共享内存顶层窗口），打通访达双击 `.exe`/`.apk` 关联与终端 `wine-gui`/`apk-gui`/`wayland-win` 命令（新增 `xplatform_gui_windows_v84_selftest()`）。
- **Photo Booth 实时 UVC 相机应用与 TCP `:631` IPP/2.0 实时打印 / `.wmvm` 扩展包工具（[kernel/src/drivers/uvc_cam.rs](../kernel/src/drivers/uvc_cam.rs)、[kernel/src/gfx/apple_utils.rs](../kernel/src/gfx/apple_utils.rs)、[kernel/src/net/ipp_cups.rs](../kernel/src/net/ipp_cups.rs)、[kernel/src/gfx/sys_overlays.rs](../kernel/src/gfx/sys_overlays.rs)、[tools/wmos_chromium_bundle_mgr.py](../tools/wmos_chromium_bundle_mgr.py)）**：
  - `uvc_cam.rs` 新增 `capture_live_preview_rgb` 与 `capture_bmp24_snapshot`；`apple_utils.rs` 新增第 7 个标签页 `AppleUtilTab::PhotoBooth`（6 种纯整数滤镜、闪光倒计时、胶片条并直存 `/home/wmos/Pictures/PhotoBooth_*.bmp` 联动照片库，新增 `photobooth_uvc_gui_v84_selftest()`）；`ipp_cups.rs` 与 `sys_overlays.rs` 接入真实 TCP `:631` HTTP/1.1 `POST /ipp/print` 投递与离线 `/tmp/spool/cups/` 假脱机队列（新增 `live_ipp_spool_v84_selftest()` 与 `h33_v84` 聚合自检）；`wmos_chromium_bundle_mgr.py` 提供 `WMVMBND1` 校验和打包/验签/解包 CLI。

### 5.87 Ring-3 `FXSAVE64` SIMD 上下文隔离、Win64 ABI 跳板 / Android AXML 异常展开、`IA32_PAT` WC 帧缓冲与 xHCI USB 集线器级联（`v85.0.0`）

- **Ring-3 16 字节对齐 `FXSAVE64`/`FXRSTOR64` 隔离与动态 `musl 1.2.5` 运行时（[kernel/src/arch/cpu.rs](../kernel/src/arch/cpu.rs)、[kernel/src/user/proc.rs](../kernel/src/user/proc.rs)、[kernel/src/user/r3sched.rs](../kernel/src/user/r3sched.rs)、[scripts/build-images.sh](../scripts/build-images.sh)）**：
  - 新增 `#[repr(C, align(16))] pub struct Ring3FxSaveArea(pub [u8; 512])`（默认 `FCW=0x037F`、`MXCSR=0x1F80`）、`enable_user_fxsave_sse()`、`fxsave64_to()` 与 `fxrstor64_from()`，在不引入任何内核态 `f32`/`f64` 指令的前提下为每个用户态进程/线程严格保存与恢复 SSE/x87 上下文；`build-images.sh` 随盘打包基线 `x86-64-v1` 共享 `musl 1.2.5` `/lib/ld-musl-x86_64.so.1` 与 `/bin/musl_dyn_app.elf`（新增 `ring3_fxsave_musl_v85_selftest()`）。
- **Win64 `GS_BASE` TEB 守卫、MS-x64↔SysV 跳板、`.pdata`/`.xdata` 与 Android 二进制 `AXML`/`resources.arsc`/Dalvik 异常展开（[kernel/src/user/compat_win.rs](../kernel/src/user/compat_win.rs)、[kernel/src/user/pe_apk.rs](../kernel/src/user/pe_apk.rs)）**：
  - `compat_win.rs` 与 `pe_apk.rs` 新增 `Win64GsBaseGuard`、`marshal_msx64_to_sysv` / `emit_msx64_to_sysv_trampoline` 及 PE32+ `.pdata`/`.xdata` `UNWIND_INFO` 解析；Android 容器新增二进制 `AXML` (`0x0003`) 与 `resources.arsc` (`0x0002`) 解析器，补齐 Dalvik 数组指令（`new-array`、`filled-new-array`、`array-length`、`aget*`/`aput*`）及 `try_item` 异常展开（`throw`/`move-exception`，新增 `win64_abi_android_axml_v85_selftest()`）。
- **裸金属 `IA32_PAT` Write-Combining 帧缓冲加速、xHCI `USBLEGSUP` 交接与三级 USB Hub 级联枚举（[kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs)、[kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs)、[kernel/src/drivers/xhci.rs](../kernel/src/drivers/xhci.rs)、[tools/wmos_pack_linux_fw.py](../tools/wmos_pack_linux_fw.py)）**：
  - `vmm.rs` 编程 `IA32_PAT` MSR (`0x277`) 将 `PA4` 设为 `WC (0x01)` 并提供 `remap_range_write_combining`，`fb.rs` 实现 `enable_framebuffer_wc` 与 64 字节展开 `copy_scanline_wc_64b` + `sfence`（新增 `pat_wc_fb_v85_selftest()`）；`xhci.rs` 在 `HCRST` 前执行 `CapID=1` `USBLEGSUP` BIOS→OS 信号量交接与 `USBLEGCTLSTS` SMI 清除，并实现 20-bit `Route String` 三级 USB 2.0/3.0 Hub Class (`0x09`) 级联枚举（新增 `xhci_handoff_hub_v85_selftest()` 与 `h34_v85` 聚合自检）；`wmos_pack_linux_fw.py` 新增 `--harvest-upstream` 与 `--coverage-report`。

### 5.88 ARM64 UEFI `BOOTAA64.EFI` 双镜像启动、`wmos-core` 跨架构协议下沉、GB2312 6,763 字库与 `/Users/wmos` 自动持久化（`v86.0.0`）

- **`/Users/wmos` 自动持久化配置引擎（`v86.0.0`，[kernel/src/fs/home_sync.rs](../kernel/src/fs/home_sync.rs)、[kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - 新增纯 Rust `#![no_std]` 模块 `home_sync.rs`，实现 `WMHOME86` 二进制清单格式（8 字节魔数 `b"WMHOME86"`、`version: u16`、`flags: u16`、`sequence: u64`、`entry_count: u32`、条目列表与尾部 IEEE 802.3 CRC-32 校验和）。
  - `ProfileCategory` 覆盖 6 类用户数据：`Bookmarks`、`Cookies`、`Settings`、`Notes`、`Documents`、`WifiProfiles`；`normalize_home_path()` 与 `to_legacy_home_alias()` 双向归一化 `/home/wmos/...` ↔ `/Users/wmos/...` 并拒绝 `..` 路径穿越与越界前缀。
  - `HomeSyncEngine` 支持 `BackingMode`（`WritableDisk` / `LiveIsoReadOnly` / `MemoryOnly`）、`detect_backing_mode()`、`hydrate_from_bytes()`、`serialize_manifest()`、`mark_dirty()` 与 `checkpoint_if_writable()`（仅在脏标记且挂有可写 FAT32/ext4 卷时递增序号并刷出清单，损坏 CRC-32 或异常魔数原子拒绝）；`is_live_iso_readonly()` 与 `persistence_banner()` 在只读 Live ISO 启动时返回 `"Live ISO Mode — Launch Installer to Persist Data"`，可写磁盘模式返回 `"Persistent Home Active (/Users/wmos)"`；内置 `home_profile_sync_v86_selftest()` 覆盖全部契约。
- **ARM64 UEFI `BOOTAA64.EFI` 双镜像启动（`v86.0.0`）**：
  - 引入标准 ARM64 UEFI 引导入口 `BOOTAA64.EFI` 及对应镜像产物 `dist/wmos-arm64.img` 与 `dist/wmos-arm64.iso`，支持在 `qemu-system-aarch64 -M virt -bios AAVMF`（及标准 ARM64 UEFI 固件）下冷启动原生 `aarch64-unknown-none` 内核，与既有的裸机扁平镜像 `dist/wmos-aarch64.bin` / `dist/wmos-aarch64-avf.tar.gz` 形成互补。
- **`wmos-core::shared_stack` 跨架构协议下沉（`v86.0.0`）**：
  - 在 `#![forbid(unsafe_code)]` 的架构无关共享核心 crate `wmos-core`（既有模块：`elf_header`、`hal`、`net_proto`、`pinyin_ime`、`ringbuf`、`tar_vfs`、`unified_suite`）内规划并引入 `wmos-core::shared_stack`，统一 `x86_64` 与 `aarch64` 双架构的共享底层协议栈，减少双端代码分叉。
- **GB2312 6,763 全字库 `gb2312_6763.wmfnt` 与 512 槽 `GlyphLruCache`（`v86.0.0`）**：
  - 新增 `gb2312_6763.wmfnt` 字形资源覆盖全部 6,763 个 GB2312 一二级汉字（与 [kernel/src/gfx/webp_gbk.rs](../kernel/src/gfx/webp_gbk.rs) 中既有的 `GB2312_TO_UCS2` 解码表互补），并配合 512 槽 `GlyphLruCache` 缓存热点中文字符光栅化结果，提升多窗口与浏览器中文渲染吞吐。

### 5.89 原生与跨平台 GNU GCC 13.3.0 + GNU Binutils 2.44 编译支持（`v87.0.0`）

- **Ring-3 GNU GCC Linux/POSIX 进程与文件 ABI 升级（[kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs)、[kernel/src/user/elf.rs](../kernel/src/user/elf.rs)、[kernel/src/user/proc.rs](../kernel/src/user/proc.rs)）**：
  - 真实落地 `SYS_VFORK (58)`、`SYS_EXECVE (59)` 与兼容 `musl 1.2.5` `posix_spawn` 的 `SYS_CLONE (CLONE_VFORK)`，实现跨进程 `Arc<PipeLock>` 共享管道与 `O_CLOEXEC` 自动关闭 EOF、父子 FD/`stdio_redir[0..3]`/`cwd`/`umask` 继承、`envp` 与 `AT_EXECFN (31)` 初始栈传递、以及 `execve` 加载大体积 `cc1` 后立即释放内核缓冲。
  - 修复并补齐 GNU GCC/libcpp/Binutils 关键系统调用：每文件基于路径 FNV-1a 64-bit 的唯一非零 `st_ino`（避免 `cc1` `libcpp` 误把不同 `#include` 头文件当成同一文件跳过）、`open`/`openat` `O_EXCL`（`EEXIST`）与 `O_CLOEXEC`、`readlink("/proc/self/exe")` 返回当前可执行路径、`chdir`/`fchdir`/真实 `getcwd`、`dup3`/`umask`/`getrusage`/`times`/`statfs`/`fstatfs`/`waitid`/`renameat2`/`utimensat`/`faccessat2`/`setrlimit`；将 Ring-3 栈提至 `2 MiB`（`512` 页）、动态 `mmap`/`brk` 上限提至 `256 MiB`、嵌套深度提至 `8` 层、`MAX_OPEN_FDS` 提至 `128`、`MAX_PROCS` 提至 `128`（新增 `posix_execve_gcc_abi_v87_selftest()`）。
- **FAT32 `/opt/gcc` 工具链盘自动挂载与原生 `gcc`/`as`/`ld`/`ar`/`make` 驱动（[kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs)、[kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs)、[kernel/src/user/gnu_gcc.rs](../kernel/src/user/gnu_gcc.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - `fat32.rs` 将目录深度上限提至 `12`、文件数上限提至 `2048`、单文件读上限提至 `64 MiB`，新增卷标解析与 `mount_volume_with_prefix`；`fs/mod.rs` 新增 `GCCFS`（`mount_gcc_fat32()` 自动探测卷标 `WMOSGCC` 或根目录含 `bin/gcc` 的磁盘并挂载至 `/opt/gcc`，输出 `[wmos] gcc disk fat32 ok ... mount=/opt/gcc`）。
  - `gnu_gcc.rs` 自动注入 `--sysroot=/opt/gcc`、`-B/opt/gcc/bin`、`-B/opt/gcc/lib`、`GCC_EXEC_PREFIX`、`COMPILER_PATH`、`TMPDIR=/tmp`、`LIBRARY_PATH`、`CPATH` 与默认 `-static -no-pie -march=x86-64`，支持完整 GNU GCC 选项（`-O0..-O3`/`-Os`/`-std=gnu11`/`-Wall`/`-E`/`-S`/`-c`/`-o`/`--run`）、Binutils 命令（`as`/`ld`/`ar`/`nm`/`objdump`/`strip`/`ranlib`/`readelf`）及 `make CC=gcc`；未挂载 `/opt/gcc` 时平滑回退 TinyCC 并支持 `gcc --toolchain-status`（新增 `gnu_gcc_driver_v87_selftest()` 与 `h36_v87` 聚合自检）。
- **静态纯 `x86-64-v1` `musl` GNU GCC 13.3.0 构建流水线与跨平台交叉编译工具（[scripts/build-gnu-gcc.sh](../scripts/build-gnu-gcc.sh)、[user/exec_gcc_test.c](../user/exec_gcc_test.c)、[tools/wmos_gnu_gcc_toolchain.py](../tools/wmos_gnu_gcc_toolchain.py)、[tools/wmos_sdk.py](../tools/wmos_sdk.py)、[docs/GNU_GCC_GUIDE.md](GNU_GCC_GUIDE.md)）**：
  - 两阶段 `musl-cross-make`（GCC 13.3.0 + Binutils 2.44 + musl 1.2.5 + linux-headers）产出零动态链接、零 AVX/SSE4/BMI 的静态 `x86-64-v1` 原生工具链，经 `objdump` ISA 门禁与宿主机 GNU C11 冒烟测试后打包为 `dist/wmos-gnu-gcc.img`（GPT+FAT32 `WMOSGCC`）与 `dist/wmos-gnu-gcc-toolchain.tar.gz`；`wmos_gnu_gcc_toolchain.py` 与 `wmos_sdk.py --compiler gcc` 提供跨平台 `x86_64-wmos-gcc` / `aarch64-wmos-gcc` 交叉编译与 ELF64/ISA 校验。

### 5.90 原生 GNU `g++` 13.3.0（C++17/C++20 + `libstdc++`）、多端口 AHCI、`O(log N)` 索引 FAT32 与热点驱动缓存（`v88.0.0`）

- **多端口 SATA AHCI（最多 4 盘）与 `O(log N)` 索引 / `64 KiB` 突发读 FAT32（[kernel/src/drivers/ahci.rs](../kernel/src/drivers/ahci.rs)、[kernel/src/drivers/block.rs](../kernel/src/drivers/block.rs)、[kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs)、[kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - `ahci.rs` 扩展至 `MAX_AHCI_DISKS = 4`（按端口 `0..32` 探测并分配独立 16 页 `64 KiB` / `128` 扇区 PRDT 分散-聚集 DMA 缓冲），提供 `disk_count()`、`disk_info_at(slot)`、`read_sectors_at` 与 `write_sectors_at`；`block.rs` 新增 `BlockBus::Ahci1` / `Ahci2` / `Ahci3`（`"ahci1"`–`"ahci3"`）并接入 `mount_gcc_fat32()` 与 `mount_ext4_disk()`，使 VMware/物理机挂载第 2 块 SATA 硬盘也能自动识别并挂载 `/opt/gcc`。
  - `fat32.rs` 扩展至 `MAX_DIR_DEPTH = 16`、`MAX_FAT_FILES = 4096`、`MAX_CLUSTER_HOPS = 524_288`、`MAX_READ_BYTES = 96 MiB` 与 `MAX_READ_BURST_SECTORS = 128`（`64 KiB` 连续簇合并突发读取，失败自动回退 `8` 扇区）；采用迭代 DFS 构建排序索引 `file_index`/`dir_index`，`find_file`/`find_file_mut`/`has_dir` 降至 `O(log N)` 零堆分配二分检索，大幅加速含数千份 C/C++ STL 头文件的工具链读取（新增 `fs::storage_fat32_v88_selftest()`）。
- **原生 GNU `g++` 13.3.0（C++17/C++20 + `libstdc++`）、4 槽热点驱动缓存与混合 C/C++ `make`（[kernel/src/user/gnu_gcc.rs](../kernel/src/user/gnu_gcc.rs)、[kernel/src/shell.rs](../kernel/src/shell.rs)）**：
  - 扩展 `GccToolchainInfo` 探测 `g++`、`cc1plus`、`libstdc++.a` 与 `include/c++/<ver>`，新增 `invoke_gxx`、`gxx_version`、`build_gxx_envp`（注入 `CPLUS_INCLUDE_PATH` 且隔离 TinyCC `/disk/sdk/include`）及 `g++`/`c++`/`x86_64-wmos-g++` 命令（支持 `--run`、`-std=c++17`/`-std=c++20`、`-O2`、STL 与 `try`/`catch` 异常）；新增 4 槽 `HOT_BIN_CACHE`（上限 `4 MiB`/槽）常驻小驱动 `gcc`/`g++`/`as`/`ld`/`ar` 并自动绕过大前端 `cc1`/`cc1plus`；`make` 升级支持 `CXX=g++`、`CXXFLAGS`、多轮变量展开、C11+C++20 混合编译链接并将只读 `/opt/gcc/` 源文件的 `.o` 中间产物自动落盘至 `/tmp/wmos_mk_*.o`（新增 `gnu_gxx_cpp20_v88_selftest()` 与聚合自检 `h37_v88`）。
- **全量 C+C++20 `x86-64-v1` 工具链构建器、宿主机 `g++` 交叉工具链与桌面 `60/60` 布局打磨（[scripts/build-gnu-gcc.sh](../scripts/build-gnu-gcc.sh)、[tools/wmos_gnu_gcc_toolchain.py](../tools/wmos_gnu_gcc_toolchain.py)、[tools/wmos_sdk.py](../tools/wmos_sdk.py)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[docs/GNU_GCC_GUIDE.md](GNU_GCC_GUIDE.md)）**：
  - `build-gnu-gcc.sh` Stage 2 开启 `--enable-languages=c,c++`，打包并经 `objdump` ISA 门禁校验 `g++`/`cc1plus`/`libstdc++.a`/`libsupc++.a` 与 `include/c++/13.3.0`，宿主机强制通过 GNU C++20（`std::vector`+`std::sort`+`std::unique_ptr`+`try/catch`）与混合 C11+C++20 冒烟验证并随盘内置 `/opt/gcc/examples/cpp20_demo.cpp` 及 `/opt/gcc/examples/mix_proj/`；`wmos_gnu_gcc_toolchain.py` 与 `wmos_sdk.py --compiler g++` 同步支持 `x86_64-wmos-g++` / `aarch64-wmos-g++`；`desktop.rs` 精调 `1280×800` `Media Player` 初始坐标（`x=118..628, y=64..580`），与右侧平铺终端（`x=637..1268`）保持 `9 px` 净间距、零重叠。

### 5.91 真 Ring-3 POSIX 多线程与 `futex` 调度、多块组 `16 MiB` Depth-1 Extent `ext4`、原生 C/C++20 Code Studio 与 `60/60` 商业视觉精修（`v89.0.0`）

- **真 Ring-3 POSIX 多线程（`CLONE_THREAD` + 独立 `SyscallRegs`/`IA32_FS_BASE`/`FXSAVE64` + `FUTEX_WAIT`/`WAKE`/`CMP_REQUEUE` + `CLONE_CHILD_CLEARTID`）（[kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs)、[kernel/src/user/futex.rs](../kernel/src/user/futex.rs)）**：
  - 在 `UserRuntime` 中引入每进程最多 `32` 线程槽位（`UserThreadSlot`），分别保存完整 `SyscallRegs`、`IA32_FS_BASE`（支持独立 `thread_local` TLS）、16 字节对齐 `Ring3FxSaveArea`（`FXSAVE64`/`FXRSTOR64`）与 `clear_child_tid`；`SYS_CLONE (CLONE_THREAD)` 非阻塞创建新线程并按 x86_64 Linux ABI 写入 `CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID` 后立即返回 `child_tid`。
  - 实现纯 Rust 协作与 `futex` 驱动线程切换器 `switch_to_next_runnable_thread`，完整支持 `FUTEX_WAIT`/`WAIT_BITSET`、`FUTEX_WAKE`/`WAKE_BITSET`、`FUTEX_REQUEUE`/`CMP_REQUEUE`、`SYS_SCHED_YIELD`、`SYS_NANOSLEEP`/`SYS_CLOCK_NANOSLEEP`、每 8 次系统调用协作让权及 `SYS_EXIT (60)` 单线程退出（自动清零 `*clear_child_tid = 0` 并唤醒等待中的 `pthread_join`），同时支持 `mprotect`/`munmap` 线程栈保护页 VMA 分裂、`SYS_SET_ROBUST_LIST`/`SYS_GET_ROBUST_LIST`、`SYS_MEMBARRIER` 与信号 `32..=64`（新增 `posix_pthreads_futex_v89_selftest()`）。
- **生产级多块组 `16 MiB` 大文件 `ext4` 与 Depth-1 Extent 索引树（[kernel/src/fs/ext4.rs](../kernel/src/fs/ext4.rs)、[kernel/src/fs/mod.rs](../kernel/src/fs/mod.rs)）**：
  - 将 `MAX_EXT4_FILE_BYTES` 从 `512 KiB` 提升至 **`16 MiB`**，使 `1.1+ MiB` 编译产出的静态 C++20 ELF 可直接落盘持久化至 `/ext4`；实现跨全部块组 `0..group_count` 的块/Inode 分配与回收（含 `EXT4_BG_INODE_UNINIT`/`EXT4_BG_BLOCK_UNINIT` 位图合成、`bg_itable_unused` 维护与 CRC-16 `GDT_CSUM` 更新）、超 4 段自动升级为 **Depth-1 Extent 索引树**（4 KiB 块最高 `1,360` 段，`i_blocks` 严格计入索引叶块满足 `e2fsck -fn` 零错误）、覆盖/删除同步回收元数据块与满目录自动扩块（新增 `ext4_large_multigroup_v89_selftest()`）。
- **原生 C/C++20 Code Studio 编辑器、`60/60` 桌面视觉清屏与多线程工具链样例（[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[scripts/build-gnu-gcc.sh](../scripts/build-gnu-gcc.sh)、[tools/wmos_gnu_gcc_toolchain.py](../tools/wmos_gnu_gcc_toolchain.py)、[tools/wmos_sdk.py](../tools/wmos_sdk.py)、[docs/GNU_GCC_GUIDE.md](GNU_GCC_GUIDE.md)）**：
  - `apps.rs` 新增 `EditorLang::Cpp`（`.cpp`/`.cc`/`.cxx`/`.hpp`/`.hh`/`.hxx`/`.C` C++20 语法高亮）、Xcode 风格 `▶ Run F5` 实时 GNU `gcc`/`g++` 编译运行栏、底部 `CodeBuildConsole` 输出抽屉及 `parse_gcc_diagnostic_line` 报错行号高亮跳转（新增 `code_studio_v89_selftest()` 与聚合自检 `h38_v89`）。
  - `desktop.rs` 新增 `tidy_wide_macos_stage` 与 `1280×800` Chrome 标准尺寸 `(118, 34, 830, 684)`，彻底清除 `boot-preview` 竖向缝隙及 `chrome-preview` 底部背景窗口微露；`build-gnu-gcc.sh` 与宿主机工具链 CLI 新增 `--pthread` 支持并预置宿主机冒烟通过的 `/opt/gcc/examples/pthread_c11.c` 与 `/opt/gcc/examples/pthread_cpp20.cpp`。

### 5.92 对标苹果 macOS Sequoia / iOS 18 / iPadOS 18 旗舰级双架构 UI 图标与 SF Symbols 精修（`v90.0.0`）

- **`x86_64` G2 连续超椭圆图标引擎、15 款核心应用重绘与 22 枚统一 SF Symbols 库（[kernel/src/gfx/icons.rs](../kernel/src/gfx/icons.rs)）**：
  - 全面采用纯整数 Q12 连续 G2 超椭圆 SDF（$|x/a|^{9/2} + |y/b|^{9/2} \le 1$）、底部柔和接触阴影与 `1px` 顶部高光内描边；重绘全部 15 款核心应用与桌面图标：柔化 Finder 三次 Hermite S 形分割、移除 Notes 过时铅笔改为 Sequoia 暖金顶栏横线纸、去掉 Terminal 粗白内框改为深石墨金属倒角+纯白 `>_`、Settings 升级 12 齿双层金属齿轮、Home 升级 3 层半透琥珀叠加屋顶、Calculator 放大圆键与橙色宽胶囊 `=`、Chrome 柔和珍珠灰底与 4×4 SSAA 三色环、Photos 正片叠底半透花瓣、App Store 立体交叉阴影 `A`、Messages 圆润气泡尾、桌面拉丝铝 Macintosh HD 机身、独立 `draw_dock_trash_icon` Sequoia 磨砂玻璃锥形废纸篓与高留白柔化替身角标。
  - 将 `draw_wmos_emblem` (``) 升级为 8 位平滑抗锯齿掩码，`draw_battery_icon_aa` 增加外壳与绿条间 `1.5–2px` 空气间隙与圆润正极凸点；导出 22 枚统一矢量 `SfSymbolKind` + `draw_sf_symbol`（新增 `icons_v90_selftest()`）。
- **macOS / iPadOS HIG 标准 Dock 排序与废纸篓、控制中心胶囊滑块、灵动岛与媒体播放器精修（[kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs)、[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/player.rs](../kernel/src/gfx/player.rs)）**：
  - 对齐苹果 HIG Dock 布局：`DOCK_APP_ORDER` 将 **Finder（访达）置左首位**，13 款核心应用居中，半透明玻璃分隔线后最右侧新增 **Sequoia 磨砂玻璃废纸篓**（点击直达 `.Trash`）；重绘 Sequoia 球面高光暗边红绿灯与顶栏居中 `` / 宽松 `中` 胶囊；精修 iOS 18 纯黑灵动岛深蓝宝石镜片；升级控制中心全部 6 枚磁贴高对比 SF Symbols、`22px` Sequoia 胶囊内嵌图标滑块及全部底部快捷按钮图标；媒体播放器 `投送` 替换为空中投送 `AirPlay` 符号并精修 `||`/`▶`/`SpeakerWave`（新增 `dock_cc_icons_v90_selftest()`、`desktop_ui_icons_v90_selftest()`）。
- **Kiosk 全量分级 SF Symbols、Chrome 工具栏/Favicon 精修与 ARM64 4× 超采样图标追平（[kernel/src/gfx/kiosk.rs](../kernel/src/gfx/kiosk.rs)、[kernel/src/gfx/browser.rs](../kernel/src/gfx/browser.rs)、[kernel-aarch64/src/ui.rs](../kernel-aarch64/src/ui.rs)、[kernel-aarch64/src/apps_ui.rs](../kernel-aarch64/src/apps_ui.rs)、[kernel-aarch64/src/shell_ux.rs](../kernel-aarch64/src/shell_ux.rs)）**：
  - 彻底清除 `kiosk.rs` 全部纯色圆点占位，全量替换为带顶部高光的苹果圆角徽标 + 分级 SF Symbols（`LockShield`/`CubeTransparent`/`ArrowRefresh`/`CpuChip`/`ClockDial`/`Globe`/`NetworkNodes`/`AntennaWaves`/`HeartEcg`/`Sliders`，新增 `kiosk_icons_v90_selftest()`）；`browser.rs` 升级标签页 Favicon、`14px` 挂锁、`ArrowRefresh`/`HomeOutline`/`StarOutline` 与门户徽标高光修饰（新增 `browser_icons_v90_selftest()` 与 `h39_v90` 聚合自检）。
  - `kernel-aarch64` 落地 `i128` 纯整数 G2 超椭圆 SDF + 4×4 超采样抗锯齿引擎，全量重绘 6 款 Dock 图标（Finder S 曲线、Safari 45° 四面红白指南针、Photos 正片叠底、无白框 Terminal、Monitor、12 齿 Settings）并在分隔线后新增磨砂玻璃废纸篓，同步升级 16×16 超采样 ``、留白电池、CPU 芯片图标与 4 枚 SF Symbol 遥测胶囊（新增 `[wmos-arm64] icons_v90` 自检）。

### 5.93 真 Ring-3 C++20 `<filesystem>`/`<chrono>` 定时 `futex` + `SYS_STATX`/`SYS_SELECT`、零重叠接力横幅与双架构 Sequoia 应用/浮层精修（`v91.0.0`）

- **Ring-3 C++20 `<filesystem>` / `<chrono>` / 定时 `futex` / `SYS_STATX (332)` / `SYS_SELECT (23)` / `SYS_PSELECT6 (270)`（[kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs)、[scripts/build-gnu-gcc.sh](../scripts/build-gnu-gcc.sh)）**：
  - 完整落地 256 字节 Linux `SYS_STATX (332)`（含 `AT_FDCWD`/`AT_EMPTY_PATH`/`dirfd` 与跨 RAMFS/`/disk`/`/usb`/`/opt/gcc`/`/ext4` 解析）、修正 `unlinkat(EISDIR)`/`rmdir(ENOTDIR)` 与目录 `lseek`，新增 `BlockedFutexTimed(uaddr, deadline_ms)` 与 RTC 锚定单调时钟使 `std::condition_variable::wait_for` 精准超时返回 `ETIMEDOUT`；补齐管道感知 `SYS_POLL` 与 `SYS_SELECT`/`SYS_PSELECT6` 位图过滤（新增 `posix_statx_fs_chrono_v91_selftest()` 与随盘实测样例 `/opt/gcc/examples/cpp20_fs_chrono.cpp`）。
- **零重叠 `苹果多端接力` 横幅与 Sequoia 全局浮层玻璃/SF Symbols 升级（[kernel/src/gfx/desktop.rs](../kernel/src/gfx/desktop.rs)、[kernel/src/gfx/sys_overlays.rs](../kernel/src/gfx/sys_overlays.rs)）**：
  - `1280×800` 宽屏右半平铺终端底边预留 `74px` 净空（止于 `y = 652`），使右下角 `苹果多端接力` 磨砂卡片（`y = 662..718`，距 Dock `14px`）完全悬浮于纯壁纸区、与终端边框及滚动条零重叠；全面升级 Spotlight、菜单栏下拉、上下文菜单、`Alt+Tab` 切换器、通知中心及 `sys_overlays.rs` 全部 5 枚系统浮层的 `1px` 顶部高光玻璃边框与 SF Symbols（新增 `desktop_toast_layout_v91_selftest()`、`desktop_overlays_v91_selftest()`）。
- **Sequoia 访达侧边栏、系统设置彩色圆角 SF Symbols 徽标、磁盘工具与 ARM64 交互浮层追平（[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)、[kernel/src/gfx/apple_utils.rs](../kernel/src/gfx/apple_utils.rs)、[kernel-aarch64/src/{shell_ux,apps_ui}.rs](../kernel-aarch64/src/shell_ux.rs)）**：
  - 访达侧边栏升级 `14px` SF Symbols 分组与面包屑路径胶囊并直通 `/opt/gcc` 与 `/ext4` 实时浏览；系统设置 7 大类目升级 macOS Sequoia `20×20` 彩色圆角 SF Symbols 徽标并展示 `v91` 工具链/存储能力卡；磁盘工具展示 4 端口 AHCI、`WMOSGCC` 与 `16 MiB ext4` 分段容量条（新增 `apps_sequoia_ui_v91_selftest()` 与 `h40_v91` 聚合自检）；ARM64 同步升级控制中心 `22px` `2px` 同心内边距胶囊滑块、高对比 SDF 符号、Spotlight/通知中心与 24 应用侧栏/音乐/Safari 符号（新增 `[wmos-arm64] overlays_v91` 自检）。

### 5.94 苹果生态全量补齐：Sequoia 磁吸平铺 / `iPhone Mirroring` / Quick Look / 独立密码（RFC 6238 TOTP）/ Xcode 四区 IDE / 数学笔记 / 时间机器 / Apple Intelligence / 彩色 Emoji / Ring-3 `AF_INET` TCP+UDP+`epoll` 与 ARM64 `1280×800` EL0 追平（`v92.0.0`）

- **Sequoia 流体交互与连续互通（[kernel/src/gfx/sequoia_continuity.rs](../kernel/src/gfx/sequoia_continuity.rs)、[desktop.rs](../kernel/src/gfx/desktop.rs)、[plugin.rs](../kernel/src/gfx/plugin.rs)、[blur.rs](../kernel/src/gfx/blur.rs)、[clipboard.rs](../kernel/src/gfx/clipboard.rs)）**：
  - 落地 7 分区边缘磁吸平铺预览与红绿灯绿灯平铺浮层、Q12 余弦抛物线 Dock 悬停放大（空闲严格 `1.0x`）、固定/最小化缩略图槽位、覆盖全部 24 款 `wmos_core::unified_suite::UnifiedAppId` 的分页启动台与玻璃文件夹、iOS 18 灵动岛实时活动卡片与 `IconAppearanceMode`（默认 `Default`）、`300×600` 钛金属边框 `iPhone 镜像` 悬浮窗口（键鼠路由与拖拽投递至 `/Users/wmos/Downloads`）、同心圆 AirDrop 发现雷达、多条目通用剪贴板历史及 SoftBus 编码封包、脏矩形可分离盒式模糊/Vibrancy 文本对比度与 HiDPI `100%/150%/200%` 缩放辅助（新增 `sequoia_fluid_mirror_v92_selftest()`）。
- **访达 Quick Look、独立 `Passwords`（RFC 6238 TOTP）与 `Code Studio Pro` 四区 IDE（[kernel/src/gfx/apps.rs](../kernel/src/gfx/apps.rs)、[apple_utils.rs](../kernel/src/gfx/apple_utils.rs)、[kernel/src/auth/keychain.rs](../kernel/src/auth/keychain.rs)）**：
  - 访达新增 3 栏分栏视图（`FinderViewMode::Columns`）、7 色标签与智能文件夹过滤及空格键毛玻璃 `QuickLookState` 预览（图像/音视频/PDF/归档/代码高亮）；钥匙串内置纯整数 FIPS 180-4 SHA-1/HMAC-SHA1 与 HMAC-SHA256 RFC 6238 6 位 TOTP 验证码生成器、Base32 解码、弱/重复密码审计及 `25×25` Wi-Fi 二维码矩阵，独立 `AppleUtilTab::Passwords`（`Ctrl+7` / `Ctrl+P`）呈现 2×3 分类便当盒与 30s 倒计时圆环；`CodeStudioPro` 升级工程树 + 多标签断点编辑器 + 实时 UI 预览画布 + 可跳转诊断/调试控制台（新增 `finder_passwords_xcode_v92_selftest()`）。
- **提醒事项 / 四合一时钟 / 可视化快捷指令 / `Math Notes` / 办公套件 / 时间机器 / `Freeform`（[calendar.rs](../kernel/src/gfx/calendar.rs)、[shortcuts.rs](../kernel/src/gfx/shortcuts.rs)、[office_suite.rs](../kernel/src/gfx/office_suite.rs)、[productivity.rs](../kernel/src/gfx/productivity.rs)、[apple_suite.rs](../kernel/src/gfx/apple_suite.rs)）**：
  - 提醒事项 2×2 智能看板与子任务/日历双向联动；四合一时钟（纯整数指针表盘世界时钟/闹钟/毫秒秒表/番茄钟圆环）；可视化动作链快捷指令编排器；iPadOS 18 `Math Notes` 纯整数 `Q16.16` 代数变量求解器与 2D 曲线绘制；Numbers CSV 导入导出与柱/折线图；Keynote 主题演示与 PDF 高亮/手写签名批注序列化；`TimeMachineTimelineView` 层叠星空历史时间轴与单文件 SHA-256 恢复；`FreeformBoard` 无限平移缩放点阵白板（新增 `apple_apps_math_tm_v92_selftest()`）。
- **Apple Intelligence、彩色 Emoji 多字重排版与 CoreAudio 系统声效（[apple_intelligence.rs](../kernel/src/gfx/apple_intelligence.rs)、[ai_multimodal.rs](../kernel/src/user/ai_multimodal.rs)、[image_editor.rs](../kernel/src/gfx/image_editor.rs)、[ttf.rs](../kernel/src/gfx/ttf.rs)、[richtext.rs](../kernel/src/gfx/richtext.rs)、[player.rs](../kernel/src/gfx/player.rs)、[coreaudio.rs](../kernel/src/drivers/coreaudio.rs)）**：
  - 8 模式本地 `Writing Tools` 写作工具浮层、4 边流光 Siri 呼吸光晕、结合 `a11y` 与 `tts` 的复合 `AppIntent` 路由、专注模式通知智能摘要；照片自然语言语义搜索/回忆影集、纯整数邻域修补 `Clean Up` 消除笔刷与 256 阶 RGB 直方图色调曲线；CoreText 彩色 Emoji 拦截渲染与 4 档 synthetic 字重、`RichDragPayload` 跨窗拖放模型；6 枚纯整数 PCM 苹果系统声效（开机和弦/快门/废纸篓/音量滴答/AirDrop/闹铃）与菜单栏 `Now Playing` 迷你播控浮层（新增 `apple_intel_emoji_audio_v92_selftest()`）。
- **Ring-3 `AF_INET` TCP/UDP Berkeley Sockets + `epoll`/`poll`/`select`、GNU `g++` 网络实测与 macOS CLI 升级（[syscall.rs](../kernel/src/arch/syscall.rs)、[sock.rs](../kernel/src/net/sock.rs)、[macos_cli.rs](../kernel/src/shell_compat/macos_cli.rs)、[scripts/build-gnu-gcc.sh](../scripts/build-gnu-gcc.sh)）**：
  - 新增 `OpenFileKind::InetSocket` 回环 TCP（`64 KiB` 共享双工环）/UDP（64 包数据报队列，保留源地址）与外部 IPv4 桥接，补齐 `SYS_SHUTDOWN (48)`、`SYS_GETPEERNAME (52)`、`SYS_SETSOCKOPT`/`SYS_GETSOCKOPT`、`FIONBIO` 与 `dup`/`fork` 引用计数；接入 `fd_ready_mask` 驱动 `epoll`/`poll`/`select` 及协作式 `pthread` `try_coop_replay` 让权唤醒；CI Stage `[10/10]` 机内真编译运行 `/opt/gcc/examples/posix_net_epoll.cpp` 校验 `WMOS_GNU_POSIX_NET_EPOLL_OK tcp_http=200 epoll_events=2 udp_bytes=6`；深化 `brew`/`open -a`/`osascript` 对全部 24+ 应用的支持（新增 `posix_inet_epoll_brew_v92_selftest()` 与 `h41_v92` 聚合自检）。
- **ARM64 动态 `1280×800` HD VirtIO-GPU、`wmos-core` 共享模型与 EL0 POSIX 网络 SVC 追平（[kernel-aarch64/src/{gpu,ui,apps_ui,el0_live,shell_ux}.rs](../kernel-aarch64/src/shell_ux.rs)、[wmos-core/src/unified_suite.rs](../wmos-core/src/unified_suite.rs)）**：
  - 默认启动保持 `640×480` 兼容既有 CI 契约，新增 `gpu::set_resolution(1280, 800)` 动态 scanout 切换、磁吸平铺预览/Quick Look/Writing Tools 浮层与 Q12 Dock 放大；`wmos-core` 新增跨架构 Quick Look/Math Notes/TOTP/Writing Tools 共享描述符与第 12 条单元测试；ARM64 `el0_live.rs` 补齐 `SYS_CLONE (220)`/`SYS_FUTEX (98)`/`SYS_STATX (291)`/`SYS_SOCKET`–`SYS_RECVFROM`/`SYS_EPOLL_*` SVC 分发（新增 `[wmos-arm64] parity_v92` 自检）。

---

## 6. 构建、多格式镜像与云端 QEMU 校验体系

- **CI 与自动发布工作流（`v92.0.0`，[.github/workflows/build.yml](../.github/workflows/build.yml)）**：
  - 在 `ubuntu-latest` 同时编译 `x86_64-unknown-none` 与 `aarch64-unknown-none` 双架构内核、签名版 `dist/WMOS-Launcher.apk`、全部 Ring-3 ELF（含 `dist/exec_gcc_test.elf`）、静态纯 `x86-64-v1` GNU GCC/G++ 13.3.0 工具链磁盘（命中 `v2` 缓存并打包 C11/C++20/多线程/`<filesystem>`+`<chrono>`/TCP+UDP+`epoll` 样例）与多格式镜像，运行 **10 阶段** `./scripts/verify-qemu.sh`（`[1/10]`–`[10/10]`，同步校验 `h41_v92`、`[wmos-arm64] parity_v92` 及 Stage `[10/10]` 实机 `posix_net_epoll.cpp`），并在 `v*` 标签自动发布 **`22` 项** GitHub Release 资产：
    - 磁盘与引导镜像（9 项）：`dist/wmos.iso`、`dist/wmos.img`、`dist/wmos.qcow2`、`dist/wmos.vmdk`、`dist/wmos.vhd`、`dist/wmos-arm64.img`、`dist/wmos-arm64.iso`、`dist/wmos-gnu-gcc.img`（含 `gcc` + `g++` C++20 + `pthread` 样例）、`dist/wmos-gnu-gcc-toolchain.tar.gz`。
    - 原生 ARM64 与移动端/装机套件（6 项）：`dist/WMOS-Launcher.apk`、`dist/wmos-aarch64.bin`、`dist/wmos-aarch64-avf.tar.gz`、`dist/wmos-android-kit.tar.gz`、`dist/wmos-pc-installer-kit.tar.gz`、`dist/wmos_flash_usb.ps1`。
    - 校验清单与实机渲染截图（7 项）：`dist/SHA256SUMS.txt`、`dist/boot-preview.png`、`dist/chrome-preview.png`、`dist/ipados-preview.png`、`dist/ios-preview.png`、`dist/kiosk-preview.png`、`dist/arm64-preview.png`。
- **QEMU 10 阶段硬件、双架构与原生 GNU GCC/G++ 多线程全链路校验（`v89.0.0`，[scripts/verify-qemu.sh](../scripts/verify-qemu.sh)）**：
  - **`[1/10]`–`[9/10]`**：全量覆盖 Legacy BIOS、UEFI SMP 4-Core + NVMe/VirtIO/FAT32/`ext4` (`e2fsck -fn`) + TLS 1.3 + IoT Hub、冷重启持久化 + `:8080`、纯 VirtIO Cloud/KVM、`640×960` iOS 18 竖屏、拔盘 NVMe 实机安装 + PCnet32 + VT-x MicroVM、原生 ARM64 VirtIO-GPU、10 项真实日志 OSS 认证及 `AAVMF` ARM64 UEFI `BOOTAA64.EFI` 冷启动。
  - **`[10/10]` 原生 GNU GCC/G++ 13.3.0（C11 + C++20 + `libstdc++` + 真实多线程 `pthread` / `std::thread`）机上实机校验（`v89.0.0`）**：在 `qemu-system-x86_64 -m 1024M` UEFI 下双盘挂载 `dist/wmos.img` 与 `dist/wmos-gnu-gcc.img`，端到端验证 `exec_gcc_test`、`gcc --run` C11、`gcc -S`/`-c`/`ar rcs`、`g++ --run` C++20 STL+异常、混合 C11+C++20 `make`、C11 `pthread`（`WMOS_GNU_PTHREAD_C11_OK threads=2 total=5050`）及 C++20 4 线程 `std::thread`+`std::mutex`+`std::condition_variable`+`thread_local`（`WMOS_GNU_PTHREAD_CPP20_OK threads=4 sum=40000 cv=ok tls=1,2,3,4`）。

---

## 7. 已知边界与后续演进路线

### 当前工程状态与剩余物理世界边界（`v86.0.0`）

经过 `v36.0.0` 至 `v86.0.0` 的持续迭代，WMOS 已在 `#![no_std]` 双架构微内核上落地了 24 款 `wmos-core::unified_suite` 统一应用、256 GiB/32 GiB 物理内存扩展、Ring-3 `FXSAVE64` 与动态 `musl 1.2.5`、Linux/Win64/Android 兼容层、原生 Web/媒体/GPU 命令环框架、`WMHOME86` `/Users/wmos` 自动持久化、ARM64 UEFI `BOOTAA64.EFI` 双镜像启动及 9 阶段 QEMU CI。剩余边界主要集中在需要真实物理硬件、外部商业授权或长期线下运维投入的领域：

1. **跨零售 PC / SoC 的裸金属真机硅片联调实验室**：虽已实现 Intel Xe / AMD RDNA 命令环、NVMe/AHCI/xHCI/USB Hub、ACPI AML/EC、Wi-Fi 固件包（`tools/wmos_pack_linux_fw.py`）与 ARM64 移动 SoC DTB/MIPI-DSI/SDHCI/UFS 驱动栈，但覆盖不同代际零售笔记本、台式机主板、无线射频模块与 ARM64 实机开发板/手机的物理 Bring-up、热设计功耗与长期掉电烤机仍需真机硬件实验室闭环验证。
2. **商业 EV Authenticode 与 Microsoft 第三方 UEFI CA 正式签发**：仓库已提供 [tools/wmos_uefi_authenticode.py](../tools/wmos_uefi_authenticode.py) 与 [tools/wmos_msft_uefi_ca_kit.py](../tools/wmos_msft_uefi_ca_kit.py)（支持 `.sbat` 注入、MSCF `.cab` 打包与外部签名拼接），但默认在未配置商业证书的零售电脑上通过 Secure Boot 仍需购买 EV 证书并通过 Microsoft Hardware Dev Center 审核签发。
3. **云端高可用生产运维、CDN 与 HSM**：[tools/wmos_prod_cloud_ha.py](../tools/wmos_prod_cloud_ha.py) 与 [deploy/docker-compose.prod.yml](../deploy/docker-compose.prod.yml) 已交付 SQLite-WAL 商店、灰度 OTA 与零知识同步服务端实现，但真实多可用区高可用部署、全球对象存储 CDN、HSM 密钥托管、DDoS 防护与 7×24 监控告警属于外部生产运维基础设施范畴。
4. **完整 Blink/Chromium MicroVM 镜像分发**：受 GitHub Release 单文件体积限制，完整 Linux + Blink/Chromium MicroVM 根文件系统与扩展包不直接随仓库核心镜像打包，需通过 [tools/wmos_build_chromium_vm.py](../tools/wmos_build_chromium_vm.py) 与 [tools/wmos_chromium_bundle_mgr.py](../tools/wmos_chromium_bundle_mgr.py) 生成 `.wmvm` 扩展包并在外部 CDN 按需分发。
5. **第三方红队渗透测试与 CVE SLA**：仓库内置自检与 [tools/wmos_redteam_audit.py](../tools/wmos_redteam_audit.py) / [tools/wmos_fuzz_suite.py](../tools/wmos_fuzz_suite.py) 自动化审计，但面向商业发布的独立第三方红队渗透测试、形式化安全评估、长期漏洞赏金与 CVE 响应 SLA 仍需外部安全团队介入。

### 后续演进方向

- 持续推进真机硬件兼容清单（HCL）扩充、上游无线/GPU 固件合规分发流程以及 Microsoft UEFI 第三方 CA 审核提交；
- 将更多 `x86_64` 与 `aarch64` 公共协议下沉至 `wmos-core::shared_stack`，提升双架构一致性与可维护性；
- 完善 `.wmvm` 外部扩展包 CDN 分发与 `/Users/wmos` 跨版本增量迁移校验。

---

## 8. 文档同步维护规范

本仓库实行**代码与文档强一致**规范（详见 [AGENTS.md](../AGENTS.md)）：凡修改任何源码、链接脚本、引导配置、打包/校验脚本或 CI 工作流，**必须在同一提交中**同步更新 [docs/DESIGN.md](DESIGN.md)、[docs/CHANGELOG.md](CHANGELOG.md)（以及受影响时的 [README.md](../README.md)）。
