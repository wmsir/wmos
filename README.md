# WMOS (`v92.0.0` — Full Apple Sequoia / iOS 18 / iPadOS 18 / Apple Intelligence / Xcode / Ring-3 `AF_INET`+`epoll` & ARM64 `1280×800` EL0 Parity) — Dual-Arch Universal Commercial OS

基于 Rust (`#![no_std]`, 100% Stable, `alloc`) 构建的独立 `x86_64` + **`aarch64` 双架构**（共享 `#![forbid(unsafe_code)]` `wmos-core` 核心库，**`v92.0.0` 全量补齐对标苹果最新生态的全部 7 大核心工程模块**：Sequoia 磁吸平铺预览 / Q12 Dock 悬停放大 / 24 应用分页启动台 / 灵动岛实时活动 / `300×600` `iPhone 镜像` / AirDrop 雷达 / 通用剪贴板；访达 Quick Look / 分栏视图 / 7 色标签、独立 `Passwords`（纯整数 RFC 6238 TOTP + `25×25` Wi-Fi QR）与 `Code Studio Pro` 四区 IDE；提醒事项、四合一时钟、可视化快捷指令、iPadOS 18 `Math Notes` (`Q16.16`)、Numbers CSV 与图表、Keynote/PDF 批注、时间机器层叠星空与 Freeform 无限白板；Apple Intelligence 写作工具/流光 Siri/通知摘要、照片语义搜索/`Clean Up`、CoreText 彩色 Emoji 与 4 档字重、6 枚 CoreAudio 系统声效与菜单栏 `Now Playing`；Ring-3 `AF_INET` TCP/UDP Berkeley Sockets + `epoll`/`poll`/`select` + 协作式 `pthread` 唤醒，CI 第 10 阶段实机编译跑通 `/opt/gcc/examples/posix_net_epoll.cpp`，`brew`/`open -a`/`osascript` 全量联动；ARM64 动态 `1280×800` HD VirtIO-GPU 与 EL0 `clone`/`futex`/`statx`/`AF_INET`/`epoll` SVC 追平；随 **10 阶段 QEMU CI** 校验 `h41_v92` 与 `[wmos-arm64] parity_v92` 并发布 **22 项 GitHub Release 资产**，完整继承 `v91.0.0`–`v87.0.0` 全部特性及 `WMOS-Launcher.apk v92.0.0`）。

GitHub 仓库：`https://github.com/wmsir/wmos`

---

## 文档、课程与维护规范

> **强制同步原则**：任何代码、配置、脚本或 CI 工作流变更，**必须在同一次提交中同步更新文档**，确保文档与实现 100% 一致。

- **[docs/DESIGN.md](docs/DESIGN.md)** — 完整系统架构、内存/MMIO 映射、启动时序与串口契约、硬件授权/AI 沙箱/`HTTP :8080`/OTA/Modbus/RTOS WDT/Kiosk/Ring-3 子系统设计、镜像构建及 QEMU 校验体系
- **[docs/CHANGELOG.md](docs/CHANGELOG.md)** — 版本里程碑与每次变更的代码级追踪记录
- **[docs/GNU_GCC_GUIDE.md](docs/GNU_GCC_GUIDE.md)** — 原生机上 GNU GCC/G++ 13.3.0（C11 + C++20 + `libstdc++`，`/opt/gcc` 挂载 `wmos-gnu-gcc.img`）与跨平台宿主机 `x86_64-wmos-gcc`/`g++`、`aarch64-wmos-gcc`/`g++` 交叉编译指南
- **[docs/LINUX_CHROME_MICROVM.md](docs/LINUX_CHROME_MICROVM.md)** — 硬件 VT-x / AMD-V 离线双内核 Linux Chrome MicroVM 架构、`WMFB`/`WMIN` 协议、VMware/BIOS 配置与离线磁盘镜像构建指南
- **[docs/PC_INSTALL_GUIDE.md](docs/PC_INSTALL_GUIDE.md)** — 旧 Windows PC 制作启动 U 盘（`tools/wmos_flash_usb.ps1`）、关闭 Secure Boot、`hwcheck` 体检与实机硬盘安装指南
- **[docs/ANDROID_GUIDE.md](docs/ANDROID_GUIDE.md)** — 安卓手机零 Root 安装 `WMOS-Launcher.apk` 与竖屏 iOS 18 真核启动指南
- **[docs/APPLIANCE_AND_SANDBOX.md](docs/APPLIANCE_AND_SANDBOX.md)** — 垂直行业设备 OS 商业授权与 AI Agent 安全沙箱 API / Python SDK 落地指南
- **[docs/book/README.md](docs/book/README.md)** — 11 章《从零用 Rust 写一个能控物联网与工业设备的 64 位操作系统》实战课程总目录（[第 1 章](docs/book/01-boot-and-ci.md) 至 [第 11 章](docs/book/11-appliance-license-and-ai-sandbox.md)）
- **[docs/HARDWARE_KIT.md](docs/HARDWARE_KIT.md)** — ESP32-S3 实机实验硬件套件 BOM 清单、串口/网络接线与联调说明（配套固件：[firmware/esp32_wmos_node/esp32_wmos_node.ino](firmware/esp32_wmos_node/esp32_wmos_node.ino)）
- **[docs/COMMERCIAL.md](docs/COMMERCIAL.md)** — 工业边缘控制、数字标牌终端与教学实训套件商业化落地蓝图
- **[docs/COMMERCIAL_RELEASE_GA.md](docs/COMMERCIAL_RELEASE_GA.md)** / **[docs/COMMERCIAL_READINESS_V54.md](docs/COMMERCIAL_READINESS_V54.md)** / **[docs/BEYOND_V56_PHYSICAL_FRONTIER.md](docs/BEYOND_V56_PHYSICAL_FRONTIER.md)** / **[docs/HCL.md](docs/HCL.md)** / **[docs/THIRD_PARTY_NOTICES.md](docs/THIRD_PARTY_NOTICES.md)** / **[docs/COMMERCIAL_PRODUCTS.md](docs/COMMERCIAL_PRODUCTS.md)** / **[docs/SILICON_BRINGUP_LAB.md](docs/SILICON_BRINGUP_LAB.md)** / **[docs/SECURITY_AUDIT_AND_CVE_SLA.md](docs/SECURITY_AUDIT_AND_CVE_SLA.md)** / **[docs/USER_MANUAL_ZH_EN.md](docs/USER_MANUAL_ZH_EN.md)** — Commercial GA 完整发布、v54 商业化就绪度审计、超越 v56 物理世界边界、硬件兼容、硅片老化实验室、安全审计与 CVE SLA 及中英双语手册矩阵
- **[AGENTS.md](AGENTS.md)** — 强制文档同步规则、Rust Stable `#![no_std]` 内核约束与 `.sh` 纯 LF 行尾规范

---

## 核心特性（`v92.0.0`：苹果生态全量补齐 — Sequoia 流体/镜像 + Quick Look/密码/Xcode + 数学笔记/时间机器 + Apple Intelligence/Emoji + Ring-3 `AF_INET`/`epoll` + ARM64 HD/EL0）

- **Sequoia 流体交互与连续互通（`v92.0.0` 新增，`kernel/src/gfx/{sequoia_continuity,desktop,plugin,blur,clipboard}.rs`）**：
  - 7 分区磁吸平铺预览与绿灯浮层、Q12 Dock 悬停放大（空闲严格 `1.0x`）、24 应用分页启动台与玻璃文件夹、灵动岛实时活动与 `Default`/`Dark`/`Tinted` 图标模式、`300×600` `iPhone 镜像` 悬浮窗、AirDrop 同心圆发现雷达、通用剪贴板历史及 SoftBus 编解码、脏矩形模糊/Vibrancy/HiDPI 缩放。
- **访达 Quick Look、独立 `Passwords`、Xcode 四区 IDE 与第一方套件/苹果智能（`v92.0.0` 新增）**：
  - 访达分栏视图/7 色标签/空格 Quick Look；独立 `Passwords`（RFC 6238 TOTP + `25×25` Wi-Fi QR + 弱/重复密码审计）；`Code Studio Pro` 四区 IDE；提醒事项/四合一时钟/可视化快捷指令、`Math Notes` (`Q16.16`)/Numbers CSV 与图表/Keynote/PDF 批注、时间机器层叠星空与 Freeform；8 模式 `Writing Tools`/流光 Siri/`AppIntent`+TTS/通知摘要、照片语义搜索/`Clean Up`/直方图、CoreText 彩色 Emoji 与 4 档字重、6 枚 CoreAudio 系统声效与菜单栏 `Now Playing`。
- **Ring-3 `AF_INET` TCP/UDP + `epoll` 与 ARM64 动态 `1280×800` / EL0 追平（`v92.0.0` 新增，`kernel/src/arch/syscall.rs`、`kernel/src/net/sock.rs`、`scripts/build-gnu-gcc.sh`、`kernel-aarch64/src/{gpu,ui,apps_ui,el0_live,shell_ux}.rs`、`wmos-core/src/unified_suite.rs`）**：
  - 完整 `OpenFileKind::InetSocket` 回环 TCP/UDP 与外部 IPv4 桥接、`epoll`/`poll`/`select` 与协作式 `pthread` 唤醒；Stage `[10/10]` 实机编译跑通 `/opt/gcc/examples/posix_net_epoll.cpp`（`WMOS_GNU_POSIX_NET_EPOLL_OK tcp_http=200 epoll_events=2 udp_bytes=6`）；`brew`/`open -a`/`osascript` 升级；ARM64 支持动态 `1280×800` VirtIO-GPU 切换、`wmos-core` 12/12 单测及 EL0 `clone`/`futex`/`statx`/`AF_INET`/`epoll` SVC（新增 `h41_v92` 与 `[wmos-arm64] parity_v92` 自检）。

- **Ring-3 C++20 `<filesystem>` / `<chrono>` / 定时 `futex` / `SYS_STATX` / `SYS_SELECT`（`v91.0.0`，`kernel/src/arch/syscall.rs`、`scripts/build-gnu-gcc.sh`）**：
  - 实现 256 字节 `SYS_STATX (332)`、`BlockedFutexTimed` 超时唤醒与单调时钟、`SYS_POLL` 管道就绪及 `SYS_SELECT`/`SYS_PSELECT6`；CI 第 10 阶段实机编译运行 `/opt/gcc/examples/cpp20_fs_chrono.cpp`（目录创建/遍历/重命名/删除与 `condition_variable::wait_for` 超时）。
- **零重叠接力横幅、Sequoia 访达/系统设置/磁盘工具与 ARM64 交互浮层追平（`v91.0.0` 新增，`kernel/src/gfx/{desktop,sys_overlays,apps,apple_utils}.rs`、`kernel-aarch64/src/{shell_ux,apps_ui}.rs`）**：
  - 宽屏右半终端与右下角 `苹果多端接力` 横幅留出 `10px` 零重叠纯壁纸净距；访达侧边栏新增 SF Symbols 与 `/opt/gcc`/`/ext4` 实时浏览，系统设置 7 大类目升级 `20×20` 彩色圆角 SF Symbols 徽标，Spotlight/上下文菜单/`sys_overlays` 与 ARM64 控制中心 `22px` 胶囊滑块/通知中心全线对齐苹果 Sequoia 质感（新增 `h40_v91` 与 `[wmos-arm64] overlays_v91` 自检）。

- **真 G2 连续超椭圆图标、Sequoia 磨砂废纸篓与苹果 HIG Dock / 控制中心（`v90.0.0`，`kernel/src/gfx/{icons,plugin,desktop,player}.rs`）**：
  - 全系统采用纯整数 G2 超椭圆 SDF + 顶部高光内描边 + 底部接触阴影，重绘全部 15 款核心应用与桌面图标（Finder 柔化 S 曲线、无铅笔 Sequoia Notes、无白框深石墨 Terminal、12 齿双层金属 Settings、3 层琥珀 Home、放大圆键+橙色 `=` 胶囊 Calculator、4×4 SSAA Chrome、正片叠底 Photos、拉丝铝 Macintosh HD、磨砂玻璃废纸篓）；macOS/iPadOS Dock 统一访达居左第 1 位 + 右侧废纸篓，控制中心升级高对比 SF Symbols 与 `22px` Sequoia 胶囊滑块，媒体播放器启用真 `AirPlay` 符号。
- **Kiosk/Chrome 全量分级 SF Symbols 与 ARM64 4× 超采样图标追平（`v90.0.0` 新增，`kernel/src/gfx/{kiosk,browser}.rs`、`kernel-aarch64/src/{ui,apps_ui,shell_ux}.rs`）**：
  - 彻底清除 Kiosk 与 ARM64 全部纯色圆点占位并替换为 22 枚统一矢量 `SfSymbolKind`；精修 Chrome 标签页 Favicon、`14px` 挂锁与门户徽标；ARM64 落地 `i128` G2 超椭圆 + 4×4 超采样 7 槽 HIG Dock（含 Safari 45° 四面指南针与磨砂废纸篓）及 16×16 平滑 ``（新增 `h39_v90` 与 `[wmos-arm64] icons_v90` 自检）。

- **真 Ring-3 POSIX 多线程与 `futex` 调度（`v89.0.0`，`kernel/src/arch/syscall.rs`、`kernel/src/user/futex.rs`、`scripts/build-gnu-gcc.sh`）**：
  - 实现非阻塞 `CLONE_THREAD`（最多 `32` 线程/进程、独立 `SyscallRegs`/`IA32_FS_BASE`/`FXSAVE64`、`CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID`/`CLONE_CHILD_CLEARTID`）、`FUTEX_WAIT`/`WAKE`/`REQUEUE`/`CMP_REQUEUE`、协作公平让权及单线程 `SYS_EXIT` 自动唤醒 `pthread_join`；CI 第 10 阶段实机编译并运行 C11 `pthread` 与 C++20 4 线程 `std::thread`/`std::mutex`/`std::condition_variable`/`thread_local`。
- **多块组 `16 MiB` 大文件 `ext4`、原生 C/C++20 Code Studio 与 `60/60` 桌面视觉清屏（`v89.0.0` 新增，`kernel/src/fs/{ext4,mod}.rs`、`kernel/src/gfx/{apps,desktop}.rs`、`tools/wmos_{gnu_gcc_toolchain,sdk}.py`）**：
  - `ext4` 支持跨全部块组分配回收、Depth-1 Extent 索引树（最高 `1,360` 段、`16 MiB` 单文件、`e2fsck -fn` 零错误）与满目录扩块；内置编辑器新增 C++20 语法高亮、`▶ Run F5` 实时 GNU `gcc`/`g++` 编译运行控制台及报错行号高亮跳转（新增 `h38_v89` 自检）；宽屏桌面与 Chrome 自动清屏收纳闲置底窗实现零微露净距。

- **多端口 SATA AHCI 4 盘驱动、`O(log N)` 索引 `64 KiB` 突发读 FAT32 与 4 槽热点驱动缓存（`v88.0.0`，`kernel/src/drivers/{ahci,block}.rs`、`kernel/src/fs/{fat32,mod}.rs`、`kernel/src/user/gnu_gcc.rs`）**：
  - AHCI 支持 `ahci`–`ahci3` 最多 4 块 SATA 硬盘（每槽 `64 KiB` PRDT DMA 缓冲）并打通多 SATA 盘自动挂载 `/opt/gcc`；FAT32 升级为深度 `16` / `4096` 文件 / `96 MiB` 单文件 / `128` 扇区（`64 KiB`）连续簇突发读与零堆分配 `O(log N)` 二分索引，大幅提速 C/C++ STL 头文件检索；`gnu_gcc.rs` 新增 4 槽 `<= 4 MiB` `HOT_BIN_CACHE` 缓存 `gcc`/`g++`/`as`/`ld`/`ar` 并自动绕过 `cc1`/`cc1plus`。
- **原生与跨平台 GNU `g++` 13.3.0（C++17/C++20 + `libstdc++`）、混合 C11+C++20 `make` 与桌面 `60/60` 布局打磨（`v88.0.0` 新增，`kernel/src/user/gnu_gcc.rs`、`kernel/src/shell.rs`、`kernel/src/gfx/desktop.rs`、`scripts/build-gnu-gcc.sh`、`tools/wmos_{gnu_gcc_toolchain,sdk}.py`）**：
  - Shell 原生支持 `g++`/`c++`/`x86_64-wmos-g++`（`--run`、`-std=c++17`/`c++20`、STL + `try`/`catch` 异常）及混合 C11+C++20 `make`（自动将只读 `/opt/gcc` 源文件的 `.o` 重定向至 `/tmp`，新增 `h37_v88` 自检）；`build-gnu-gcc.sh` 与 CI 第 10 阶段实机验证 `cpp20_demo.cpp` 与 `mix_proj`；`desktop.rs` 消除 `1280×800` `Media Player` 与右侧终端重叠。

- **内核 `vfork`/`posix_spawn`/`execve` ABI、`/opt/gcc` 自动挂载与原生 GNU GCC/Binutils 驱动（`v87.0.0`，`kernel/src/arch/syscall.rs`、`kernel/src/user/{elf,proc,gnu_gcc}.rs`、`kernel/src/fs/{fat32,mod}.rs`、`kernel/src/shell.rs`）**：
  - 完整实现 `SYS_VFORK`/`SYS_EXECVE`/`CLONE_VFORK`、跨进程共享 `Arc` 管道 + `O_CLOEXEC` EOF、`envp`/`AT_EXECFN`、路径 FNV-1a 唯一 `st_ino`、`/proc/self/exe` `readlink`、`chdir`/`getcwd`、`dup2`/`dup3` `fd 0/1/2` 重定向、`2 MiB` 栈与 `256 MiB` 动态 `mmap`/`brk`；FAT32 支持 12 层目录 / 2048 文件 / 64 MiB 单文件并自动挂载 `WMOSGCC` 卷至 `/opt/gcc`；Shell 接入真 `gcc`/`as`/`ld`/`ar`/`nm`/`objdump`/`strip`/`ranlib` 与 `make CC=gcc`（新增 `h36_v87` 自检）。
- **静态纯 `x86-64-v1` `musl` GNU GCC 13.3.0 工具链盘、跨平台交叉编译与 10 阶段 QEMU CI（`v87.0.0` 新增，`scripts/build-gnu-gcc.sh`、`user/exec_gcc_test.c`、`tools/wmos_gnu_gcc_toolchain.py`、`tools/wmos_sdk.py`、`docs/GNU_GCC_GUIDE.md`）**：
  - 两阶段 `musl-cross-make` 构建零动态库、零 AVX/SSE4/BMI 的静态原生 GNU GCC 13.3.0 + Binutils 2.44 工具链盘 `dist/wmos-gnu-gcc.img` 与 `dist/wmos-gnu-gcc-toolchain.tar.gz`，CI 第 10 阶段在 QEMU WMOS 内实机编译并运行 GNU C11 `-O2` 程序并发布 **22 项 Release 资产**。

- **ARM64 UEFI `BOOTAA64.EFI` 双镜像与 `wmos-core::shared_stack` 跨架构下沉（`v86.0.0`，`tools/wmos_arm64_uefi_builder.py`、`kernel-aarch64/src/{uefi_boot,vfs,net_audio}.rs`、`wmos-core/src/shared_stack.rs`）**：
  - 产出 `PE32+` `0xAA64` `.sbat` `BOOTAA64.EFI`、GPT+FAT32 `dist/wmos-arm64.img` 与 El Torito `0xEF` `dist/wmos-arm64.iso`，CI 第 9 阶段通过 `qemu-system-aarch64 -M virt` `AAVMF` 实机启动并发布 **20 项 Release 资产**；在 `#![forbid(unsafe_code)]` 下实现共享 `CoreFat32Volume`、`CoreHttpCodec` 与 `CoreMediaCodec`（PNG/WAV）接入 ARM64（新增 `[wmos-arm64] uefi_core_v86` 聚合自检）。
- **全量 GB2312 6,763 汉字 `WMFNT2` 字库、512 槽 LRU 缓存与 `/Users/wmos` 自动持久化（`v86.0.0` 新增，`tools/wmos_pack_gb2312_font.py`、`kernel/src/gfx/{font_cjk,ttf}.rs`、`kernel/src/fs/home_sync.rs`、`docs/DESIGN.md`）**：
  - 随盘内置 `/fonts/gb2312_6763.wmfnt`（459,912 字节，`16×16` 2-bit AA，O(log n) 二分检索）与 512 槽 `GlyphLruCache`；新增 `WMHOME86` 持久化清单支持 `/Users/wmos`（兼容 `/home/wmos`）跨重启同步与 Live ISO 只读横幅检测（新增 `h35_v86` 聚合自检），并全面刷新 `DESIGN.md` 第 6/7 节至 `v86.0.0`。

- **Ring-3 `FXSAVE64`/`FXRSTOR64` 隔离、共享 `musl 1.2.5` 与跨生态二进制 ABI 升级（`v85.0.0`，`kernel/src/arch/cpu.rs`、`kernel/src/user/{proc,r3sched,compat_win,pe_apk}.rs`、`scripts/build-images.sh`）**：
  - 16 字节对齐 `Ring3FxSaveArea([u8; 512])` 零内核浮点保存/恢复每进程用户态 SSE/x87 上下文；随盘内置基线 `x86-64-v1` 共享 `musl 1.2.5`（`/lib/ld-musl-x86_64.so.1` 与 `/bin/musl_dyn_app.elf`）；Win64 Wine 新增 `GS_BASE` TEB 守卫、MS-x64↔SysV 跳板与 `.pdata`/`.xdata` `UNWIND_INFO`；Android 新增二进制 `AXML`/`resources.arsc` 与 Dalvik 数组/`try_item` 异常展开。
- **裸金属 `IA32_PAT` WC 帧缓冲加速、xHCI `USBLEGSUP` 交接与三级 Hub 枚举（`v85.0.0` 新增，`kernel/src/mem/vmm.rs`、`kernel/src/gfx/fb.rs`、`kernel/src/drivers/xhci.rs`、`tools/wmos_pack_linux_fw.py`）**：
  - `IA32_PAT` (`0x277`) 将 `PA4` 编程为 `WC (0x01)` 并提供 64 字节展开 `sfence` 扫描线刷新；xHCI 在 `HCRST` 前执行 `CapID=1` `USBLEGSUP` BIOS→OS 信号量交接并支持 20-bit `Route String` 三级 USB 2.0/3.0 Hub Class (`0x09`) 级联枚举（新增 `h34_v85` 聚合自检）；`wmos_pack_linux_fw.py` 支持 `--harvest-upstream` 与 `--coverage-report`。

- **异步非阻塞现代浏览器与协议长尾（`v84.0.0`，`kernel/src/gfx/{browser,web_engine}.rs`、`kernel/src/net/cookie.rs`、`tools/wmos_chromium_bundle_mgr.py`）**：
  - 分帧 `AsyncNavJob` 非阻塞加载状态机与顶部 3px 进度条、最多 8 跳 `301/302/303/307/308` 跨域名/升级重定向、`Transfer-Encoding: chunked`、`deflate`/`zlib` 与纯整数 RFC 7932 `Brotli` (`br`) 解码、完整 RFC 6265 Cookie Jar、视口响应式 `@media`、外链 `<script src>` 以及 `chrome://linux-vm` `.wmvm` 扩展镜像包管理器。
- **跨生态桌面活窗口、Photo Booth 6 滤镜相机与 TCP `:631` IPP/2.0 打印（`v84.0.0` 新增，`kernel/src/gfx/{xplatform_win,desktop,apple_utils,sys_overlays}.rs`、`kernel/src/drivers/uvc_cam.rs`、`kernel/src/net/ipp_cups.rs`、`kernel/src/shell.rs`）**：
  - 新增 `XPlatformWindowManager` 在桌面原生渲染可交互的 Win64 Wine、Android APK 手机框与 Wayland `xdg_toplevel` 顶层窗口（支持双击 `.exe`/`.apk` 与 `wine-gui`/`apk-gui`/`wayland-win`）；新增第 7 个实用工具标签页 `Photo Booth`（6 滤镜实时预览、快门闪光与 BMP24 相册直存）；打印弹窗接入 TCP `:631` HTTP/1.1 `POST /ipp/print` 与 `/tmp/spool/cups/` 假脱机队列（新增 `h33_v84` 聚合自检）。

- **Linux `glibc`/`musl` `PT_INTERP` 动态链接、Ring-3 `vDSO`、二进制 Wayland 合成器与深度 Win64 Wine / Android ART 容器（`v83.0.0`，`kernel/src/user/{wayland_sysroot,elf,pe_apk}.rs`）**：
  - 支持 `PT_INTERP` Sysroot 共享库解析、TLS 重定位、W^X Ring-3 `linux-vdso.so.1` 页（`AT_SYSINFO_EHDR`）与真实二进制 Wayland `wl_shm`/`xdg_wm_base` 共享内存窗口合成；Win64 Wine 子系统完整实现 `GS` TEB/PEB、层级注册表、`USER32`/`GDI32` 窗口绘制与 `D3D11`/`DXGI` Q16 3D 交换链；Android 子系统升级支持 ART `.oat` 多类分派、`/dev/binder` `Parcel` IPC 与 `SurfaceFlinger` `Canvas` 抗锯齿渲染。
- **多核无锁 Epoch-RCU / `SeqLock` / `IrqWaitQueue`、双架构 `wmos-core` 24 款商业应用全量统一与微软 UEFI 第三方 CA 套件（`v83.0.0` 新增，`kernel/src/{arch/sync,fs/mod,net/mod}.rs`、`wmos-core/src/unified_suite.rs`、`kernel-aarch64/src/apps_ui.rs`、`tools/wmos_msft_uefi_ca_kit.py`）**：
  - 实现 64 字节缓存行对齐的 `RcuDomain`、`SeqLock`、`PerCpuMagazine`、64 槽无锁 RCU VFS Dentry 缓存与 MSI-X 中断驱动网络完成队列；通过 `wmos-core` 将全部 24 款商业应用跨架构统一至 `ARM64` 桌面/平板/手机三形态（新增 `h32_v83` 与 `[wmos-arm64] unified_24apps_v83` 聚合自检）；新增微软 UEFI CA `.sbat` 注入、`MSCF` `.cab` 提交档案、外部 PKCS#7 签名拼接与 TPM 2.0 `PCR0..PCR7` 校验工具。

- **裸金属 GPU 3D 着色器管线、DMA-BUF 零拷贝与 4K60 VA-API HEVC/AV1/HDR10 视频管线（`v82.0.0`，`kernel/src/drivers/virtio_gpu.rs`、`kernel/src/gfx/{compositor_v2,codec,media}.rs`）**：
  - Intel Xe GuC/RCS 与 AMD RDNA PM4 3D 命令环、Khronos SPIR-V (`0x07230203`) Q16.16 纯整数着色器编译器、64×64 瓦片 3D 卸载合成与 DMA-BUF 零拷贝表面共享；配套 QuickSync VDBOX / AMD VCN / VirtIO-Video VA-API 硬解封包、纯整数 HEVC & AV1 OBU 帧内解码与 `3840×2160` 4K `P010` HDR10 → sRGB 逐扫描线色调映射。
- **随盘内置无线固件包、零售笔记本 BIOS AML 方言、1080p 等时 UVC 摄像头与 IPP/2.0 AirPrint 免驱打印（`v82.0.0` 新增，`scripts/build-images.sh`、`kernel/src/drivers/{wifi_hw,uvc_cam}.rs`、`kernel/src/arch/aml.rs`、`kernel/src/net/ipp_cups.rs`、`kernel/src/gfx/sys_overlays.rs`）**：
  - ISO/IMG 开箱内置 `/lib/firmware/wmos-linux-fw.wmfw`（12 项 `WHENCE` 微码），支持 `CN/US/EU/JP` DFS 频谱与射频校准及 ThinkPad/Dell/HP/ASUS/MacBook DSDT `_OSI`/`_REG`/`Mutex`/`LPS0` S0ix；新增 USB 3.x 高速等时 1080p UVC 1.5 无撕裂帧重组与 RFC 8010/8011 IPP/2.0 AirPrint/CUPS 免驱 PDF 1.4 & `"RaS2"` PWG-Raster 打印系统（新增 `h31_v82` 聚合自检）。

- **双架构超大内存扩展（`x86_64` 256 GiB / `ARM64` 32 GiB）、4 GiB 动态堆与 2 GiB 分片页缓存 / 4 GiB Zswap（`v81.0.0`，`kernel/src/mem/{pmm,vmm,heap,pagecache,swap}.rs`、`kernel-aarch64/src/{mmu_live,mmu,alloc_heap}.rs`）**：
  - `x86_64` 支持 64 区段 `256 GiB` HHDM 自举高位物理内存、Order 0..9 `2 MiB` 伙伴页帧分配、VMM `2 MiB` 大页 PDE 映射与 `4 GiB` 按需自动扩容内核堆；16 分片统一页缓存自适应扩展至 `2 GiB`（64 页顺序预读），`SparseSwapTable` + `ZswapPool` 提供 `4 GiB` 稀疏内存压缩交换；原生 `ARM64` 自动解析 DTB 64 位 `/memory` 动态映射最高 `32 GiB` RAM 与 8-Arena 多区段堆（新增 `[wmos-arm64] mem_scale_v81` 聚合自检）。
- **免 VT-x 原生现代 Web 引擎与随盘开箱预置浏览器资产（`v81.0.0` 新增，`kernel/src/gfx/{web_engine,browser}.rs`、`scripts/build-images.sh`）**：
  - 无需硬件 `VT-x` 虚拟机，原生实现 Q16.16 嵌套 Flexbox/Grid/`calc()` 盒模型求解器、实时 `<script>` DOM + 内联 `WebAssembly.instantiate` 运行时、`<canvas>` WebGL-Q16 3D 深度缓冲着色器管线与 WebRTC（SDP/STUN/SRTP/SCTP DataChannel），并在 ISO/IMG 内开箱预置 `/system/browser/` 运行资产（新增 `h30_v81` 聚合自检）。

- **Linux ABI 深度扩展与 Win64 PE32+ / Android APK 跨生态容器（`v80.0.0`，`kernel/src/arch/syscall.rs`、`kernel/src/fs/procfs.rs`、`kernel/src/user/pe_apk.rs`、`kernel/src/shell.rs`）**：
  - **现代 Linux 系统调用**：补齐 `io_uring` (`425..427` SQE/CQE 共享环)、`inotify` (`294/254/255`)、`memfd_create` 文件密封、`AF_UNIX` `SCM_RIGHTS` 描述符传递、`AF_NETLINK` (`RTM_GETLINK`/`RTM_GETADDR`) 与 `eventfd2`/`signalfd4`/`timerfd`。
  - **跨生态应用沙箱**：内置 Windows PE32+ (`.exe` 重定位 + `KERNEL32`/`USER32` IAT 桥接，`pe-run`/`wine-lite`) 与 Android `.apk`/`classes.dex` Dalvik 寄存器虚拟机沙箱 (`apk-run`)。
- **真实标准互联网协议应用套件、UEFI Secure Boot Authenticode 签名与生产高可用云/NTFS 掉电硬化（`v80.0.0` 新增，`kernel/src/gfx/{apple_suite,calendar,chat}.rs`、`kernel/src/{installer,fs/fsck}.rs`、`tools/wmos_{uefi_authenticode,prod_cloud_ha,ntfs_powerloss_burnin}.py`、`deploy/docker-compose.prod.yml`）**：
  - 邮件接入 RFC 5321 ESMTP + RFC 3501 IMAP4rev1、日历接入 RFC 5545 `.ics` / RFC 4791 CalDAV、天气接入 Open-Meteo HTTPS JSON、地图接入 Q30 墨卡托 OSM XYZ 瓦片缓存、聊天支持多账号持久化离线队列；构建阶段自动对 `BOOTX64.EFI` 执行标准 PE32+ Authenticode PKCS#7 签名验签并生成 `PK/KEK/db.esl` MOK 套件；配套 SQLite-WAL 生产高可用云后台、NTFS 无损双系统缩容/BCD 一键回滚胶囊与突发掉电 JBD2 零损坏引擎（新增 `h29_v80` 聚合自检）。

- **裸金属 Intel Xe / AMD DCN 无撕裂 VSync、DP/HDMI HPD 链路训练与 Wi-Fi/BT DMA 固件栈（`v79.0.0`，`kernel/src/drivers/{virtio_gpu,edid,wifi_hw,bt}.rs`、`kernel/src/gfx/compositor_v2.rs`、`tools/wmos_pack_linux_fw.py`）**：
  - **硅片显示管线与热插拔**：Intel Gen9/Xe 与 AMD DCN 显示寄存器 HAL、三缓冲 VBlank/VSync 无撕裂翻页、`64×64` ARGB 硬件光标直通快径、DisplayPort DPCD 时钟恢复+信道均衡链路训练与 CEA-861 HPD 热插拔自适应重协商。
  - **物理无线固件 DMA 与 WPA2/WPA3 握手**：`wmos_pack_linux_fw.py` 校验 `WHENCE` 许可打包 `WMFWBND1` 固件包，内核 4 KiB 页对齐 DMA 环分片上传 `iwlwifi`/`rtw88`/`rtw89` 微码，支持 802.11ax HE 160MHz 协商、完整 WPA2-PSK/WPA3-SAE 四次 EAPOL 握手与蓝牙 HCI 补丁/mSBC 宽带语音。
- **真机笔记本 DSDT AML 动态执行、S3 显存防花屏恢复与移动 ARM64 SoC 全外设栈（`v79.0.0` 新增，`kernel/src/arch/aml.rs`、`kernel/src/drivers/acpi_ec.rs`、`kernel-aarch64/src/{dtb,gpu,virtio_blk,soc,main}.rs`）**：
  - 动态执行笔记本 DSDT `_BST`/`_PSR`/`_TMP`/`_LID`/`_PTS`/`_WAK` 控制方法，联动 256 字节 EC 寄存器、5 档迟滞风扇曲线、`_Qxx` 热键与 S3/S0ix RLE+CRC-32 显存防花屏恢复（新增 `h28_v79` 聚合自检）；原生 ARM64 新增 Snapdragon/Dimensity/RK3588 FDT 探测、MIPI-DSI DCS、Goodix/FocalTech 10 点电容触控、SDHCI ADMA2 + UFS UPIU 闪存、PMIC USB-PD 电量计与 5G QMI 基带（新增 `[wmos-arm64] mobile_soc_v79` 聚合自检）。

- **现代浏览器深度兼容与离线真 Chromium 构建器（`v78.0.0`，`kernel/src/gfx/{webp_gbk,svg,web_engine,browser}.rs`、`tools/wmos_build_chromium_vm.py`）**：
  - **WebP、内联 SVG 与 GBK/GB18030 转码**：纯整数 RFC 9649 `VP8L` 无损 + RFC 6386 `VP8` 关键帧 WebP 解码、内联 `<svg>` 与 `data:image/svg+xml` 8 位直通 Alpha 光栅化、9,098 字 `GB2312/GBK/GB18030 → UTF-8` 自动检测转码。
  - **Blink 级 CSS、SPA Web APIs 与 HTML5 音视频**：支持 CSS 变量 `var(--*)`、`position: sticky/fixed/absolute`、`z_index` 层叠、`:hover`/`:nth-child`/`::before`/`::after`、`box-shadow` 与渐变，内置 `MutationObserver`、`IntersectionObserver`、`IndexedDB`、RFC 6455 `WebSocket` 与 HTML5 `<video>`/`<audio>` 网页内联交互播放器，配套离线 Linux Chromium MicroVM 一键构建器。
- **1080p 低内存流式视频、无损 FLAC 与 12 款真机 HDA 声卡/蓝牙 A2DP 矩阵（`v78.0.0` 新增，`kernel/src/gfx/{media,player}.rs`、`kernel/src/drivers/{audio,coreaudio}.rs`）**：
  - 8 槽复用 `1920×1080` `VideoStreamRing` 低内存滑动窗口播放、零插件纯 Rust RFC 9639 `.flac` 无损音频编解码与零盘 EBML `.mkv`/`.webm` 容器解析；内置 Realtek `ALC256..1220`/Cirrus/Conexant/HDMI HDA EAPD 解静音矩阵、3.5mm `Jack Sense` 自动热切、USB Audio 1ms 同步分包与蓝牙 A2DP `0x9C` SBC 帧编码（新增 `h27_v78` 聚合自检）。

- **真实谷歌 Chrome 网页 2D 渲染、PNG 透明混合与界面净化（`v77.0.0`，`kernel/src/gfx/{png,web_engine,browser}.rs`）**：
  - **彻底清除网页杂项与黑底伪影**：移除网页顶部 `TLS 1.3 TOFU` 调试框（改为点击地址栏安全锁弹出证书浮层）与每张 `<img>` 下方内联 `设为桌面壁纸` 按钮/原始 URL（改为右键图片上下文菜单）；升级 `png.rs` 完整保留 ColorType `0/2/3+tRNS/4/6` 8 位 Alpha 通道与盒式抗锯齿下采样，透明头像/图标在 `#FFFFFF` 白底网页实时 Alpha 混合零黑框。
  - **Chrome 级 2D CSS 排版**：外网页面默认 `#FFFFFF` 白底画布（自动继承页面 `body` 配色），解析 `<style>` 与外链 `<link rel="stylesheet">`，裁剪 `display: none`/隐藏节点，支持水平导航栏 `NavRow`、并排搜索表单 `FormRow`、行内混排 `RichLine`、多列卡片网格 `CardGrid`、HTML 表格、24 图并发缓存与 GZIP 自动解压（CI 新增 `chrome-preview.png` 网页渲染实拍验证）。
- **开箱内置 MP3 音乐与高清电影 MP4 视频及 0 盘 Live ISO 支持（`v77.0.0` 新增，`boot/limine.conf`、`scripts/build-images.sh`、`kernel/src/gfx/{media,player}.rs`、`kernel/src/{main,installer}.rs`）**：
  - 彻底移除 `testsrc2`/`smptebars` 彩条，使用高清摄影母片合成 Ken Burns 运动电影 `demo_h264.mp4`/`clip_mjpeg.mp4`（均带立体声 MP3 音轨）与多和弦立体声 `music.mp3`/`aurora_chill.mp3`，经 Limine 引导模块直写 RAMFS `/bin/`、`/home/wmos/Music/` 与 `/home/wmos/Videos/`；`media.rs` 补齐 MP4 内嵌 MP3 音轨解码，`player.rs` 支持开箱自动加载播放。
- **全系统粗糙/低清图片彻底清零（`v77.0.0` 新增，`kernel/assets/`、`kernel/src/gfx/{wallpaper,apple_utils,apps,desktop,image_editor}.rs`）**：
  - 永久删除 8 位颗粒感 `cupertino_photo.png`、色带失真 `ocean_wave.gif` 以及 320×180 `*.bmp` 与 `paint.bmp`，`/home/wmos/Pictures/` 仅保留 6 张 4K/1080p 真实摄影母片并重制 ARM64 高清母片（新增 `h26_v77` 聚合自检）。

- **Wave 3 实体机硬件日用、多屏 HiDPI、外设即插即用与现代云/Web 生态（`v76.0.0`，`kernel/src/drivers/{wifi_hw,bt,edid,i2c_hid,acpi_ec,xhci,uvc_cam,coreaudio}.rs`、`kernel/src/gfx/{compositor_v2,web_engine,browser}.rs`、`kernel/src/net/cloud.rs`、`kernel/src/pkg/mod.rs`）**：
  - **Wi-Fi WPA3 加密配网与蓝牙 SSP/A2DP（`wifi_hw.rs`、`bt.rs`）**：802.11 Beacon/WPA3-SAE/Wi-Fi 6 扫描、PBKDF2+Encrypt-then-MAC 零明文加密配置自动重连、`iwlwifi` TLV/`rtw88` DMA 固件验签；蓝牙 HCI Inquiry/EIR、SSP 6 位数字配对、设备绑定与 A2DP SBC 码流协商。
  - **多显示器独立 Retina HiDPI、精密多指触控板与合盖休眠（`edid.rs`、`i2c_hid.rs`、`acpi_ec.rs`、`compositor_v2.rs`）**：4 屏扩展/镜像拓扑与每屏 1×/1.5×/2× 缩放、I2C-HID Q8 双指惯性滚动/防掌心误触/捏合/三指四指手势、ACPI EC 电池续航估算/合盖 S3-S0ix 休眠恢复与感知 PWM 背光曲线。
  - **USB 热插拔挂载、UVC 拍照、多声卡热切换与现代 Web/E2EE 云同步/签名商店（`xhci.rs`、`uvc_cam.rs`、`coreaudio.rs`、`web_engine.rs`、`browser.rs`、`cloud.rs`、`pkg/mod.rs`）**：xHCI PSC 热插拔探测 FAT32/exFAT/ext4 自动挂载 `/Volumes/<Label>` 与 SCSI 安全弹出、UVC Photo Booth BMP24 拍照、CoreAudio 5 端点交叉淡入热切换与麦克风录音环；Web Engine v7 CSS Grid/DOM 冒泡/`localStorage`/重度 SPA 一键切 Linux Chrome MicroVM、7 域 `WMOS-SYNC2:` E2EE 增量同步、Ed25519 签名商店拓扑依赖解析与原子升级回滚（新增 `h25_v76` 聚合自检）。

- **Wave 2 原生 ARM64 全功能与中文体验追平（`v75.0.0`，`kernel-aarch64/src/{cjk_ime,apps_ui,shell_ux,net_audio,gpu,soc,ui,main}.rs`）**：
  - **689 字抗锯齿中文字库、拼音/小鹤双拼 IME 与触控软键盘（`cjk_ime.rs`、`ui.rs`）**：零分配 12×12 真实宋体抗锯齿中文字库（`.rodata` 18.8 KiB）、中英双语切换、接入 `wmos_core::pinyin_ime` 的 146 词组 + 249 音节 + 小鹤双拼 + 用户词频自学习与 5 布局液态玻璃触控软键盘。
  - **10 款完整原生 ARM64 液态玻璃应用（`apps_ui.rs`）**：桌面/平板/手机三形态全面升级计算器（`i128` 定点+历史纸带）、日历与 4 城世界时钟、VFS Markdown 备忘录、6 栏系统设置、Safari 浏览器与 16 频段频谱音乐播放器。
  - **多点触控手势、系统浮层、ARM64 网络/音频与 HiDPI/功耗遥测（`shell_ux.rs`、`net_audio.rs`、`gpu.rs`、`soc.rs`、`main.rs`）**：9 类触控手势、控制中心/Spotlight 实时计算器/通知中心/应用切换器、基于 `wmos_core::net_proto` 的 IPv4/DNS/TCP/HTTP 1.1 网络栈、48 kHz 纯整数 PCM 音频混音器、4 档 DTB/Retina HiDPI 缩放、DVFS 功耗档位与顶栏电池胶囊（新增 `[wmos-arm64] parity_v75` 聚合自检）。

- **Wave 1 苹果日常桌面交互、10 项原生套件与系统浮层全面补齐（`v74.0.0`，`kernel/src/gfx/{clipboard,ui,desktop,apple_suite,apple_utils,sys_overlays,richtext,ime,icons,apps,plugin}.rs`）**：
  - **Sequoia 窗口平铺、跨窗口拖放与 20 槽富剪贴板（`clipboard.rs`、`ui.rs`、`desktop.rs`）**：支持文本/图片/文件路径 20 槽保固定剪贴板历史（`Ctrl+Shift+V`）、Sequoia 7 区磁吸平铺 + 绿灯平铺弹层 + 窗口标签合并、跨窗口文件拖放（访达/桌面直拖文本编辑器/画板/终端/邮件附件/废纸篓）、`Cmd+Shift+5` BMP24 截屏 & RLE 录屏闭环、4 角可配置热角、动态应用菜单栏与多用户锁屏头像切换。
  - **苹果 10 项原生日常套件与实用工具（`apple_suite.rs`、`apple_utils.rs`）**：新增交互式 **邮件（Mail）**（RFC 5322 + `.mbox`）、**通讯录（Contacts）**（vCard 3.0）、**天气（Weather）**（实时定位 + 7 日温差条）、**地图（Maps）**（纯整数矢量瓦片 + POI 与路线规划）、**照片库（Photos）**、**预览/原生 PDF 1.4 阅读标注器（Preview）**、**WAV 语音备忘录（Voice Memos）**、**磁盘工具 GUI（`fsck`）**、**归档工具（`.tar`/`.gz`/`.zip`）** 与 **时间机器 GUI（SHA-256 快照恢复）**，并与访达双击及设置中心深度打通。
  - **32 枚彩色 Emoji、拼音输入法 Pro 与系统浮层（`richtext.rs`、`ime.rs`、`sys_overlays.rs`、`icons.rs`）**：新增 32 枚纯整数彩色 Emoji 选择器、240+ 多音节词组+自学习用户词库+小鹤双拼+智能标点输入法 Pro、打印/另存 PDF 1.4 对话框、局域网 AirDrop 雷达互传、分应用混音器与纯整数 PCM 提示音合成及 12 枚新 SDF 套件图标（新增 `h24_v74` 聚合自检）。

- **Apple 发布级 Studio 壁纸母版、4× 精修图标与交互体验全面升级（`v73.0.0`，`kernel/assets/*.jpg`、`kernel/src/gfx/{fb,icons,wallpaper,kiosk,player,plugin,ui,desktop,apps}.rs`、`kernel-aarch64/src/{font_aa,icons,ui,apps_ui,main}.rs`）**：
  - **Studio 壁纸母版与防色带管线**：重制 4 幅无星空噪点、顶底对比均衡的 Baseline `SOF0` `4:4:4` JPEG 母版（`sequoia_4k.jpg` `3840×2160`、`ios18_silk.jpg` `1920×1200` 及 ARM64 双壁纸 `640×480`），iOS 竖屏启动默认启用流光丝绸壁纸；新增二次方保护暗角、`Sequoia Nocturne` 专辑缩略图缓存、Bayer 抖动渐变与 Mesh Aurora 预设；Kiosk 消除透污杂线，影音播放器升级统一分段控件与标准省略号。
  - **48 槽预乘图标缓存与全套图标 4× 像素打磨**：48 槽锁外预乘 Alpha 图标缓存确保 Dock 缩放与启动台零卡顿；逐项精修 `Calendar`/`Calculator`/`Terminal`/`Finder`/`Home`/`iOS Files`/`Settings` 等全部应用与套件图标，桌面角标缩为 `10×10` 磨砂圆角徽标；新增扩展名感知文件类型 SDF 图标（Code/Media/Archive/Config/Text）、5 项 SF 微图标与 3 层柔和焦点光环 `draw_focus_ring_aa`。
  - **连续抛物线 Dock、双栏 Spotlight、控制中心 Pro 与桌面微交互**：macOS Dock 支持像素级连续抛物线放大波、动态宽扩张、按压微缩、6 帧启动弹跳与统一磨砂白圆点；桌面新增橡皮筋多选框、图标悬停胶囊、拖拽虚影与 TrueType 阴影标签；Spotlight 升级双栏布局（内置纯整数实时计算器、模糊排序、微图标与右侧 Quick-Look 预览）；控制中心新增真屏幕暖光 Night Shift、真实静音弹窗的 Focus/DND、6 色块内联壁纸切换条并全面 TrueType 化；苹果菜单新增液态玻璃「关于本机」弹窗；设置显示页升级 Hero 预览与 `48px` 圆角壁纸画廊。
  - **原生 ARM64 苹果硅片级对齐**：三预设多壁纸（`sequoia`/`silk`/`gradient`）与三套曲角高光液态玻璃主题（`dark`/`light`/`vibrant`）、零分配平滑抗锯齿字体与矢量时钟、1.5px SDF AA 全套图标精修、修复圆角溢色并补齐终端历史回溯与实时日志（新增 `h23_v73` 与 `[wmos-arm64] glass_v73` 聚合自检）。

- **macOS & Linux 全面兼容命令行引擎（`v72.0.0`，`kernel/src/shell_compat/{mod,parser,text_utils,fs_utils,linux_sys,macos_cli}.rs`、`kernel/src/shell.rs`、`kernel-aarch64/src/{vfs,shell_compat,main}.rs`）**：
  - **POSIX / Bash / Zsh 完整语法与 Emacs Readline（`parser.rs`、`shell.rs`）**：支持 `;` / `&&` / `||` / `|` / `!`、`>` / `>>` / `2>` / `2>&1` / `&>` / `<` / `<<<`（含 `/dev/null`）、单双引号与转义、`{a,b}`/`{1..5}` 花括号展开、`~`、`$VAR`/`${VAR:-def}`/`${#VAR}`/`$?`/`$0..$9`、纯整数 `$((expr))`、`$(cmd)`/反引号、跨全 VFS 通配符展开、`if`/`for`/`while`/`until`/`case`、`test`/`[`/`[[`、`source`/`.`/`sh`/`bash`/`zsh` 脚本运行、`pushd`/`popd`/`dirs`/`cd -`/`type`/`whereis`/`set`/`umask`/`ulimit` 与 `!!`/`!n` 历史展开；终端补齐 Emacs/macOS Readline 快捷键（`Ctrl+K/U/W/Y/R/B/F/P/N/D/T` 含 `Ctrl+R` 反向搜索）与 353 条命令+全路径多词 Tab 补全。
  - **83 项 POSIX 文本/哈希/数学/JSON/压缩归档与文件系统工具（`text_utils.rs`、`fs_utils.rs`）**：完整实现 `sed`、`awk`、纯整数正则 `grep`/`egrep`/`fgrep`、LCS `diff -u`、`cut`/`tr`/`sort`/`uniq`/`comm`/`paste`/`tee`/`xargs`/`printf`/`cat`/`head`/`tail`/`wc`/`tac`/`rev`/`nl`/`fold`/`column`/`seq`/`shuf`/`strings`/`hexdump`/`xxd`/`od`、`base64`（`-d`/`-D`）、`md5sum`/`md5`/`sha1sum`/`sha256sum`/`sha512sum`/`shasum`/`cksum`、`expr`/`bc`/`factor`、零浮点 `jq`、真实 USTAR `tar` + 动态哈夫曼 `gzip`/`gunzip`/`zcat` + PKZIP `zip`/`unzip` + `dd`；文件系统补齐持久化符号链接表（`ln -s`/`readlink -f`）、`xattr`/`chflags`（`hidden`/`uchg`）、`ls -laRhtS`/`find`/`du`/`df`/GNU&BSD `stat`/魔数 `file`/`tree`/`cp -r`/`mv`/`rm -rf`/`chmod`/`chown`/`mount`/`ditto`。
  - **Linux Systemd/iproute2/多发行版包管理与 macOS Sequoia CLI（`linux_sys.rs`、`macos_cli.rs`）**：全局 `ServiceSupervisor` 驱动 9 项 WMOS 守护进程，统一赋能 Linux `systemctl`/`service`/`journalctl` 与 macOS `launchctl`；实现 `uname`/`nproc`/`arch`/`getconf`/`dmesg`/`lsb_release`/`hostnamectl`/`timedatectl`/`date +FORMAT`/`cal`/`free`/`vmstat`/`lsblk`/`blkid`/`fdisk`/`lsmod`/`sysctl`/`id`/`who`/`ps`/`pgrep`/`pkill`/`killall`/`top`/`ip`/`ss`/`netstat`/`route`/`arp`/`dig`/`host`/`traceroute`/`wget`/`nc`/`nmcli`/`iwconfig`/`pacman`/`dnf`/`yum`/`apk`，以及 macOS `sw_vers`/`system_profiler`/`ioreg`/`vm_stat`/`lsof`/`defaults`/`diskutil`/`scutil`/`networksetup`/`dscacheutil`/`pmset`/`mdfind`/`mdls`/`tmutil`/`say`/`softwareupdate`/`csrutil`/`spctl`/`plutil`/`xcode-select`/`caffeinate`/`screencapture`/`open`/`osascript`/`brew`/`hdiutil`。
  - **原生 ARM64 Mac + Linux POSIX Shell（`kernel-aarch64/src/shell_compat.rs`）**：同步在 ARM64 内核落地 5,011 行 AST Shell 解析器与 60+ 真实 Linux/macOS 命令（零回归保留全部 38 项 `[wmos-arm64]` 串口与硬件契约，新增 `h22_v72` 与 `[wmos-arm64] shell_compat_v72` 聚合自检）。

- **纯整数解析 SDF 图标管线与双架构全套苹果图标重绘（`v71.0.0`，`fb.rs`、`icons.rs`、`plugin.rs`、`desktop.rs`、`kernel-aarch64/src/{icons,ui,apps_ui,main}.rs`）**：
  - **256 级解析 SDF 与 Apple 3 层光照底座（`fb.rs`）**：`draw_line_aa` 全面升级为 256 级解析 SDF，新增胶囊段、圆弧、椭圆、偏心 3D 球、圆角三角、透视四边形、单遍二次贝塞尔与 `fill_squircle_apple_base()`（4 层接地投影 + 顶部玻璃圆穹高光 + 方向性弧形 1px 亮环与底边暗倒角），深色图标在深色 Dock 玻璃上轮廓锐利。
  - **13 款系统应用与桌面/套件图标全面苹果化（`icons.rs`）**：重绘 Hermite S 型鼻梁访达与露纸 iOS 文件、拉丝铝外框终端、发光 ECG 监视器、立体多段铅笔文本编辑器、4×4 立体球形键帽计算器、肾形调色盘+立体画笔画板、交叠投影 `'A'` 应用商店、12 齿 3 辐机加工齿轮设置、3 层半透琥珀屋顶家庭、3D 蓝球浏览器、翠绿对话气泡信息、珊瑚红粉倾斜双音符音乐与加大加粗日历；桌面升级 3D 透视 Macintosh HD、8 瓣叠底照片花朵与无红点满/空拟物金属网废纸篓，微图标升级 14×16 抗锯齿苹果徽标、3 弧圆端 Wi-Fi、光学居中播放三角与控制中心矢量图腾。
  - **ARM64 统一零堆分配苹果图标引擎（`kernel-aarch64/src/icons.rs`）**：统一 `ui.rs` 与 `apps_ui.rs` 全部 9 款参数化应用图标（含 24 刻度 Safari 指南针与 12 齿设置齿轮）及 5 项微图标，删除 778 行冗余代码（新增 `h21_v71` 与 `[wmos-arm64] icons_v71` 聚合自检）。

- **双架构系统默认内置文本编辑器 Pro（`v70.0.0`，`apps.rs`、`keyboard.rs`、`shell.rs`、`desktop.rs`、`plugin.rs`、`kernel-aarch64/src/{apps_ui,main}.rs`）**：
  - **多标签、真选区与完整文件流（`apps.rs`）**：内置默认文本编辑器（`TextEdit` / `文本编辑器`）升级为最多 6 标签多文档工作区（`Ctrl+T`/`Ctrl+W`、脏标点、单标签关闭）；支持鼠标左键拖拽框选、双击选词与 `Shift+方向键/Home/End` 局部选区（完整接入复制/剪切/粘贴/替换与 `B`/`` ` `` 格式包裹）；新增真正的文件选择器浮层（`Ctrl+O` / `[Open]` 浏览 RAMFS 与 `/disk/`）及内联 `SaveAs` 另存为路径输入条。
  - **9 类语言语法高亮与专业编辑增强（`apps.rs`）**：纯整数自动识别并着色 `Plain` / `Markdown` / `Rust` / `C` / `JavaScript` / `Python` / `Config` / `Html` / `Shell`（适配浅/深双主题），补齐 `Ctrl+G` 跳转行、`Wrap` 自动换行切换、`Ctrl+/` 注释切换、`Dup` 复制当前行与 3 档字号缩放，状态栏实时显示行列、字数、选区与编码/语言。
  - **终端直达命令与原生 ARM64 编辑器（`keyboard.rs`、`shell.rs`、`desktop.rs`、`kernel-aarch64/src/{apps_ui,main}.rs`）**：PS/2 与 USB HID 完整解码 6 项 `Shift+导航` 选区键；终端新增 **`edit` / `nano` / `vi` / `textedit` / `notepad`** 顶层命令并支持 19 类文本/代码/配置扩展名（含 `.ts`）一键用文本编辑器打开；ARM64 同步新增零分配 `.bss` 缓冲的 `ArmActiveApp::TextEditor` 与 `edit`/`nano`/`editor`/`ui editor` 实时 VFS 读写命令（新增 `h20_v70` 与 `[wmos-arm64] editor_v70` 聚合自检）。

- **全套 12 款默认内置应用 Apple Pro 升级（`v69.0.0`，`calendar.rs`、`apps.rs`、`browser.rs`、`chat.rs`、`player.rs`、`image_editor.rs`、`desktop.rs`、`kernel-aarch64/src/apps_ui.rs`）**：
  - **日历、时钟与提醒事项 Pro（`calendar.rs`）**：分段 **`Month` / `Week` / `Day` / `Clock`** 四视图、定时日程智能输入解析（`09:30` / `14:00-15:30 !2`）、4 色分类与日/周/月自动滚推重复、周/日视图苹果红实时当前时间线与方向键/`T` 日期导航、**`Day`/`Today`/`Sched`/`All`/`Done` 智能提醒列表**与内联编辑，以及完整苹果时钟套件（AA 进度环专注计时器、100 Hz PIT 计次秒表与 5 城世界时钟）。
  - **六大生产力内置应用 Pro（`apps.rs`）**：计算器升级 `i128` 9 位纯整数定点小数 + `Basic | Sci | Prog` 模式 + 16 条可点击历史纸带；备忘录新增可折叠 `[Notes]` 侧栏、Markdown 格式条、可点击勾选清单、查找替换（`Ctrl+H`）与未保存保护；访达新增列排序、`Space`/`[Info]` Quick Look 简介面板与 `Ctrl+C/X/V/D/N`/`F2`/`Delete` 快捷键；系统设置新增侧栏搜索、内联 `Hostname`/`DNS`/`Renew DHCP`、存储分类条与滚动；应用商店新增实时搜索/分类胶囊/Ed25519 详情信任页；家庭新增 HomeKit 场景栏、房间过滤、传感器瓦片与亮度/空调控制。
  - **四大媒体与通讯默认应用 Pro（`browser.rs`、`chat.rs`、`player.rs`、`image_editor.rs`）**：浏览器新增书签/历史/下载侧栏、单页 `75%–150%` 缩放、`Aa` 四主题阅读器弹层、6 标签/固定标签/恢复关闭标签；信息新增会话消息搜索、置顶会话、Apple Tapback 反应、引用回复与 `Delivered`/`Read HH:MM` 回执；音乐/照片新增 `Up Next` 队列、`Bars`/`Mirror`/`Peak`/`Vinyl` 四模式频谱、`Mini` 迷你播放器、照片 `i` EXIF/缩放/幻灯片间隔与收藏红心；修图新增无损 6 档苹果滤镜 + `Compare`、比例裁剪 + 三分线、64 柱直方图 + 一键 `Auto` 增强与 `Arrow`/`Text` 标注工具。
  - **实时活动监视器 Pro 与 ARM64 同步精修（`desktop.rs`、`kernel-aarch64/src/apps_ui.rs`）**：升级 `CPU | Memory | Disk | Network` 四标签活动监视器（48 采样滚动折线图、Ring-3 + Ring-0 实时合并进程表、安全 `Force Quit` 与内核任务保护），严格基于 `wants_keyboard()` 路由键入与拼音且不抢占终端；ARM64 同步升级 `SysMon` 与 `Files` 列头斑马纹（新增 `h19_v69` 聚合自检）。

- **全线日常应用与交互面苹果 Golden Master 精修（`v68.0.0`，`browser.rs`、`chat.rs`、`calendar.rs`、`image_editor.rs`、`vkb.rs`、`oobe.rs`、`icons.rs`、`kiosk.rs`、`player.rs`、`keyboard.rs`、`plugin.rs`、`desktop.rs`、`apps.rs`、`kernel-aarch64/src/{ui,apps_ui}.rs`）**：
  - **七大日常应用与输入面全面升级**：Browser、Chat、Calendar、Paint、IoT Hub（Apple HomeKit 卡片+拨片）、触控键盘 VKB、中英双语 OOBE 向导与壳感知拼音浮窗全面升级 TrueType 排版、浅/深色全主题适配、悬浮滚动条与悬停高亮；同步根除 `chat.rs` 中文 UTF-8 切片 Panic 隐患与 `calendar.rs` 浅色输入框黑底黑字缺陷。
  - **全局苹果快捷键与系统微交互闭环**：`keyboard.rs` 新增 `CtrlTab`/`PageUp`/`PageDown` 与右 Ctrl/Alt，全局打通 `Ctrl+W`/`Ctrl+M`/`Ctrl+H`/`Ctrl+N`/`Ctrl+Tab`/`PageUp`/`PageDown`；覆盖 `2..=12` 全部应用悬停与移出自动清理、全局 `CursorStyle::IBeam` 文本光标、Terminal 圆角滚动条与 Finder/TextEdit/App Store/IoT 滚动条点击拖拽。
  - **五屏像素级微瑕清零**：修复日历图标 `▪DEC▪` 白点并新增 iOS 珠光蓝文件夹图标；iPadOS 接力 Toast 改置顶中横幅彻底避让分屏影音栏并抬高 Dock 间距；iOS 首屏去重呈对称 3×3 网格并统一 `96%` 电量与实时曲目；Kiosk 右卡补齐 2×2 能力矩阵消除留白并修正单复数；ARM64 重绘锐利 `V`/`v` 字形、UTF-8 宽度对齐、居中标题与单 Terminal 活跃点（新增 `h18_v68` 聚合自检）。

- **苹果 HIG 视觉与微交互全栈精修（`v67.0.0`，`fb.rs`、`ui.rs`、`icons.rs`、`kiosk.rs`、`plugin.rs`、`player.rs`、`desktop.rs`、`apps.rs`、`kernel-aarch64/src/{ui,apps_ui}.rs`）**：
  - **Liquid Glass 原语、Sequoia 窗口与情景光标**：全套圆角放宽至 `48px` 并升级弧形顶角高光，新增悬浮胶囊滚动条、拨片开关、圆柄滑块与尖角提示；活跃窗体分层 Z 深度投影、交通灯悬停 `×`/`−`/`+` 符号、双击标题栏最大化/还原、拖拽最大化窗体自动还原、8 向四边/四角缩放配 7 态情景光标、拖边毛玻璃吸附预览与松手吸附、`Alt+Tab` 居中毛玻璃应用切换 HUD 及 7 槽双语悬停滑切菜单（`Apple | App | File | Edit | View | Window | UI`）。
  - **iPadOS 18、iOS 18、Kiosk 与 Media Player 消费级精修**：iPadOS 切至无边框圆角分屏窗格 + 居中 `•••` 多任务胶囊 + 中轴分屏条实时拖拽与毛玻璃台前调度预览；iOS 18 升级纯黑无边灵动岛、去硬件调试字样的 `r=22` 液态玻璃交互小组件（音乐直控播放/切歌）、自动隐藏桌面光标与 13 图标首屏网格；Kiosk 重做为摄影壁纸衬底的双栏液态玻璃商用看板；Media Player 彻底消除 3× 重复状态标签与粗重色块，通知 Toast 匹配真实应用图标且永不遮挡标题栏。
  - **五大内置应用与 ARM64 零分配真毛玻璃桌面**：Calculator 聚焦即键入并带橙白当前运算符高亮；Finder 新增可点击路径面包屑、前进/后退历史、底部状态栏与专属右键菜单；Settings 启用苹果拨片开关与可拖拽滑块；Activity Monitor 升级 2×2 Bento 卡片；ARM64 桌面新增 `.bss` 两遍可分离毛玻璃模糊与 `n=4` 超椭圆 Dock 图标，消除灰框盒、`[...]` 方括号、标题栏圆角溢出与 `Heap 1%` 底轨缺失（新增 `h17_v67` 聚合自检）。

- **全栈活接线与日常桌面体验精修（`v66.0.0`，`microvm_nat.rs`、`chrome_microvm.rs`、`net/mod.rs`、`browser.rs`、`shortcuts.rs`、`apps.rs`、`player.rs`、`desktop.rs`、`wallpaper.rs`、`png.rs`、`gif.rs`、`oobe.rs`、`kernel-aarch64/src/{ui,apps_ui,vfs,main}.rs`）**：
  - **开机网络偏好与 MicroVM NAT 实时遥测**：启动阶段优先加载 `/disk/wmos-prefs.cfg` 执行 `net::apply_persisted_net_prefs()`（支持开机跳过自动 DHCP、自定义 DNS 覆盖及动态 `prefs.hostname` 解析与 Shell `hostname`/`uname`/`neofetch`/`backup` 联动）；`MicroVmNat` 新增实时流量统计 `NatStats` 与非网关外部 UDP 宿主代理，rootfs 会话默认遵守 `prefs.microvm_ram_mib`；Browser `Linux` 工具栏新增 `Stop MicroVM`、可点击循环 `RAM 256M/512M/1024M` 与实时 `NAT 10.0.20.2` 遥测徽章，`microvm status` 同步输出 `nat_tx`/`nat_rx`/`nat_dns`/`nat_tcp`。
  - **Signed `.wapp` 全桌面贯通与交互打磨**：Finder 双击/回车 `.wapp` 直接校验签名安装，补全方向键/回车/退格导航与 `/` 实时文件名过滤；App Store 支持一键 `[+DT]`/`[ON DT]` 钉选至桌面并同步接入 Launchpad/Spotlight 搜索启动；Settings 新增 `Auto-DHCP`、`MicroVM RAM` 切换及 `Update` 页可点击 `Confirm Slot`/`Rollback` 按钮；Media Player 与 Control Center 音量持久化并支持进度条/音量条连续左键拖拽。
  - **全格式盒式降采样、OOBE 同步与 ARM64 实景实时桌面**：`BoxRowAccum` 将 `PNG`/`GIF`/`BMP`/`PPM`/`TGA` 全线升级为抗锯齿区域平均降采样；OOBE 与 `prefs.rs` 双向同步；ARM64 全形态（Desktop/iPadOS Tablet/iOS Phone）统一渲染 `.bss` 缓存的实景摄影壁纸，并以真实 `MIDR_EL1` CPU 型号、堆/VFS/MMU 实时遥测及真实 `vfs::list_entries_copy()` 文件列表替代静态占位数据（新增 `h16_v66` 聚合自检）。

- **全栈工作室级光学摄影壁纸、相片与内核高画质图像管线（`v65.0.0` 新增，`kernel/assets/*`、`jpeg.rs`、`fb.rs`、`wallpaper.rs`、`apps.rs`、`kernel-aarch64/src/ui.rs`、`scripts/build-images.sh`）**：
  - **100% 真光学摄影零放大**：全部内置壁纸、`/home/wmos/Pictures/`（`.jpg`/`.png`/`.gif`/`.bmp`）、`/disk/Media/`（`photo_pro.webp`/`prog_photo.jpg`）与双 MP3 专辑封面（`640×640`）均升级为 9MP–36MP CC0 / NASA Public Domain 真实单反与韦伯望远镜超采样母版（`3840×2160` 4K UHD + 5 幅 `1920×1080`/`1920×1200` `4:4:4` 摄影），彻底移除 `320×200` 卡通山脊与 FFmpeg 彩条相片。
  - **内核 JPEG 与合成器画质精修**：`jpeg.rs` 升级流式 MCU 区域盒式平均降采样与 Q8 双线性色度插值；`fb.rs` 启用 4×4 子 LSB `BAYER4_Q16` 有序抖动消除天空色带；`wallpaper.rs` 提高竖屏分辨率保底并在 Settings 壁纸图库渲染真实摄影缩略图；`kernel-aarch64/src/ui.rs` 新增零分配 `#![no_std]` Baseline SOF0 JPEG 解码器直接渲染 `640×480` 实景摄影桌面。

- **商业化基础核心三线补齐（`v64.0.0` 新增，`microvm_nat.rs`、`prefs.rs`、`pkg/store_live.rs`、`desktop.rs`、`apps.rs`、`crash.rs`）**：
  - **MicroVM VirtIO-Net 虚拟 NAT 网关（`microvm_nat.rs`、`net/tcp.rs`、`microvm_dev.rs`、`chrome_microvm.rs`、`tools/wmos_build_linux_chrome_disk.sh`）**：纯整数实现 `10.0.20.1/24` <-> `10.0.20.2/24` 虚拟网关（ARP/DHCP/ICMP/UDP DNS + `wmos.local`/TCP NAT `MAX_NAT_TCP=16` + 本地 `10.0.20.1:80` 与外部 `NatTcpSocket` 宿主代理）、自动打包 `virtio_net.ko` 与 `eth0` 初始化、修复实时 `microvm status` `exits` 计数，并通过 CI Stage `[6e/6]` 端到端客户机 DNS+TCP 实测（`net_nat ok`）。
  - **持久化偏好、液态玻璃右键菜单与全能文件关联（`prefs.rs`、`desktop.rs`、`browser.rs`、`shell.rs`）**：新增 `/disk/wmos-prefs.cfg` 与 `prefs [show|set|reset|selftest]` 跨冷重启恢复主题/语言/音量/主机名/DNS；桌面接入 MicroVM 新帧实时重绘、桌面 5 项与应用 4 项液态玻璃右键菜单（Chrome Linux 模式直通右键事件）及 Finder 文本/图片/影音/网页通用关联打开。
  - **实时 Ed25519 签名 `.wapp` 应用商店与 Settings `Update` 标签页（`pkg/store_live.rs`、`arch/crash.rs`、`gfx/apps.rs`）**：内置 6 款 Ed25519 签名 `.wapp` 应用与 `/disk/apps/registry.cfg` 持久化注册表（拒绝篡改与吊销密钥），`AppStoreApp` 支持实时安装/启动/卸载；`SettingsApp` 新增第 5 个 `Update` 标签页集成 A/B OTA 预检与 `crash::human_summary()` 可读崩溃摘要/一键清理（扩展 `appstore`/`crash` Shell 命令，总计 `286` 条）。

- **持续运行 Linux Chrome MicroVM（`v63.0.0` 新增，`fat32.rs`、`microvm_dev.rs`、`linux_boot.rs`、`chrome_microvm.rs`、`browser.rs`、`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`）**：
  - **FAT32 流式 Extent 与只读 `VirtIO-Blk`**：`file_extents_with_bus()` + `BlkBackend::HostExtents`（64 扇区缓存 + `VIRTIO_BLK_F_RO`），无需将数百 MiB `chrome-rootfs.ext4` 读入堆内存；PMM 共享表面容量扩展至 `1024×768`。
  - **时间片无上限会话与命令**：新增 `microvm start [ram_mib]`（最高 `1024 MiB` 默认，异步不阻塞）、`microvm nav <url>`、`microvm stop`、`microvm status` 会话状态行；保持宿主 `IF=1`，`Browser` `Linux` 模式改为非阻塞启动。
  - **PID 1 Stage-1 与统一构建器**：自动 `SYS_finit_module` 加载 `virtio_mmio`/`virtio_blk`/`virtio_net`/`ext4` 传递依赖、`MS_RDONLY` 挂载 `/dev/vda` 并 `chroot` 至 `/sbin/wmos-chrome-init`；CI Stage `[6e/6]` 以 Alpine `--rootfs-probe` 端到端实测完整生命周期与 NAT 联网（真实 Chromium 可通过 `--mode alpine-chromium` 在 Linux/WSL 构建后在 VMware/物理机 VT-x 上运行）。

- **商业化三线齐发（`v62.0.0` 新增）**：
  - **双向 `WMIN v2` 与 Linux PID 1 实时 `WMFB` 视口（`microvm_dev.rs`、`linux_boot.rs`、`chrome_microvm.rs`、`browser.rs`、`tools/wmos_chrome_microvm_guest.c`）**：新增 `INPUT_EV_IME_UTF8=8`/`CLIPBOARD_SYNC=9`/`MOUSE_RIGHT=10`/`AUDIO_CTL=11` 与 IEEE CRC32；Linux 6.12 命令行启用 `iomem=relaxed`，静态 C99 PID 1 `/init` 实机 `mmap` `/dev/mem` 渲染双帧 `320×200` Chrome 视口并回写剪贴板确认；Browser `Linux` 模式显示 `ZC-SHM`、`IME+Clip` 与 `Seq#N`。
  - **0-盘 Live ISO TrueType 与液态玻璃缓存（`boot/limine.conf`、`main.rs`、`wallpaper.rs`、`ttf.rs`、`fb.rs`）**：通过 Limine `ModuleRequest` 直接载入 `boot():/fonts/system.ttf`，0-盘 ISO 首帧即启用真 TrueType；`GlassCache`（12 槽、`< 4 MiB`、16 点 FNV-1a 背景采样键 + `WALL_GEN` 代次）与持久化模糊缓冲消除每帧重复分配与重算。
  - **2.5GbE 网卡矩阵、GUI 安装向导与 Android APK v62（`e1000.rs`、`rtl8169.rs`、`installer.rs`、`tools/wmos_installer_gui.py`、`tools/wmos_install_wizard.ps1`、`android/wmos-launcher/`）**：补全 Intel I219 Gen 10–14 / I225 / I226（`EXTCNF_CTRL.SWFLAG`）及 Realtek RTL8125/8126/Killer E2600；升级 4 标签图形安装向导与 Windows 一键启动脚本；`WMOS-Launcher.apk v62.0.0` 新增设备硬件兼容与 AVF 就绪度卡片。

- **商用级视觉精修（`v61.0.0` 新增，`kernel/assets/*.jpg`、`kernel/src/gfx/{wallpaper,jpeg,fb,ttf,icons,ui,plugin,desktop,player}.rs`、`kernel-aarch64/src/{ui,apps_ui}.rs`）**：
  - **工作室级 4K 原创壁纸与专辑封面**：内嵌 5 张无水印 Baseline SOF0 (`FF C0`) JPEG（`sequoia_4k.jpg` `3840×2160`、`ios18_silk.jpg`/`sonoma_horizon.jpg`/`aurora_borealis.jpg` `1280×800`、`album_sequoia_nocturne.jpg` `320×320`，合计 `573.2 KiB`），0-盘 Live ISO (`wmos.iso`) 启动即可呈现高精摄影壁纸与全新 MP3 封面。
  - **真 `n=4` Squircle、两遍液态玻璃与高精 AA 图标/字体**：纯整数 `i128` 超椭圆 Squircle、两遍模糊（`br=5`→`br=3`）+ `+12%` Vibrancy 玻璃、6 层窗口投影、径向渐变红黄绿灯、`16×22` 带阴影指针、TTF 抗锯齿菜单栏/窗口标题/iOS 时钟与去黑框柔阴影浮字；ARM64 同步升级 Bayer 抖动与平滑山脊。

- **真实上游 Linux `bzImage` Live Boot 与零拷贝 PMM `WMFB`/`WMIN`（`v60.0.0` 新增/升级，`kernel/src/arch/{microvm_io,vmx_hw,linux_boot,microvm_dev,chrome_microvm}.rs`、`kernel/src/gfx/browser.rs`、`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`、`microvm`）**：
  - **完整芯片组与零拷贝超管引擎**：新增 `microvm_io.rs`（`GuestMsrBank`、`sanitize_cpuid()`、`VirtualChipset`、`VirtualLapic` 与纯整数 `MOV`/`MOVZX` 解码器 `decode_mmio_insn()`）；`vmx_hw.rs` 支持 `HwGuestMemory::map_external_frames()` 零拷贝映射 PMM 支撑的 `WMFB`（`0xE000_0000`）/`WMIN`（`0xE100_0000`）、单步 `step_once()`、`walk_guest_pt()` 跨页读写、`IoString`/`MSR`/`MMIO` 退出与硬件中断注入（`shm_zc=true`）。
  - **真实 `bzImage` 直启与 Stage `[6d/6]` 验收**：`chrome_microvm.rs` 按 `pref_address`（`0x0100_0000`）零重定位装载真实 Linux `bzImage`、以 `compute_initrd_gpa()` 避让 initramfs、自动切换 `rdinit=/init`，并通过分页 `VirtioMmioDevice::{process_blk_queue_mem, process_net_tx_mem}` 运行完整 VM-Exit 循环；`scripts/verify-qemu.sh` Stage `[6d/6]` 自动下载上游 Alpine `v3.21` `vmlinuz-virt` + 迷你 `initramfs.cpio.gz` 实测 `microvm boot` 与真实 **`Linux version `** 串口输出。
  - **桌面 Browser `Linux` 模式实时控制台**：`BrowserApp` `Linux` 模式新增 **`ZC-SHM`** 零拷贝徽章，在 Guest 尚未向 `WMFB` 提交 `frame_seq > 0` 前直接渲染 `[microvm]` 实时深色 Linux 启动控制台日志；Shell `microvm status/test/chrome [url]/boot`（及 `chrome linux [url]`）同步报告 `io=` 与 `shm_zc=`；详见 [docs/LINUX_CHROME_MICROVM.md](docs/LINUX_CHROME_MICROVM.md)。

- **VMware / 实体机开箱自动联网（`v58.0.0`，`kernel/src/drivers/{pci,e1000,pcnet,nic}.rs`、`kernel/src/net/mod.rs`、`netauto`）**：
  - **AMD PCnet-PCI II (`vlance`, `0x1022:0x2000`/`0x2001`) 真驱动**：32 位 DWIO（`SWSTYLE = 2`, `BCR20 = 0x0102`）与 `< 4 GiB` DMA 收发环，开箱适配 VMware Workstation `vlance`、VirtualBox PCnet 与 QEMU `-device pcnet`（经 `scripts/verify-qemu.sh` `[6c/6]` 实测自动 DHCP 与 ICMP `ping`）。
  - **Intel `e1000`/`e1000e` 硬件加固**：区分经典 `8254x`（`addr << 8`/bit 4）与 `e1000e`（`addr << 2`/bit 1）EEPROM 读取格式，并在初始化时显式写入 `RAL0`/`RAH0`（置位 `AV = 1 << 31`）确保单播接收正常。
  - **开机自动 DHCP、自愈 DNS 与完整 TLS 1.2 握手回退（`crypto/p256.rs`、`net/tls.rs`）**：`pit::init()` 与 `smp::init()` 完成后自动运行有界 `dhcp_acquire_boot()`（`DISCOVER`/`REQUEST` 均带 Option 55、部分 `DHCPACK` 与 `DHCPOFFER` 自动合并、移除硬编码 `10.0.2.2`/`10.0.2.3`、发送 Gratuitous ARP），`dns_resolve()` 增加 `223.5.5.5` 备选及未绑定自动重获租约重试；同步补齐 RFC 5246/5288/7905/8422 **TLS 1.2 握手回退**与纯整数 **P-256 ECDHE**（支持 `0xC02F`/`0xC02B`/`0xCCA8`/`0xCCA9` 与 Alert 70 自动重连，原生直连 `https://qq.com/`、`https://www.baidu.com/` 等仅支持 TLS 1.2 的站点）；新增 `netauto` 命令自检。

- **纯整数图片打开与编辑工作室（`v57.0.0`，`kernel/src/gfx/image_editor.rs`、`imgedit`/`paint`）**：
  - 支持打开 `.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm` 及 `.webp`（经 `wallpaper::decode_image` 与 `media::decode_path` 回退），超 `640×480` 纯整数双线性等比降采样；内置 `Open` 图片选择器（`Ctrl+O`）、12 色调色板与吸管取色、画笔/橡皮/直线/矩形/椭圆/非递归 BFS 填充/裁剪（最小 `8×8`）与实时拖拽预览、顺时针 `90°` 旋转/水平垂直镜像/亮度/对比度/灰度/复古/反色/3×3 模糊与锐化、`Fit`/`100%`/`200%` 缩放平移、12 步撤销/重做（`Ctrl+Z`/`Ctrl+Y`）及 PNG/BMP 保存与一键设为壁纸；已贯通 Dock `Paint`、`Media Player`（`Edit`/`编辑` + `E` 键）、`Finder`（图片行 `Edit`/`编辑`）与 Shell `imgedit <path>` / `imgedit selftest`。

## 既有核心特性（`v56.0.0` Finale：ELF64 Dyn TLS/RELRO、Git VCS、HW v2、`launchd`、eBPF、合成器 v2/VNC、多模态 AI 与企业运维）

- **ELF64 动态 TLS/RELRO、POSIX 目录系统调用与 Git 兼容 SHA-256 VCS（`v56.0.0` 新增，`kernel/src/user/elf_dyn_tls.rs`、`user/oss_vcs_git.c`、`dyntls`/`gittest`）**：
  - 纯整数实现 Variant-II TLS（`PT_TLS`）、Full RELRO、`DT_INIT_ARRAY`/`DT_FINI_ARRAY` 与 Lazy PLT 解析；`kernel/src/arch/syscall.rs` 新增 `SYS_MKDIR`/`SYS_MKDIRAT`/`SYS_RMDIR`/`SYS_GETDENTS64`/`AT_REMOVEDIR`/`OpenFileKind::Dir` 以原生支撑 `user/oss_vcs_git.c`（`/disk/bin/wmos_git.elf`，输出 `WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok`）。
- **硬件外设 v2、`launchd` 守护与 eBPF 验证器/火焰图（`v56.0.0` 新增，`drivers/hw_peripherals_v2.rs`、`task/launchd.rs`、`arch/ebpf.rs`、`hwv2`/`launchd`/`ebpf`）**：
  - 覆盖 UAC2 异步音频、PCIe SR-IOV、BLE GATT 服务端与 NVMe SMART 健康 HAL；`launchd` 依赖 DAG/socket 激活/看门狗/退避重启；以及 8 字节 Linux eBPF 静态验证器、11 寄存器纯整数 VM 与 Kprobe 火焰图分析器。
- **合成器 v2、VNC RFB 3.8 服务端与端侧多模态 AI（`v56.0.0` 新增，`gfx/compositor_v2.rs`、`net/vnc_rfb.rs`、`user/ai_multimodal.rs`、`compv2`/`vnc`/`multimodal`）**：
  - 纯整数 Display-P3 ↔ sRGB、次像素 FIR 抗锯齿、三次 Bézier 路径与 BSP 平铺窗口管理器；RFC 6143 `RFB 003.008`（DES-ECB 认证 + RRE/CopyRect 编码）；`VisionEncoderInt8`、本地 RAG top-k 检索与确定性 JSON 文法受限解码。
- **企业灰度发布、合规证据包与超越 `v56` 物理边界（`v56.0.0` 新增，`tools/wmos_enterprise_ops.py`、`docs/BEYOND_V56_PHYSICAL_FRONTIER.md`）**：
  - 确定性 `CANARY_1 -> EARLY_10 -> BROAD_50 -> GA_100` 分桶灰度编排（崩溃阈值自动回滚）与 Ed25519 + HMAC-SHA256 可复现 SOC2/ISO27001 证据包（`bundle-compliance`/`verify-bundle`/`--self-test` 断言 `WMOS_ENTERPRISE_OPS_SELFTEST_PASS`）；详见 [docs/BEYOND_V56_PHYSICAL_FRONTIER.md](docs/BEYOND_V56_PHYSICAL_FRONTIER.md) 记录的 5 项非软件/外部物理世界门槛。

- **ARM64 EL0 实时执行运行时与 `wmos-core` 统一服务（`v55.0.0`，`kernel-aarch64/src/el0_live.rs`、`el0live`）**：
  - 串联 POSIX USTAR 解包、`wmos_core::elf_header` 与原生 `el0_user` 双重严格 W^X 校验、4 级 `Arm64AddressSpace` RX/RW 页映射及解码执行 AArch64 `MOVZ`/`MOVK`/`NOP`/`SVC #0` 系统调用循环（`SYS_GETPID`/`SYS_UNAME`/`SYS_BRK`/`SYS_WRITE`/`SYS_EXIT`），并校验 `wmos_core::net_proto` ARP/IPv4/ICMP/UDP 往返与篡改拒绝。
- **纯整数桌面生产力套件（`v55.0.0` 新增，`kernel/src/gfx/productivity.rs`、`productivity`）**：
  - 零浮点实现 PDF 1.4 写入与严格 `xref` 解析、11 格式 Quick Look 通用预览探测、无损 24-bit BMP 与帧间 XOR+RLE 录屏（>70% 压缩节省）以及离线 16 kHz PCM MFCC/DTW 语音命令识别。
- **OCI v1.1 容器运行时与 WebRTC 协议栈（`v55.0.0` 新增，`kernel/src/user/oci_runtime.rs`、`kernel/src/net/webrtc.rs`、`oci`/`webrtc`）**：
  - 支持 OCI v1.1 JSON 配置、基于 `wmos_core::tar_vfs` 的多层 overlayfs（copy-up、`.wh.` 白化、只读 rootfs `EACCES=-13`）与严格生命周期状态机；同步实现 STUN（RFC 5389/8489 `XOR-MAPPED-ADDRESS` 与 HMAC-SHA256）、ICE（RFC 8445）、DCEP（RFC 8832）与 SRTP（ChaCha20-Poly1305 AEAD + 64 包防重放窗）。
- **LTP 级 Ring-3 并发压测套件与 CI 基准回归追踪器（`v55.0.0` 新增，`user/oss_ltp_stress.c`、`tools/wmos_bench_suite.py`、`ltpstress`）**：
  - 纯 ISO C99 静态 `musl` Ring-3 测试二进制打包至 `/disk/bin/oss_ltp_stress.elf`，覆盖 4 进程 `fork()`+`pipe()` CoW 隔离、32 页 `mmap`/`mprotect`/`munmap` 零泄漏、16 次 `sigaction(SIGUSR1, SA_NODEFER)` 含重入与 200 次 `CLOCK_MONOTONIC` 单调校验；`tools/wmos_bench_suite.py` 基于真实 QEMU 串口日志与产物尺寸生成 `dist/bench-report.{json,md}` 并支持基线回归检查（`WMOS_BENCH_SUITE_SELFTEST_PASS`）。

- **真实上游 SQLite3 静态 Ring-3 认证套件（`v54.0.0`，`user/oss_sqlite3_test.c`、`sqlite3test`）**：
  - 在 `scripts/build-images.sh` 中下载并交叉编译官方上游 SQLite3 amalgamation（`3.47.2`，备选 `3.49.1`；纯 `x86-64-v1` 静态 `musl`，`objdump` ISA 校验并打包至 `/disk/bin/sqlite3_cert.elf` 与 ISO），验证 `:memory:` 与临时文件库回退、外键/唯一/CHECK 约束、`SAVEPOINT` 与 `ROLLBACK`、`INNER JOIN`/`GROUP BY` 参数化查询与触发器审计日志（`SQLITE3_OSS_PASS`、`rows=3 total=900 acid=ok trigger=ok`）。
- **Ed25519 签名在线软件仓库与依赖解析器（`v54.0.0`，`tools/wmos_pkg_repo.py`）**：
  - 纯 Python 3 标准库实现 `wapp`/`brew`/`apt` 统一签名仓库（RFC 8032 Ed25519、`WMOSWAPP` `.wapp` 打包、SemVer 区间与回溯依赖/冲突/环检测求解、增量 delta 同步与 HTTP 服务，`WMOS_PKG_REPO_SELFTEST_PASS`）。
- **安全无损双系统分区重调与 ESP 引导管理器（`v54.0.0`，`tools/wmos_dualboot_assistant.py`、`docs/COMMERCIAL_READINESS_V54.md`）**：
  - 校验 Protective MBR 与主/备 GPT CRC32，探测 NTFS/ext4/FAT16/FAT32 ESP，1 MiB 对齐保留 `>= 20%` 宿主机空间，修改前生成 SHA-256 封存回滚包，无损安装 Limine/UEFI 引导项并支持一键字节级卸载还原（`WMOS_DUALBOOT_ASSISTANT_SELFTEST_PASS`）；同步交付中英双语七维度商业化就绪度审计报告。

- **端侧纯整数 Q8_0 GGUF v3 LLM 引擎（`v53.0.0`，`user/llm.rs`、`llm`）**：
  - 零浮点实现 `parse_gguf_v3`/`build_gguf_v3`（含畸形包与对齐边界检查）、34 字节 Q8_0 量化与 `dot_q8_i16`、整数 `rmsnorm_q15`、256 项 Q15 查表 `apply_rope_q15`、持久化 KV-cache 分组查询注意力（GQA）、`SwiGluFfn`、字节回退 + BPE 分词器、`sample_greedy`/`sample_top_k` 及语义余弦相似度 `cosine_sim_q15`。
- **合规 Agentic 无障碍协议（`v53.0.0`，`sandbox/agent_a11y.rs`、`agenta11y`）**：
  - 强制 `IS_AUTOMATED_INVARIANT = true`（拒绝伪造 `is_automated = false`）、显式 TCC 作用域授权 `ConsentGrant`（缺权/撤销/过期 fail-closed）、变更前 SHA-256 校验快照（覆盖 `A11yTree` 与文件映射，支持一键回滚）及防篡改 SHA-256 审计哈希链。
- **硅片驱动与移动电源 HAL（`v53.0.0`，`drivers/silicon_hal.rs`、`siliconhal`）**：
  - 集成 4 KiB 粒度 GTT/TTM VRAM aperture 分配与 fence 延迟回收、SHA-256 校验 ACPI S3 挂起/恢复上下文、`0..=6` 级 USB4/TB4 路由树与 `40_000 Mbps` 隧道带宽热拔出管理、Q8 多点触控捏合缩放/惯性阻尼以及后台 App-Nap 墓碑冻结与 IPC 唤醒解冻。

- **日常主力 GUI 应用升级与键盘/滚轮路由修复（`v52.0.0`，`dailyapps`）**：
  - **浏览器升级（`gfx/browser.rs`）**：智能地址栏（Omnibox）、页内查找（`Ctrl+F`）、书签（`Ctrl+D`）、下载管理与标签/刷新快捷键（`Ctrl+L`/`Ctrl+T`/`Ctrl+W`/`Ctrl+R`），修复激活窗口按快捷键误抢焦点到终端的问题。
  - **影音播放器升级（`gfx/player.rs`）**：倍速控制（`[`/`]`）、SRT 字幕开关（`C`）、播放模式/随机循环（`L`）、音量与静音（`Up`/`Down`/`M`）、快进快退与切歌（`Left`/`Right`/`N`/`P`/`Space`），修复从 Dock 或命令打开后键盘事件被拦截到终端的问题。
  - **文档编辑器升级（`gfx/apps.rs`）**：光标编辑、Markdown 预览、查找、撤销/重做、剪贴板、PDF 导出与 `desktop.rs` 鼠标滚轮滚动接入（`NotepadApp::scroll_by`）。
- **Linux ABI v2、Ring-3 POSIX 核心工具、安全加固与 CoW 文件系统（`v52.0.0`）**：
  - **Linux ABI v2 与 10 工具 Ring-3 POSIX 套件（`user/linux_abi_v2.rs`、`user/oss_unix_utils.c`、`abiv2`/`unixutils`）**：支持 `io_uring`、Netlink、作业控制（`setsid`/`setpgid`/`tcsetpgrp`/`SIGTSTP`/`SIGCONT`）、扩展属性 `xattr`、`dlopen`/`dlsym`/Variant-II TLS 重定位；交叉编译 `/disk/bin/oss_unix_utils.elf`（`WMOS_UNIX_UTILS_PASS tools=10 failed=0`）。
  - **安全加固与写时拷贝文件系统（`sandbox/hardening.rs`、`fs/cowfs.rs`、`hardening`/`cowfs`）**：强制安全门控（配额/命名空间/seccomp-bpf）、zRAM 压缩交换池、TPM 2.0 PCR 封印 FDE、`dm-verity` Merkle 校验树、多核 RCU 延迟回收，以及 O(1) 零拷贝克隆、快照回滚、双槽原子超级块与静默位翻转校验的 CoW 文件系统。

- **Phase VI Wave 1 全链路热路径与 ARM64 硬件 MMU（`v51.0.0` 新增）**：
  - **存储/中断/网络热路径活接线（`fs/hotpath.rs`、`drivers/irq_hotpath.rs`、`net/net_hotpath.rs`、`hotstorage`/`hotirq`/`hotnet`）**：`PageCache` 读缓存/脏页写回 + `fsck` + `exFAT` + VFS 快照、MSI-X `0x50..=0x5F` 直连多队列异步 I/O 与 EEVDF 大小核调度、`DoH`/`WireGuard wg0`/`Alt-Svc HTTP/3`/`IPv6 Happy Eyeballs` 统一路由。
  - **桌面脏矩形合成、6 应用交互窗口与 48 kHz HDA TTS 管线（`gfx/desktop_hotpath.rs`、`hotdesk`）**：32×32 瓦片增量重绘节省 >93% 像素，托管 Docs/Sheets/Mail/Photo/IDE/WebV6 交互窗口，VoiceOver→TTS→48 kHz CoreAudio→HDA 音频管线。
  - **ARM64 真机开启 Stage-1 硬件 MMU (`SCTLR_EL1.M=1`) 与物理设备树探测（`kernel-aarch64/src/mmu_live.rs`、`mmulive`）**：在 `qemu-system-aarch64` 实机启用硬件页表与指令/数据缓存并实时解析 `0x4000_0000` 物理 DTB。

- **Phase V 商业交付与认证全栈（`v50.0.0` 新增）**：
  - **24 款原生商业应用套件内核（`gfx/office_suite.rs`、`office`）**：涵盖办公文档/公式表格/RFC 5322 邮件/修图管线/代码 IDE 等五大类 24 款原生应用内核。
  - **真机日志 10/10 真实开源软件认证与 POSIX 作业控制套（`user/oss_posix_cert.c`、`tools/wmos_oss_certify.py`、`posixcert`）**：CI Stage 8 自动基于真实 `qemu-uefi.log` + `qemu-aarch64.log` 校验 QuickJS/TinyCC/FFmpeg/h264bsd/minimp3/Lua 5.4/WMOS-SQL/Wayland/34-Syscall ABI/POSIX Job+Signal+Poll 全 10 项认证。
  - **红队安全自审、CycloneDX 1.5 SBOM 与 TLS 1.3 生产云部署栈（`tools/wmos_redteam_audit.py`、`deploy/*`、`docs/SECURITY_AUDIT_AND_CVE_SLA.md`）**：15 协议解析器加固审计、零私钥泄漏检查、SBOM 自动生成与非 root 只读 Docker/Nginx TLS 1.3 部署。
  - **72 小时 PDU 老化测试架、一键安全制盘器与 OEM 产线量产烧录（`tools/{wmos_pdu_burnin,wmos_installer_gui,wmos_factory_provision}.py`、`docs/{SILICON_BRINGUP_LAB,USER_MANUAL_ZH_EN}.md`）**：支持 Shelly/Tasmota/APC/QEMU 硬断电测试、安装前自动 GPT/MBR 备份还原与三大商用 SKU 量产授权台账。

- **Phase IV 6 大长期支柱与热路径串联（`v49.0.0` 新增）**：
  - **ACPI 6.4 AML 解释器 & GPU 3D/VA-API/多屏热插拔（`arch/aml.rs`、`drivers/gpu_3d.rs`、`aml`/`gpu3d`）**：解析 DSDT/AML `_PRT`/`_HID`/`_STA`/`_BST`，实现 GPU 3D 命令环、Shader IR 校验、VA-API 硬解与 DP-MST 多屏 HiDPI 布局。
  - **Intel VT-x/EPT 虚拟化 & `ext4` JBD2 重放/`fsck`（`arch/vmx.rs`、`fs/fsck.rs`、`vmx`/`fsck`）**：VMCS/4 级 EPT 物理内存隔离与 `ext4` 崩溃日志自动重放修复。
  - **ARM64 FDT/DTB & 移动 SoC HAL（`kernel-aarch64/src/{dtb,soc}.rs`、`dtb`/`soc`）**：大端 FDT v17 (`0xD00DFEED`) 解析 + RK3588/BCM2712/AVF/Apple Silicon PMIC/DVFS/MIPI-DSI/触控手势/RIL AT 状态机。
  - **商业云运维/UEFI EV 提审 & 跨平台 SDK/DAP/UI 设计器（`tools/{wmos_cloud_ops,wmos_uefi_submission,wmos_dap_bridge,wmos_ui_designer}.py`、`tools/sdk/*.json`）**：遥测符号化、CDN/MDM、UEFI 提交包与 VS Code DAP 调试桥。
  - **富文本/Emoji/DnD/剪贴板历史 & 离线 Formant TTS→CoreAudio 热路径（`gfx/richtext.rs`、`drivers/tts.rs`、`richtext`/`tts`）**：国际排版塑形/BiDi/彩色 Emoji/DnD，离线 TTS PCM 实时推流至 `CoreAudioGraph`。

- **Phase III 长期通用 OS 核心架构（`v48.0.0` 新增）**：
  - **统一页缓存与 2 MiB 大页池（`mem/pagecache.rs`、`pagecache`）**：4 KiB LRU 缓存、脏页写回与 2 MiB 透明大页池。
  - **IRQ 异步多队列 I/O 与 EEVDF 大小核调度（`drivers/async_io.rs`、`asyncio`）**：每核 SQ/CQ 异步环、MSI-X 完成回调与 P/E-Core 能效调度。
  - **扩展 Linux ABI 与 Web 引擎 v6（`user/linux_abi_ext.rs`、`gfx/web_engine.rs`、`abiext`/`webv6`）**：`AF_UNIX SCM_RIGHTS` FD 传递、`memfd_create`、`inotify`、`seccomp-bpf` VM 与 HTML5 DOM/CSS3/盒布局/JS-DOM 引擎。
  - **双架构共享 `wmos-core` 与 ARM64 4 级 MMU / EL0（`wmos-core/`、`kernel-aarch64/src/{mmu,el0_user}.rs`、`coretest`/`mmu`/`el0`）**：`#![forbid(unsafe_code)]` 共享核心库直连 `x86_64` 与 `aarch64` 双内核，ARM64 落地 4 级页表 W^X 与 `EM_AARCH64` ELF64 `SVC #0` 用户态分发。

- **Phase II 真机点亮体检、真实开源软件生态、全功能 ARM64 内核与 3 大垂直商用 SKU（`v47.0.0` 新增）**：
  - **真机裸机点亮体检与 `WMOSFW01` 固件打包（`drivers/bringup.rs`、`tools/wmos_fw_pack.py`、`bringup`）**：10 项硬件子系统就绪度审计与哈希签名固件打包器。
  - **真实上游开源软件生态与扩展 Linux ABI（`user/linux_ext.rs`、`user/oss_lua_test.lua`、`user/oss_busybox_sql.c`、`linuxext`/`sqltest`/`luatest`）**：交叉编译真实上游 **Lua 5.4.7**（`/disk/bin/lua.elf`）与纯整数关系型 SQL 引擎（`/disk/bin/wmos_sql.elf`），扩展 `getdents64`/`epoll`/`statx`/`eventfd2`/`getrandom`。
  - **全功能 ARM64 统一内核与三形态 UI（`kernel-aarch64/src/{exc,gic,alloc_heap,vfs,virtio_blk,virtio_net,apps_ui}.rs`）**：原生 `aarch64` 支持 `VBAR_EL1` 异常向量、GICv2+CNTV 定时器中断、4 MiB 全局堆、`BTreeMap` VFS + `/proc/*`、VirtIO-Blk/Net 真驱动与 Desktop/Tablet/Phone 三形态 UI。
  - **3 大垂直商用产品 SKU（`sandbox/agent_os.rs`、`iot/{edge_kiosk,devkit}.rs`、`tools/{wmos_agent_appliance,wmos_signage_fleet,wmos_devkit_sim}.py`、`agentos`/`edgekiosk`/`devkit`）**：AI Agent 安全沙箱 OS（INT8 风险评估 + 秒级快照回滚 + 哈希链审计）、工业边缘/数字标牌 Kiosk OS（`WMOSAB01` 抗掉电 A/B 存储 + 离线标牌调度）与商业化软硬一体 DevKit（`WMDK` CRC-16 + Q8 PID 闭环控制）。

- **商业 2.0 + 通用商用 OS 1.0 全场景对标（`v46.0.0` 新增 16 大子系统）**：
  - **视觉 2.0 + 零信任容器 + QUIC/HTTP3 + 端侧 AI/差分升级（`gfx/{svg,blur}.rs`、`auth/passkey.rs`、`sandbox/cgroup.rs`、`net/{quic,doh}.rs`、`user/ml.rs`、`ota/delta.rs`、`svgtest`/`blurtest`/`passkey`/`cgroup`/`quic`/`doh`/`ml`/`deltaota`）**：纯整数矢量 SVG 与 Liquid Glass 高斯毛玻璃、FIDO2 Ed25519 Passkeys 与 Cgroup v2 容器、RFC 9000/9001 QUIC v1/HTTP3 与 RFC 8484 DoH、纯整数 INT8 神经推理与 `WMOSDLT1` 97% 省流量差分 OTA。
  - **对标 macOS / Windows / HarmonyOS 的 8 大日常核心（`fs/{snapshot,exfat,spotlight}.rs`、`drivers/{coreaudio,location}.rs`、`gfx/a11y.rs`、`net/softbus.rs`、`user/compat_win.rs`、`timemachine`/`exfat`/`coreaudio`/`a11y`/`softbus`/`winpe`/`mdfind`/`location`）**：Time Machine 4 KiB 内容寻址去重快照、Microsoft exFAT 跨系统 U 盘文件系统、CoreAudio 空间混音/闪避/3段 EQ、VoiceOver 无障碍树/色盲滤镜/放大镜、HarmonyOS 分布式软总线 + 通用控制 + AirPlay 2 增量 RLE 投屏、Windows PE32+/Win32 兼容层、Spotlight 倒排全盘搜索与 CoreLocation NMEA-0183 / 透明 `is_mock=true` 开发者位置模拟。
- **商业化路线 Milestone 6 — Commercial GA 1.0：无损双系统、图形 OOBE、企业 MDM、Fuzz 零泄漏加固与 GA 合规文档（`v45.0.0`）**：
  - **无损 GPT 双系统安装规划器 + 6 步图形 OOBE 向导（`installer.rs`、`gfx/oobe.rs`、`dualboot`/`oobe`）**：支持解析现有 GPT 保留 Windows/Linux 分区并复用 EFI ESP；6 步苹果风格开机向导持久化至 `/disk/oobe.cfg`。
  - **企业级 MDM 集群管控 + 金丝雀灰度与吊销（`iot/mdm.rs`、`tools/wmos_mdm_server.py`、`mdm`）**：Ed25519 策略签名与宿主机服务端字节级一致，支持 0..99 金丝雀分群与许可证实时吊销。
  - **内核/宿主机 Fuzz 模糊测试 + PMM/Heap 零泄漏压测 + GA 兼容/法务矩阵（`user/fuzz.rs`、`tools/wmos_fuzz_suite.py`、`docs/{HCL,THIRD_PARTY_NOTICES,COMMERCIAL_RELEASE_GA}.md`、`fuzz`）**：覆盖 ELF64/PNG/JPEG/GIF/TCP/IPv6/HTTP2/X.509 确定性变异测试与 755 项宿主机语料，断言 0 崩溃 0 页帧泄漏。
- **商业化路线 Milestone 5：现代浏览器引擎 v5、`/proc`+Wayland 图形桥接、SDK/GDB、应用商店 PKI 与 Linux ABI 生态（`v44.0.0`）**：
  - **WebSocket + CSS Flexbox/Grid + WebGL 3D 渲染（`net/ws.rs`、`gfx/browser.rs`、`wstest`/`webv5`）**：支持 RFC 6455 握手/掩码帧与纯整数 Flexbox/Grid 排版、16.16 定点深度缓冲 3D 三角形光栅化及同源隔离沙箱。
  - **实时 `/proc` `/sys` `/dev` + Wayland 1.x 合成器桥接（`fs/procfs.rs`、`gfx/wayland.rs`、`user/wl_demo.c`、`wltest`）**：透明挂载 `/proc/version`/`meminfo`/`cpuinfo`/`uptime`/`self/status`、`/sys/kernel/osrelease` 与 `/dev/{null,zero,urandom}`；Wayland 1.x 二进制协议直连 `winsrv`，内置 `/disk/bin/wl_demo.elf`。
  - **开发者 SDK、GDB RSP 调试桩、应用商店两级 PKI、崩溃恢复与 34-Syscall Linux ABI 套件（`arch/gdbstub.rs`、`pkg/wapp.rs`、`gfx/winsrv.rs`、`tools/{wmos_sdk,wmos_appstore}.py`、`user/{linux_abi_suite,sdk_gui_stress}.c`、`gdbtest`/`appstore`/`crashrec`/`abitest`/`guistress`）**：实现 GDB RSP 远程调试、两级 Ed25519 Root→Dev 证书链与吊销机制、Ring-3 应用崩溃自动清理恢复横幅，以及 34 项 Linux x86_64 系统调用与 16 帧 GUI 基准压测。
- **商业化路线 Milestone 4：硬件驱动矩阵、无线安全、笔记本外设/AirPrint/EDID/MSI-X 与原生 ARM64 图形桌面（`v43.0.0`）**：
  - **DRM/KMS 统一显示层 + Intel/AMD KMS + VirtIO Virgl 3D（`drivers/gpu/{mod,intel_kms,amd_kms}.rs`、`drivers/virtio_gpu.rs`、`drm`）**：统一 CRTC/Connector/双缓冲 `request_page_flip` 与 `modeset`，支持 Intel Gen9–Xe、AMD GCN4–RDNA3 与 VirtIO Virgl 3D 命令编码器。
  - **Wi-Fi 硬件矩阵 + WPA3-SAE Dragonfly + 蓝牙 Profiles（`drivers/{wifi_hw,wifi,bt}.rs`、`wifihw`/`wpa3`/`btprof`）**：支持 12 款 Intel `iwlwifi` / Realtek `rtw88/89` PCIe 网卡表与 TLV 固件加载、IEEE 802.11-2020 WPA3-SAE P-256 握手及蓝牙 L2CAP/HID Boot/A2DP SBC 协议栈。
  - **笔记本外设/音画同步/无驱打印 + EDID 1.4 & PCIe MSI-X（`drivers/{acpi_ec,i2c_hid,uvc_cam,edid,msix}.rs`、`net/ipp.rs`、`gfx/player.rs`、`ec`/`touchpad`/`cam`/`avsync`/`ipp`/`edid`/`msix`）**：实现 ACPI EC 电池/背光/S3 休眠恢复、I2C-HID 多指手势、UVC YUY2/WAV 采集、A/V PTS 主时钟漂移校正、mDNS/IPP/2.0 AirPrint、VESA E-EDID 1.4 Retina 2x HiDPI 检测与 PCIe MSI/MSI-X 144 向量矩阵。
  - **原生 ARM64 VirtIO-GPU-MMIO 图形桌面（`kernel-aarch64/src/{gpu,ui,main}.rs`、`dist/arm64-preview.png`）**：在 `aarch64-unknown-none` 零分配静态 `.bss` 渲染 `640×480` Apple Sequoia/iPadOS 风格实时硬件遥测桌面，CI 阶段 7 自动抓取第 5 张实机截图随 Release 发布。
- **商业化路线 Milestone 3：CJK 矢量字体、词库双拼输入法、异步 Socket/IPv6/HTTP2/WireGuard VPN、TPM 2.0/Secure Boot/SMAP 与 POSIX 权限（`v42.0.0`）**：
  - **CJK TrueType 矢量字体 + 词库级自然码双拼/模糊音 IME（`gfx/ttf.rs`、`gfx/ime.rs`、`font cjk`、`ime selftest`）**：支持双字体槽（`system.ttf` + 可选 `/disk/fonts/cjk.ttf`）、`cmap` Format 12 二分查找与 64 位整数仿射复合字形；输入法支持外部词库 `/disk/ime/pinyin.dict`、自然码双拼、7 组模糊音、持久自学习词频（`/disk/ime/user_freq.cfg`）与多页翻页。
  - **异步非阻塞 Socket/TCP OOO 重组 + IPv6/HTTP2/WireGuard VPN（`net/{sock,tcp,ipv6,http2,wireguard}.rs`、`socktest`/`ipv6`/`h2test`/`wg`）**：支持 RFC 7323 Window Scale、RFC 2018 SACK 与 16 段乱序重组、32 槽非阻塞 `AF_INET` 事件就绪表；新增 IPv6 EUI-64 SLAAC/NDP、RFC 7540/7541 HTTP/2 帧/HPACK/系统代理与纯 Rust BLAKE2s-256 + `Noise_IKpsk2` 内核 WireGuard `wg0` 隧道（含 64 位防重放滑动窗口）。
  - **TPM 2.0 + UEFI Secure Boot + `CR4.SMAP`/KASLR + POSIX 权限审计（`drivers/tpm2.rs`、`tools/wmos_secureboot_sign.py`、`arch/cpu.rs`、`auth/mod.rs`、`tpm`/`chmod`/`chown`）**：支持 `0xFED4_0000` TIS/CRB 探测与 24 槽 SHA-256 PCR 链 + Ed25519 Quote 远程证明、PE32+ Authenticode MOK 签名验签工具、`stac`/`clac` SMAP 守卫与 28-bit KASLR 熵偏移、以及持久化 `/disk/perms.cfg` 多用户 POSIX `rwx` 权限与审计。
- **商业化路线 Milestone 2：真多核 SMP 细粒度锁、CoW `fork()`、Pthread/Futex、POSIX 信号/PTY 与磁盘 Swap/OOM（`v41.0.0`）**：
  - **SMP 细粒度锁与 IPI `0xF1` 工作窃取调度（`arch/sync.rs`、`arch/smp.rs`、`arch/apic.rs`、`lockstats`/`stresstest`）**：新增 FIFO `TicketSpinLock<T>`、`RwSpinLock<T>`、每核 IRQ 嵌套安全锁层级死锁检测器与 `PerCpuData` / 向量 `0xF1` 重调度 IPI 跨核工作窃取压测。
  - **物理页引用计数与真 Copy-on-Write `fork()`（`mem/pmm.rs`、`mem/vmm.rs`、`arch/syscall.rs`、`user/fork_test.c`、`forktest`）**：PMM 接入 `.bss` 每帧 `AtomicU16` 引用计数，`UserAddressSpace::clone_cow()` 共享用户页并置 `PTE_COW`（bit 9），子进程写入触发硬件 `#PF` 实时拷贝页且父进程内存隔离零污染。
  - **内核 Futex 等待队列 + Freestanding `<pthread.h>` + POSIX 信号与 PTY（`user/futex.rs`、`user/signal.rs`、`user/sdk/include/pthread.h`、`threadtest`/`sigtest`）**：`SYS_FUTEX (202)` 接入 `(cr3, uaddr)` 64 桶等待表，`SYS_CLONE (56)` 支持 `CLONE_SETTLS`（`IA32_FS_BASE`），实现完整 `rt_sigaction`/`rt_sigprocmask`/`kill`/`rt_sigreturn` 用户栈帧投递与 `PtyPair` 双向伪终端环形缓冲。
  - **磁盘 Swap 交换引擎 + LRU 回收 + OOM 评分器（`mem/swap.rs`、`swap [status|test]`）**：支持 `/disk/swapfile.bin`（64 × 4 KiB = 256 KiB，RAMFS 自动兜底）、每页 8B SHA-256 完整性校验、LRU 淘汰候选与防杀关键系统进程的平滑 OOM 评分器。
- **商业化路线 Milestone 1：生产级启动链、存储可靠性、权威 WebPKI、崩溃转储与透明块加密（`v40.0.0`）**：
  - **A/B OTA 真实引导切槽与自动回滚（`ota/ab.rs`、`sysota switch|simfail`）**：切换/确认/回滚时通过受控内核白名单原子重写 `/disk/boot/limine/limine.conf`（`default_entry: 1|2`），启动计数耗尽自动回滚至健康槽位。
  - **生产级全功能 Linux `ext4` + JBD2 事务写入（`fs/ext4.rs`、`ext4 mkdir|ls|bigtest|mv|rm|tx`）**：支持多级嵌套目录、至 512 KiB 4-Extent 大文件、真实 `unlink`/`rename` 与 JBD2 Descriptor/Commit 块提交，全程通过宿主机 `e2fsck -fn` 零错误检验。
  - **内置全量 Mozilla NSS 权威 Root CA + CRL 吊销校验（`crypto/ca.rs`、`ca list|load-pem|crl`）**：开机自动加载百余张公网根证书，支持 PEM 导入与持久化 CRL 吊销/有效期强制拦截。
  - **Kernel Panic `WMOSDUMP1` 崩溃转储 + 透明块加密卷 FDE（`arch/crash.rs`、`drivers/fde.rs`、`crash`/`fde`）**：16 KiB 零堆黑匣子串口缓冲自动落盘 `/disk/crash/last.dmp` 并跨重启检出；`WMOSFDE1` PBKDF2 + 逐扇区 ChaCha20-Poly1305 AEAD 认证块加密卷零明文落盘。
- **核心架构升级 Wave 3：`VirtIO-GPU` 硬件 Blit & 光标、Wi-Fi 固件/802.11 MAC、TCP RFC 5681 拥塞控制、`ext4` JBD2 日志与系统级 A/B 原子 OTA（`v39.0.0`）**：
  - **`VirtIO-GPU` 320×200 连续 DMA 硬件 Blit + Queue 1 硬件光标 + Virgl 3D 探测（`drivers/virtio_gpu.rs`、`gpu blit|cursor`）**：支持脏矩形硬件显存推送、64×64 BGRA 独立硬件光标队列与 3D/Virgl 能力位探测。
  - **Wi-Fi `/disk/firmware/` SHA-256 固件加载器 & 6 状态 IEEE 802.11 MAC（`drivers/wifi.rs`、`wifi mac|fw`）**：校验加载 `/disk/firmware/wmos-wifi-ref.fw` 并驱动 Beacon RSN IE / Auth / Assoc / EAPOL 4-Way 全流程状态机。
  - **TCP RFC 5681 拥塞控制 + `ext4` JBD2 日志审计（`e2fsck -fn` 零错误）+ 系统级 A/B 原子 OTA（`net/tcp.rs`、`fs/ext4.rs`、`ota/ab.rs`、`tcpstats`/`ext4 journal`/`sysota`）**：慢启动/拥塞避免/快速重传/SRTT 估算、Inode 8 JBD2 日志检测，以及 SHA-256 + Ed25519 校验的 A/B 双槽位无缝切换/确认/回滚。
- **核心架构升级 Wave 2：TrueType (`.ttf`) 矢量字体、商用 UI 组件库 SDK、Ed25519 `.wapp` 签名包与内核 TCC 强拦截（`v38.0.0`）**：
  - **纯 Rust 零浮点 TrueType (`.ttf`) 矢量字体与 4×4 抗锯齿引擎（`gfx/ttf.rs`、`font` CLI）**：解析 `/disk/fonts/system.ttf` 真矢量轮廓与二次 Bézier 曲线，支持 `12px..=64px` 任意字号 17 级抗锯齿渲染并直驱 Ring-3 窗口标题。
  - **商用 Ring-3 GUI 组件库 SDK（`user/sdk/include/wmos_ui.h`、`SYS_WMOS_CLIPBOARD 514`、`SYS_WMOS_WIN_IME 515`）**：提供圆角卡片、按钮、滑块、进度条、标签栏、文本框、列表与系统剪贴板/中文 IME 联动，预置 `/home/wmos/Code/ui_kit_demo.c` 本机一键编译开窗。
  - **Ed25519 数字签名 `.wapp` 商业应用包与内核 TCC 强拦截（`pkg/wapp.rs`、`auth/keychain.rs`、`arch/syscall.rs`、`wapp` CLI）**：实现 `.wapp` 打包/Ed25519 验签/安装/沙箱运行闭环，未获授权的 Ring-3 应用访问用户文件/剪贴板/窗口由内核 `syscall` 直接拦截返回 `-EACCES (-13)`。
- **核心架构升级 Wave 1：硬件硬抢占 Ring-3 并发调度、ELF64 `.so` 动态链接器、`#PF` 按需分页/文件 `mmap` 与 `NX`/`SMEP`/`W^X`/`ASLR`（`v37.0.0`）**：
  - **定时器硬抢占 Ring-3 多进程并发调度器（`user/r3sched.rs`、`arch/idt.rs`、`preempttest`）**：PIT IRQ0 20 ms 时间片非自愿硬抢占切换独立 `CR3` 进程并完整保存/恢复 15 GPR、`IA32_FS_BASE` 与 512B `FXSAVE`/`FXRSTOR` SSE/x87 上下文（双纯计算 SSE2 进程并发零污染实测通过）。
  - **原生 ELF64 动态链接器与 `.so` 共享库生态（`user/elf.rs`、`/disk/lib/libwmos_math.so`、`ldd`/`dyntest`）**：支持 `ET_DYN` PIE 与共享对象 `DT_NEEDED`、`DT_HASH`/`DT_GNU_HASH`、`R_X86_64_RELATIVE`/`GLOB_DAT`/`JUMP_SLOT`/`64`/`COPY` 动态符号解析与 GOT/PLT 重定位。
  - **硬件 `#PF` 按需分页、文件 `mmap(fd)` 与 `NX`/`SMEP`/`W^X`/`ASLR`（`arch/cpu.rs`、`mem/vmm.rs`、`arch/syscall.rs`、`vmtest`）**：BSP 与全 AP 核开启 `EFER.NXE` 与 `CR4.SMEP`，严格实施 W^X 与 CSPRNG ASLR；支持大块匿名 `mmap` 真 `#PF` 懒分页、`mprotect`/`munmap` 与文件映射 `mmap(fd)`。
- **Phase D 商用旗舰收官：Wi-Fi WPA2 / 蓝牙 HCI、零知识 E2EE 云同步、TCC + 系统钥匙串、WebAssembly 1.0 + `<canvas>` 2D 与安卓双架构 APK（`v36.0.0`）**：
  - **802.11 Wi-Fi WPA2-PSK 4 次握手协议栈 & USB 蓝牙 HCI/BLE（`drivers/wifi.rs`、`drivers/bt.rs`、`wifi`/`bt` CLI）**：纯 Rust 实现 PBKDF2-HMAC-SHA1 (4096 轮 IEEE 官方向量验证)、PRF-384 推导 PTK 与 EAPOL-Key HMAC-SHA1-128 MIC 验签，以及 USB 蓝牙 HCI v5.x 命令封包与 BLE 邻近广播解码。
  - **零知识端到端加密云同步（`net/cloud.rs`、`tools/wmos_cloud_sync.py`、`cloud` CLI）**：本地 PBKDF2-HMAC-SHA256 派生主密钥并以 ChaCha20-Poly1305 加密文档/日历提醒/Cookie 后推送自托管服务端（服务端零知识不可见明文），支持跨设备拉取解密还原。
  - **苹果式 TCC 隐私权限与 ChaCha20-Poly1305 系统钥匙串（`auth/keychain.rs`、`keychain`/`privacy` CLI）**：`/disk/keychain.enc` 静态全加密凭证库 + `/disk/tcc.cfg` 按应用/能力细粒度授权控制。
  - **纯 Rust WebAssembly 1.0 MVP 解释器 + Chrome `<canvas>` 2D + 安卓双架构 APK（`user/wasm.rs`、`gfx/browser.rs`、`MainActivity.java`、`wasm` CLI）**：支持直接解码运行标准 `.wasm` 模块（预置 `/home/wmos/Code/fib.wasm`）与网页 `<canvas>` 2D 绘图渲染；`WMOS-Launcher.apk v36.0.0` 新增 `x86_64` / 原生 `ARM64 (AVF/QEMU)` 架构一键切换。
- **Phase C 现代硬件与原生 ARM64 架构飞跃：Linux `ext4` 读写、`VirtIO-GPU` 2D、ACPI/CPUID 电源与原生 `aarch64` 微内核（`v35.0.0`）**：
  - **纯 Rust 原生 Linux `ext4` 读写文件系统（`fs/ext4.rs`、`fs/mod.rs`、`ext4` CLI）**：完整实现 Superblock (`0xEF53`)、BGDT、Extent Tree (`0xF30A`) / 直接块、Inode/Block 位图分配与 `ext4_dir_entry_2` 目录读写，自动挂载至 `/ext4/`，支持 `ls /ext4`、`cat /ext4/...`、`write /ext4/...` 并经 Linux `debugfs` 回读校验。
  - **`VirtIO-GPU` (`0x1AF4:0x1050`) 2D 硬件显示驱动与 CPUID/ACPI 电源管理（`drivers/virtio_gpu.rs`、`arch/power.rs`、`gpu`/`power` CLI）**：完整实现 VirtIO-GPU 控制队列 2D 资源创建/绑定/Scanout/Flush 硬件链路；支持 CPUID 温度/HWP/睿频查询与 `power perf|balanced|eco` 电源档位热切换。
  - **原生 `aarch64-unknown-none` ARM64 微内核移植（`kernel-aarch64/`、`wmos-aarch64.bin`、`wmos-aarch64-avf.tar.gz`）**：纯 Rust Stable `#![no_std]` ARM64 内核（PL011 UART、ARM Generic Timer、VirtIO-MMIO 探测、SHA-256、交互式 `wsh-arm64` Shell 与 ARM PSCI `SYSTEM_OFF`），通过 CI Stage 7 `qemu-system-aarch64 -M virt -cpu cortex-a72` 真机引导校验。
- **Phase B 多任务应用生态基建：Ring-3 WindowServer 图形合成 IPC、C99 GUI SDK 与 POSIX `AF_UNIX`/`epoll`/`clone`/`futex`（`v34.0.0`）**：
  - **原生 Ring-3 WindowServer 窗口合成器与 C99 GUI App SDK（`gfx/winsrv.rs`、`arch/syscall.rs`、`user/sdk/include/wmos_gui.h`、`winsrv` CLI）**：新增 `SYS_WMOS_WIN_OPEN/PRESENT/POLL/CLOSE (510..=513)`，允许第三方 Ring-3 C99 应用创建带 macOS Sequoia 交通灯标题栏与实时键鼠事件分发的独立原生图形窗口；预置 `/home/wmos/Code/gui_demo.c` 支持本机 TinyCC 编译即开窗运行。
  - **完整 POSIX IPC、事件循环、共享内存线程与异步后台进程（`arch/syscall.rs`、`user/proc.rs`、`user/ipc_test.c`、`ipctest`）**：实现 `AF_UNIX` 命名套接字与 `socketpair`、`poll`/`ppoll`、`epoll_create1`/`epoll_ctl`/`epoll_wait`/`epoll_pwait`、`futex` 与共享 `CR3` `SYS_clone` 真实 Ring-3 线程；`spawn <elf> &` 支持非阻塞异步后台执行并可通过 `jobs`/`wait` 观测与回收。
- **Phase A 商用日用核心打磨：GB2312 全字库、连续整句拼音、Chrome v3、TCP 滑动窗口、4 通道混音与视频流预取（`v33.0.0`）**：
  - **GB2312 一级 `3,785` 字中文全字库 + 多音节连续整句拼音 IME（`tools/gen_cjk_font.ps1`、`gfx/font_cjk.rs`、`gfx/ime.rs`）**：自动光栅化全部 GB2312 一级常用汉字与 UI 符号；`PinyinIme` 词库扩至 140 组高频词并新增动态规划连续整句切分（如 `woshizhongguoren -> 我是中国人`）与自学习词频排序。
  - **Chrome v3 浏览器引擎（`net/cookie.rs`、`gfx/png.rs`、`net/{tcp,tls}.rs`、`gfx/browser.rs`）**：原生持久化 Cookie Jar（`/disk/cookies.cfg`，`chrome cookies [clear]`）、RFC 1952 GZIP + `Transfer-Encoding: chunked` 实时解压、`301/302/303/307/308` 自动重定向、CSS `border` 盒模型卡片以及 QuickJS `fetch(url)` 实时双通道 HTTP/HTTPS 网络桥接。
  - **TCP 4 段滑动窗口 + RTO 重传、4 通道 16-bit 饱和混音器与双缓冲视频流预取（`net/tcp.rs`、`drivers/audio.rs`、`gfx/player.rs`）**：TCP 发送支持 4 段流水线与 60-tick RTO 自动重传；音频驱动新增 4 通道 48 kHz 饱和混音（`audio mixtest`）；长视频流播放器新增中点预解码双缓冲零等待无缝切窗。
- **长视频分块连续流式播控、多文件 C99 `make` 构建与安卓原生超级终端伴侣（`v32.0.0`）**：
  - **突破 32 帧上限的长视频连续流式播控（`user/wmos_ffdec.c`、`gfx/player.rs`、`play --stream`）**：FFmpeg 插件新增视频/音频帧级精确 `start_ms` PTS 跳转，播放器自动按 16 帧时间窗连续衔接播放任意时长 MP4/MKV/WebM 并支持全局时间轴任意拖动跳转。
  - **多文件 C99 工程编译与原生 `make` 工具（`user/cc.rs`、`fs/mod.rs`、`make` CLI）**：`cc`/`gcc`/`tcc` 支持多 `.c` 文件联合编译链接；新增 `make [clean] [dir]` 解析 `Makefile`，预置多文件工程 `/home/wmos/Code/project/` 一键编译为 `/disk/bin/wmos_calc.elf` 原生命令。
  - **安卓 `WMOS-Launcher.apk v32.0.0` 原生内置超级终端 LAN 伴侣（`MainActivity.java`）**：零售安卓手机安装 APK 后即可零依赖直连电脑端 WMOS，支持一键 UDP `:19996` 设备发现、系统剪贴板无线推送与 TCP `:19997` (`WMOS-DROP1`) 文件隔空投送。
- **全算法 WebPKI TLS 1.3（RSA-2048/4096 + P-256 ECDSA）、macOS 调度中心虚拟桌面、音量 HUD、相册网格与优盘备份（`v31.0.0`）**：
  - **纯 Rust `#![no_std]` RSA-2048/4096（PKCS#1 v1.5 & RSASSA-PSS-SHA256）+ NIST P-256 ECDSA-SHA256 验签（`crypto/{rsa,p256,x509,ca}.rs`、`net/tls.rs`）**：零浮点 CIOS 蒙哥马利模幂与 P-256 Jacobian 射影椭圆曲线验签，完整验证全球真实互联网与企业内网 HTTPS 站点使用的 RSA-2048/4096、ECDSA P-256 与 Ed25519 证书链及 TLS 1.3 `CertificateVerify`，开机自动通过 RFC/NIST 自检与篡改拒收校验。
  - **macOS Sequoia 调度中心（Mission Control Spaces 1..4）与苹果音量 HUD 胶囊（`gfx/{desktop,plugin}.rs`、`space` CLI）**：4 套独立虚拟桌面支持 `F6`、`Ctrl+1..4`、顶栏 `[桌1..桌4]` 徽章与 `space <1..4|overview>` 实时切换与全屏窗口概览；调节音量/静音自动弹出 16 格毛玻璃苹果音量 HUD 胶囊。
  - **影音相册网格、一键隔空投送、优盘一键系统备份还原与安全弹出（`gfx/player.rs`、`fs/mod.rs`、`backup`/`usb` CLI）**：播放器新增 `[相册]` 3 列照片网格（`play gallery`）与 `[投送]` 一键局域网隔空投送；新增 `backup save|restore [/usb/wmos-backup.cfg]` 一键备份还原系统配置/日历提醒/自定义根 CA 及 `usb eject`/`usb mount` 安全弹出与重挂。
- **真实 PCIe USB 3.0 优盘、Chrome v2 交互网页引擎、苹果原生日历与 ACPI FADT 电源控制（`v30.0.0`）**：
  - **PCIe xHCI USB 3.0 Mass Storage（BOT/SCSI）与 `/usb/` 即插即用 FAT32（`drivers/xhci.rs`、`drivers/block.rs`、`fs/fat32.rs`、`usb` CLI）**：完整实现 USB Bulk-Only Transport（CBW/Data/CSW）与 SCSI `INQUIRY`/`READ CAPACITY(10)`/`READ(10)`/`WRITE(10)`，自动识别 GPT/MBR/超级软盘 FAT32 优盘并挂载为 `/usb/`；Finder 侧栏新增「USB 优盘」，影音/浏览器/文本编辑/TinyCC/终端（`usb info|ls|cat`、`ls /usb`、`blktest usb`）均可直接读写物理 U 盘文件。
  - **Chrome 浏览器 v2 引擎（`gfx/browser.rs`、`net/{tcp,tls}.rs`）**：新增内联 CSS 卡片颜色解析、远程 HTTP/HTTPS `<img src="...">` 实时解码渲染、可点击编辑网页 `<input>`（兼容全局中文拼音 IME）、`<button onclick="...">` Ring-3 QuickJS DOM 实时事件回调、`<form method="post|get">` 真实 HTTP/HTTPS `POST` 提交与 `chrome download <url>` 直存 `/home/wmos/Downloads/`。
  - **原生苹果 `日历与提醒 Calendar`（Dock #13，`gfx/calendar.rs`、`icons.rs`）**：动态显示当日 CMOS RTC 日期的红顶苹果图标、纯整数月历网格、支持全局中文拼音与 `/disk/reminders.cfg` 持久化的提醒清单、以及实时联动 **iOS 18 灵动岛** 与 **智能叠放/通知中心** 的番茄专注倒计时（`calendar`/`remind`/`timer`）。
  - **真实 ACPI FADT（`"FACP"`）与 DSDT `_S5` 硬件电源管理（`arch/acpi.rs`、`arch/cpu.rs`、`acpi` CLI）**：解析主板 FADT `PM1a_CNT_BLK`、DSDT `_S5` 与 `RESET_REG`，实现物理 PC 硬件级软关机与重启。
- **全局中文拼音输入法、真·局域网超级终端（隔空投送/通用剪贴板/任务流转）与智能交互（`v29.0.0`）**：
  - **系统级全局中文拼音输入法 + 触控软键盘内置候选条（`gfx/ime.rs`、`gfx/vkb.rs`、`ime` CLI）**：内置 76 组高频多字词组与 350+ 完整 A–Z 单音节（字库扩至 `1,266` 字模），按 `Ctrl+Space` 或点击触控软键盘 `[中/EN]` 即可在 **QQ、Chrome、便签、Finder 重命名与 Spotlight** 全域输入汉字并支持 UTF-8 剪贴板粘贴；实体键盘弹出浮动毛玻璃选词条，手机/平板触控软键盘顶部集成 iOS 风格中文候选条，macOS 顶栏同步亮起翡翠绿 `[拼]` 指示徽章。
  - **真·局域网超级终端 & 隔空投送（`net/superdev.rs`、`tools/wmos_superdevice.py`、`superdev`/`airdrop`/`drop`）**：基于真实 IPv4 UDP `:19996` + 双向 TCP `:19997` 实现局域网自动发现附近设备、**双向通用剪贴板同步**、**双向二进制文件隔空投送（WMOS Drop）** 与 **跨设备任务流转（Handoff）**；配备鸿蒙式毛玻璃 **超级终端雷达面板** 及零依赖跨平台 Python 伴侣脚本 `tools/wmos_superdevice.py`（可直接运行于 Windows/macOS/Android Termux 与 WMOS 互联）。
  - **iOS 18 智能叠放小组件、触摸滑动手势与主屏图标编辑重排（`gfx/plugin.rs`、`gfx/desktop.rs`）**：左上角 2×2 小组件支持点按切换「时钟 SMP 监控 / 天气日历 22°C / 超级终端实时雷达」；支持主屏左右滑切第 1/2 页、顶边下拉呼出控制中心/通知中心、底边上滑回主屏，以及右键/`device edit` 进入主屏图标互换整理模式。
- **苹果全形态生态精修：触控软键盘、多端接力、通知中心与自适应三端排版（`v28.0.0`）**：
  - **毛玻璃苹果触控虚拟软键盘（`gfx/vkb.rs`、`device kb`）**：专为手机（iOS 18）和平板（iPadOS 18）触控场景打造的 QWERTY / `123` 符号双页毛玻璃键盘，无需外接实体键盘即可在浏览器、QQ、终端、便签、Spotlight 与锁屏直接触控输入，iOS 单应用模式自动收缩窗口避让键盘高度。
  - **苹果多端接力（Continuity Handoff）、通知中心、全局亮度调节与触控锁屏（`gfx/desktop.rs`、`gfx/plugin.rs`）**：在 `Mac ↔ iPad ↔ iPhone` 间热切换时自动保留活跃任务并触发 Continuity 接力与灵动岛实时通知；点击顶栏时钟或运行 `device notif` 呼出滑出式毛玻璃通知中心与小组件抽屉；控制中心与系统设置集成真实全局屏幕亮度滑块（`40%..=100%`）与触控软键盘/锁屏快捷按钮；锁屏支持触控按钮、虚拟键盘与手机/平板一键快捷解锁。
  - **三端视觉细节与窄屏自适应（`plugin.rs`、`apps.rs`、`player.rs`、`chat.rs`、`desktop.rs`）**：macOS 与 iPadOS Dock 支持悬停图标上浮与浮动毛玻璃名称气泡；iPadOS 18 台前调度升级拟真交通灯缩略窗，分屏支持 **50/50 ↔ 65/35** 比例热切换与白色毛玻璃分隔抓手；iOS 18 SpringBoard 图标文字增加高对比深色毛玻璃衬底，新增第 2 页 **App 资源库（App Library）** 与页面指示点（`device page 1|2`）；系统设置重构为 4 分类自适应苹果侧栏/顶栏分组卡片；终端新增像素级软换行彻底消除窄屏截断，影音播放器与 QQ 窄窗自动优化侧栏空间。
- **物理 Windows PC 裸机实机启动与硬盘安装套件（`v27.0.0`）**：
  - **xHCI USB HID 键盘与鼠标实时驱动（`drivers/xhci.rs`、`keyboard.rs`、`mouse.rs`）**：在原有 xHCI USB 3.0 枚举基础上实现 Boot Protocol HID 键盘与鼠标 Interrupt IN 传输环与主循环实时轮询，让无 PS/2 接口的现代 Windows 台式机与笔记本直接用外接 USB 键盘/鼠标操作 WMOS。
  - **Realtek + Intel 主板有线网卡全覆盖（`rtl8169.rs`、`rtl8139.rs`、`e1000.rs`、`nic.rs`）**：新增主板最常见的 **Realtek RTL8168/8111/8169/8136/8125** PCIe 千兆网卡与 **RTL8139** 驱动，并将 Intel 驱动扩展至 `e1000e`（I217/I218/I219/82577/82579/I210/I211），插网线即可 `dhcp` 联网、浏览器上网与 QQ 聊天。
  - **实机硬件体检（`hwcheck`）与真实 GPT+FAT32 UEFI 硬盘安装器（`install`、`kernel/src/installer.rs`）**：终端运行 `hwcheck` 一键检测 CPU/SMP、内存、GOP 显示、SATA/NVMe 硬盘、USB HID 键鼠、有线网卡（并诚实检测 PCI Wi-Fi 边界）与声卡；运行 `install nvme --yes` 或 `install ahci --yes` 直接写入标准 Protective MBR、带 IEEE CRC32 校验的主/备 GPT、UEFI 合规 FAT32 EFI 分区及完整 WMOS 系统与 `/wmos-installed.txt` 回执，拔掉 U 盘即可独立冷启动！
  - **Windows 安全 U 盘写盘脚本与中文安装指南（`tools/wmos_flash_usb.ps1`、[docs/PC_INSTALL_GUIDE.md](docs/PC_INSTALL_GUIDE.md)）**：严格仅允许 `BusType=USB` 且非系统启动盘的 U 盘写入，内置 GPT/SHA-256 校验、大写 `YES` 确认与回读验证，零风险防止误刷电脑系统盘。
- **苹果三形态融合系统（macOS Sequoia / iPadOS 18 / iOS 18）与零 Root 安卓手机启动套件（`v26.0.0`）**：
  - **三端形态自动适配与热切换（`gfx/plugin.rs`、`gfx/desktop.rs`、`device` CLI）**：开机根据物理显示尺寸自动切换形态（竖屏 `h > w` 或 `w <= 640` 自动进入 **iOS 18**，平板尺寸自动进入 **iPadOS 18**，桌面宽屏进入 **macOS Sequoia**），支持通过 `device auto|mac|ipad|iphone|split|island|home`、控制中心三态切换栏、设置面板或 `F2` 实时热切换。
  - **iPadOS 18 台前调度与双屏分屏**：左侧 `108px` **台前调度（Stage Manager）** 4 槽毛玻璃最近应用卡片栏、顶栏 `••• 分屏` 胶囊一键触发 50/50 Split View、大尺寸触控悬浮 Dock、电池电量图标与底部 Home 指示条。
  - **iOS 18 灵动岛、SpringBoard 小组件与多任务切换器**：竖屏设备全幅原生渲染（横屏 PC 自动套用居中钛金属 iPhone 16 Pro 边框与快速切换栏）；顶部交互式 **灵动岛（Dynamic Island）** 实时联动音乐播放器显示正在播放的 MP3 曲目与微频谱（点击展开实时播控卡片）；主屏幕提供 2×2 **时钟/SMP 监控小组件** + **Apple Music 正在播放渐变小组件**、4×3 12 应用大图标网格、搜索胶囊、4 槽毛玻璃 Dock、全屏单应用视图与 **多任务卡片切换器**；控制中心同步集成真实 **Intel HDA 主音量滑块**。
  - **安卓手机零 Root 安装启动（`WMOS-Launcher.apk`、`tools/android/wmos_android_launcher.sh`、[docs/ANDROID_GUIDE.md](docs/ANDROID_GUIDE.md)）**：提供可直接安装到零售安卓手机（Android 8–15，零 Root）的签名版 **`WMOS-Launcher.apk`** 及 Termux/QEMU 移动脚本套件，支持一键下载最新 `wmos.img` 并以 `640×960` 竖屏 `bochs-display` UEFI GOP 引导真实 WMOS 内核直入 iOS 18 灵动岛桌面。
- **原生开箱 MP3 音乐流式播放与内置 TinyCC C99 本机编译运行体系（`v25.0.0`）**：
  - **零插件内置 MP3 解码 + 纯 Rust ID3/内嵌封面 + Intel HDA 连续流式播控（`wmos_mp3dec.c`、`drivers/audio.rs`、`gfx/media.rs`、`gfx/player.rs`）**：集成 `lieff/minimp3` 编译为内置纯 `x86-64-v1` `/disk/bin/mp3dec.elf`，任意 CBR/VBR MP3 无需插件即可开箱整首解码（最高 90 秒 / `12 MiB`）；内核原生解析 ID3v2.3/v2.4（歌名/歌手/专辑/年份与 `APIC` 内嵌 JPEG/PNG 专辑封面）与 ID3v1；升级 Intel HD Audio 为桌面定时器驱动的连续分片流式 DMA，播放器音频舞台全新呈现专辑封面/黑胶可视化、48 柱实时跳动频谱、`MM:SS/MM:SS` 进度条拖动与歌单自动切歌；新增 `mp3 [list|info|play|pause|resume|stop|seek|status]` 与 `music` 命令。
  - **系统内真实 TinyCC C99 本机编译器 + 轻量 WMOS C99 SDK（`/disk/bin/tcc.elf`、`/disk/sdk/`、`user/cc.rs`、`shell.rs`）**：内置纯 `x86-64-v1` 官方 Fabrice Bellard TinyCC 及自举编译的零依赖 WMOS C99 SDK（`crt0.o` + `libwmos.a` + `libtcc1.a` + 16 份 C99 标准头文件，完整支持 `printf`/`fopen`/`malloc`/`qsort`/SSE2 `math.h`/POSIX I/O）；支持 `cc`/`gcc`/`tcc <file.c> [-o out.elf]` 秒级编译为独立静态 `x86_64` ELF64 可执行文件、`run <file.c> [args...]` 或 `run -c "<C 片段>"` 一键编译运行，并将编译产物存入 `/disk/bin/<name>.elf` 后可直接作为系统原生命令跨冷重启调用（预置 `/home/wmos/Code/{hello.c,fib_sort.c,math_io.c}`）。
- **全能音视频解码与可插拔 Codec 插件架构（`v24.0.0`）**：
  - **可插拔编解码插件注册表（`gfx/codec.rs`、`codec` CLI、App Store `FFmpegCodec.plugin`）**：内置 `h264-baseline`（开箱直放）及 3 套可安装插件包（`ffmpeg-universal`、`codec-audio-hd`、`codec-webp-pro`），支持 ELF64 头与 SHA-256 完整性校验、`/disk/codecs.cfg` 跨冷重启持久化、本地自定义 ELF 安装（`codec install-file`）与网络远程拉取（`codec pull <http(s)://...>`）。
  - **真实官方 FFmpeg 7.1 Ring-3 全能解码插件（`user/wmos_ffdec.c` -> `/disk/plugins/wmos_ffdec.elf`）**：静态交叉编译纯 `x86-64-v1` `musl` 官方 `libavformat`/`libavcodec`/`libswscale`/`libswresample`，通过 `WMV2` 音画一体帧包同时输出双线性缩放 RGB24 帧与重采样 16-bit PCM 音轨直推 Intel HD Audio DMA，并支持按时间戳跳转（`av_seek_frame`）；将 Ring-3 用户栈扩至 `512 KiB`、动态内存上限扩至 `64 MiB`、FAT32 单文件读取上限扩至 `32 MiB`，并补齐 `pread64`/`pwrite64`/`sched_getaffinity`/`sysinfo`/`getrlimit`。
  - **缺插件自动识别与 GUI 一键安装即播（`gfx/media.rs`、`gfx/player.rs`）**：遇到 H.264 Main/High Profile（CABAC/B 帧）、H.265/HEVC、VP8/VP9、MKV/WebM/FLV/MPEG-TS、AAC/MP3/Opus/Vorbis/FLAC 或 WebP/渐进式 JPEG (`SOF2`) 时，未装插件自动弹出 macOS 风格插件提示卡（点击 `[一键安装插件并立即播放]` 或顶部 `[+装插件]` 按钮即刻激活并开播），已装插件全自动直放；镜像 `/disk/Media/` 预置 11 份实测样本（含 `high_aac.mp4`、`hevc_clip.mp4`、`cinema.mkv`、`web_vp9.webm`、`music.mp3`、`photo_pro.webp`、`prog_photo.jpg`）。
- **原生 MP4 / AVI / MOV / GIF / WAV 视频音频与 4K 照片播放系统（`v23.0.0`）**：
  - **Ring-3 真实 H.264/AVC MP4/MOV 解码器（`user/wmos_mp4dec.c` -> `/disk/bin/h264dec.elf`）**：静态 `x86-64-v1` `musl` 交叉编译开源 ISO/IEC 14496-10 `h264bsd` 与完整 ISO BMFF（`ftyp`/`moov`/`trak`/`stbl`/`avcC`/`stsz`/`stco`/`co64`/`stsc`/`stts`）解复用器，结合内核新增的 Ring-3 可写文件与 `writev` 系统调用（`arch/syscall.rs`），将标准 H.264 Baseline MP4/MOV 真实解码为紧凑 RGB888 帧包供桌面实时渲染。
  - **统一纯整数多媒体引擎（`gfx/media.rs`、`gfx/gif.rs`、`gfx/jpeg.rs`、`drivers/audio.rs`）**：原生支持 **MP4/MOV（H.264/AVC + 内核 MJPEG + PCM 音轨）**、**AVI（RIFF MJPEG + 8/16-bit PCM，JPEG 补齐 Annex-K 默认霍夫曼表兼容无 DHT 流）**、**多帧动态 GIF89a（含透明色与帧延迟，预置 `/home/wmos/Movies/aurora_anim.gif`）**、**WAV PCM 音频（纯整数重采样至 48 kHz 立体声直推 Intel HD Audio DMA + 48 柱频谱波形）** 及 **7 种最高 4K 照片格式**（`.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm`）；镜像 `/disk/Media/` 预置 `ffmpeg` 生成的标准 `demo_h264.mp4`、`clip_mjpeg.mp4`、`retro_mjpeg.avi` 与 `chime.wav`。
  - **macOS Sequoia `影音播放 Media` 原生 GUI（`gfx/player.rs`，Dock #12，`MediaPlayer.app`）**：配备 4×4 超采样珊瑚紫播控 Squircle 图标、可折叠媒体库边栏（`All`/`Vid`/`Pic`/`Aud` 筛选与格式色标）、顶部编解码/分辨率 HUD、照片 90° 旋转与一键 `[设为壁纸]`、可点击进度条拖动、QuickTime 风格播控栏与快捷键（`Space`/`Left`/`Right`/`L`/`R`/`S`/`M`）；Finder 双击、Spotlight、桌面快捷方式与终端 `play`/`media`/`mediainfo`/`ffprobe`/`open` 全链路打通。
- **企业级零信任安全体系：Ed25519、WebPKI CA、签名 OTA、QQ E2EE 与 HMAC 控制面（`v22.0.0`）**：
  - **纯 Rust `#![no_std]` FIPS 180-4 SHA-512 & RFC 8032 Ed25519（`crypto/{sha512,ed25519}.rs`）**：零依赖零浮点实现 GF($2^{255}-19$) 扭曲爱德华兹曲线签名与验签，开机自动通过 RFC 8032 §7.1 测试向量与篡改拒绝自检（`[wmos] crypto ed25519 selftest ok`）。
  - **商业 WebPKI 根 CA 信任库与 TLS 1.3 Ed25519 链/握手验签（`crypto/ca.rs`、`net/tls.rs`、`gfx/browser.rs`）**：内置 ISRG Root X1、DigiCert Global Root G2、GTS Root R1、GlobalSign Root CA，并支持通过 `ca [list|add|rm|verify]` 持久化自定义企业根证书至 `/disk/ca_roots.cfg`；对 Ed25519 签发证书 `TBSCertificate` 与 TLS 1.3 `CertificateVerify` 执行真实密码学验签，Chrome 地址栏展示翡翠绿 `TLS 1.3 CA` 徽章。
  - **Ed25519 防篡改签名 OTA（`ota/mod.rs`）**：支持 `ota status|pubkey <64-hex>|strict <on|off>`（持久化 `/disk/ota_pub.key`），与 OpenSSL Ed25519 分离 `.sig` 签名互通校验并在篡改签名时强制拒收。
  - **`WMOS QQ` 端到端加密与零信任 HMAC-SHA256 `:8080` 控制面（`net/{chat,httpd}.rs`、`gfx/chat.rs`、`tools/*.py`）**：`qq e2ee [on|off|key|status]` 与聊窗 `[E2EE]` 按钮启用 X25519 + HKDF-SHA256 + ChaCha20-Poly1305 密文通信（中继服务器全程零知识不可见明文）；`:8080` API 新增 `httpd auth on|off` 与 `httpd token <secret>` 强制校验常量时间 `X-WMOS-Auth: hmac-sha256=<hex>` 签名（`tools/wmos_agent_sdk.py --auth-token`）。
- **现代桌面外设与多媒体：PCIe USB 3.0 xHCI 与 Intel HD Audio / AC97（`v21.0.0`）**：
  - **PCIe USB 3.0 xHCI 控制器与 USB 设备枚举（`drivers/xhci.rs`）**：支持 xHCI 控制器复位、DCBAA/Command Ring/Event Ring 初始化、`NO_OP` 硬件自检、Root Hub 端口复位以及真实 `ENABLE_SLOT`/`ADDRESS_DEVICE`/`GET_DESCRIPTOR` USB 枚举，终端新增 `lsusb` 查看 VID/PID/速率与类别。
  - **Intel HD Audio & AC97 纯整数 48 kHz 立体声音频（`drivers/audio.rs`）**：通过 CORB/RIRB 自动发现 Codec、DAC 与输出 Pin，内置零浮点纯整数正弦查找表合成纯音与三和弦提示音经 BDL DMA 输出，提供 `audio [info|beep|chime|vol <0..100>|mute|unmute]` 与活动监视器 `USB/Aud` 实时状态。
- **多进程 POSIX 子系统与 Per-CPU 无锁跨核工作窃取运行队列（`v20.0.0`）**：
  - **Ring-3 POSIX 进程表、真实管道 IPC 与父子进程派生/回收**：新增 32 槽 POSIX 进程控制表（`PID >= 100`/`PPID`/`UID`/`GID`/`CPU`/退出码/stdout）与 4 层独立 32 KiB `SYSCALL_STACKS` 嵌套恢复；实现 `pipe`/`pipe2`、`dup`/`dup2`、`sched_yield`、`wait4`、`kill`、`getppid`、`sched_getcpu` 与 `SYS_WMOS_SPAWN`，内置纯 `x86-64-v1` `musl` 实测程序 `/disk/bin/proc_test.elf`（`proctest`）验证管道读写与父子进程回收，终端新增 `spawn`、`jobs`、`wait`、`kill`、`proctest`。
  - **Per-CPU 无锁运行队列与 Work Stealing**：为每颗 CPU 核配备 8 槽无锁环形运行队列，空闲 AP 自动原子窃取繁忙核作业；支持 `smp runq` 并发测试 16 项偏置作业，并在 `lscpu` 与活动监视器实时展示每核 `STEALS`/`RUNQ` 与进程数。
- **商业硬件扩展与多核 SMP 引擎：ACPI/APIC 多核、硬件抢占调度与 NVMe/VirtIO 云驱动（`v19.0.0`）**：
  - **多核 x86_64 SMP 与硬件 IPI 引擎**：解析 ACPI MADT 与 Limine `MpResponse`，映射 Local APIC（xAPIC）并探测 IOAPIC，唤醒全部 AP 核心（支持最多 16 核）并启用每核 APIC 周期定时中断（Vector `64`）与硬件 IPI（Vector `65`），内置无锁多核 SHA-256 并行计算线程池；终端提供 `lscpu`（完整 ACPI/APIC/每核统计）与 `smp bench`（多核硬件 IPI 并行跑分）。
  - **硬件定时器优先级抢占调度**：基于 PIT IRQ0（100 Hz）实现安全 Ring-0 优先级时间片抢占（`CRIT=60ms` / `NORM=30ms` / `IDLE=10ms`，自动跳过 Ring-3 SSE2 态以保护用户 XMM 寄存器），支持 `sched [preempt on|off]` 动态切换并在 `ps`/活动监视器中实时观测抢占次数。
  - **原生 PCIe NVMe 1.4 SSD、VirtIO 1.0 Block/Net 与云主机即开即用**：新增完整 NVMe 1.4 固态硬盘驱动、VirtIO 1.0 Modern PCI 块存储与网络驱动及 `drivers/block.rs` + `drivers/nic.rs` 统一抽象层，可在无 AHCI/e1000 的 AWS/GCP/阿里云/KVM 虚拟机上直接经 `virtio-blk` 挂载 FAT32 `/disk/` 并经 `virtio-net` 获取 DHCP 与联网；支持 `blktest <nvme|virtio|ahci>` 实时硬件 DMA 校验。
- **商用安全底座：原生 RFC 8446 TLS 1.3 / HTTPS、PBKDF2 多用户锁屏与持久化 FAT32 LFN（`v18.0.0`）**：
  - **纯 Rust `#![no_std]` 原生 RFC 8446 TLS 1.3 / HTTPS 加密栈**：零外部依赖实现 `HMAC`/`HKDF`/`PBKDF2-SHA256`、`X25519`、`ChaCha20-Poly1305`、`AES-128-GCM`、X.509 DER 证书解析（CN/Issuer/SAN/RTC 有效期/SHA-256 指纹）与开机全套 RFC/NIST 自检（`[wmos] crypto tls13 selftest ok`）。WMOS Chrome 现可直接加密访问 `https://` 站点（显示翡翠绿 `TLS 1.3` 徽章与证书详情卡并自动在 Ring-3 QuickJS 执行加密网页内的 `<script>`）；终端提供 `curl [-I] [-o <file>] <url>`、`https <url>` 与 `tls <selftest|inspect|pin|unpin|pins>`（支持 `/disk/tlspins.cfg` 持久化指纹钉扎）。
  - **多用户认证、RBAC 权限与 macOS Sequoia 毛玻璃锁屏**：内置 `root`（`uid=0`）与 `wmos`（`uid=1000`，默认密码 `wmos`），采用随机盐 1000 轮 `PBKDF2-HMAC-SHA256` 落盘 `/disk/users.cfg`；支持 `useradd`、`userdel`、`passwd`、`su`、`sudo`、`audit` 与 `lock`（全屏毛玻璃锁屏，严格拦截键鼠直至输入正确密码解锁）。
  - **商用级持久化 FAT32 嵌套子目录与 VFAT 长文件名（LFN）**：支持在 `/disk/` 下创建最多 4 层嵌套子目录（`mkdir /disk/projects`）与任意长文件名读写删除（自动生成标准 VFAT `0x0F` LFN 与短名校验和，Windows/macOS/Linux `mtools` 原生可见并跨冷重启持久化，同时保护 `/disk/EFI` 与 `/disk/boot`）。
- **硬件隔离 Ring-3 真实官方 QuickJS ES2023 JavaScript 引擎与 Linux/`musl` 兼容层（`v17.0.0`）**：
  - **Ring-3 硬件 SSE2/x87 + ~35 项 Linux/`musl` 系统调用**：内核继续保持 100% 纯整数无浮点，同时为 Ring-3 开启硬件 SSE2/x87（`[wmos] fpu+sse2 ring3 ok`）、`256 KiB` System V AMD64 栈（完整 `argc`/`argv`/`envp`/`auxv`）及 `brk`/`mmap`/`mremap`/`arch_prctl(FS_BASE)`/`writev`/`openat`/`fstat`/`clock_gettime`（硬件 RTC 时间戳）/`getrandom`/`exit_group` 等标准调用，直接运行静态 `musl` Linux x86_64 ELF64 程序。
  - **真实官方 Fabrice Bellard QuickJS ES2023（`/disk/bin/qjs.elf`）**：静态编译官方 `bellard/quickjs`（含完整 IEEE-754 `f64` 浮点、`Math`、`JSON`、`RegExp`、`Promise` 微任务、闭包、`BigInt`、`Date` 与死循环/内存安全限额），终端直接支持 `js` / `qjs` / `node`（如 `js /home/wmos/Documents/demo.js`、`js -e "Math.sqrt(2).toFixed(6)"`）。
  - **WMOS Chrome 实时 `<script>` 执行**：浏览含内联 `<script>` 的网页时自动在 Ring-3 QuickJS DOM 模式运行 `console.log` / `document.write` / `document.getElementById().innerText` 并将实时计算结果直接排版显示在网页中。
- **`WMOS QQ`（企鹅聊）局域网 + 广域网双模实时聊天软件（`v16.0.0`）**：
  - **局域网零配置直连（UDP `:19999`）**：内置 `BEACON`/`PONG` 自动发现局域网在线好友，支持 `#lan-hall` 局域网大厅群聊、指定 IP 点对点私聊与经典 QQ 窗口震动（`NUDGE`），无需任何中心服务器。
  - **广域网跨网畅聊（TCP `:19998` + 域名解析）**：通过事件驱动持久 TCP 状态机与 RFC-1035 DNS 接入部署在公网 VPS 或任意主机的 [tools/wmos_chat_relay.py](tools/wmos_chat_relay.py) 中继服务器，支持 `#world` 广域网广场群聊、UIN 好友私聊、实时在线好友名单、20 秒心跳保活与跨平台 Linux/macOS/Windows 终端直连互通。
  - **QQ NT 风格桌面客户端与命令行全套控制**：Dock 第 11 个应用配备 4×4 抗锯齿红围巾企鹅 Squircle 图标，采用三栏布局（在线/忙碌/离开状态、未读红点列表、蓝/灰圆角气泡、表情芯片、震动按钮与广域网服务器栏）；配置自动持久化至 `/disk/qq.cfg`，聊天记录归档至 `/home/wmos/Documents/qq_history.log`；终端提供 `qq`/`chat` 全套子命令（`qq lan scan|send|dm`、`qq wan connect|send|disconnect`、`qq nick`、`qq status`、`qq open`）。
- **Chrome Omnibox 焦点隔离、透明自研引擎与面向域名/IP 的 `ping`/`telnet`/`nslookup`/`dns`（`v15.0.0`）**：
  - **诚实的浏览器内核定位**：WMOS 内置浏览器为纯 Rust `#![no_std]` 自研 **`WMOS MiniHTML v15.0`** 引擎（支持真实 DNS 解析、带 `Host:` 头的 `HTTP/1.0` 网页抓取排版与本地 4K 相片预览），**并非** Google 官方 Blink + V8 Chromium 内核（无裸机 TLS 1.3 与 JavaScript 引擎；访问 `https://` 站点可通过 `chrome --proxy <ip:port>` 转发）。
  - **彻底修复输入网址窜入终端问题**：激活 Chrome 窗口时键盘焦点严格归浏览器所有，启动/新建标签/`Ctrl+L`/点击地址栏或新标签搜索框自动聚焦并蓝底全选 Omnibox，在 Chrome 内直接键入字符即可输入网址并支持 `Ctrl+A`/`Ctrl+C`/`Ctrl+V`，绝不再透传回 `Terminal`。
  - **真实域名与 IP 网络工具链**：共享 RFC-1035 UDP DNS 解析器（支持 DHCP Option 6 与 `cfg.dns -> 10.0.2.3 -> 1.1.1.1 -> 8.8.8.8` 自动回退），提供 `ping [-c N] <域名|URL|IP>`（修正旧版 RTT 误乘 `10` 问题、支持发收统计）、交互式与单次 RFC-854 `telnet [-q] <域名|IP> [端口=23] [命令]`（自动处理 IAC 协商与 `telnet>` 实时会话）、`nslookup <域名> [dns_ip[:port]]`、`dns [ip[:port]]` 及域名版 `http <域名|IP> [端口] [路径]`。
- **跨平台 Google Chrome 兼容与原生 Chrome-UI 网页/相片浏览器（`v14.0.0` -> `v15.0.0`）**：
  - **Linux / macOS / Windows 跨平台安装兼容**：应用商店扩至 `9` 款（新增 `Google Chrome` / `GoogleChrome.app`），同时支持 Linux（`apt install google-chrome-stable`、`dpkg -i *.deb`）、macOS（`brew install --cask google-chrome`、`hdiutil attach *.dmg`）与 Windows（`winget install Google.Chrome`、`.exe`/`.msi` 安装并写入 `/Program Files/Google/Chrome/chrome.exe`）；`/home/wmos/Downloads/` 预置三端安装包示例；`Finder` 支持双击直接安装。
  - **原生 macOS Chrome 风格浏览器（`gfx/browser.rs`，Dock 第 10 个应用）**：配备 4×4 超采样 4 色 Google Chrome 图标、最多 4 个圆角标签页、可编辑 Omnibox 地址栏（`Ctrl+L/T/W/R`）、书签栏、`chrome://newtab|version|bookmarks`、`http://` 真实 e1000 TCP + UDP DNS（`10.0.2.3:53`）网页抓取与纯整数 HTML 排版、`https://` 诚实 TLS 边界提示与一键 HTTP/代理回退（`chrome --proxy <ip:port>`），以及 `file:///` 本地 4K 相片预览与一键 `[设为桌面壁纸]`。
  - **透明技术边界**：未修改的 300+ MB 官方 Linux/macOS/Windows Chromium 二进制依赖数百项宿主系统调用、glibc/Cocoa/Win32 GUI 与 GPU Skia，无法直接运行在 `#![no_std]` 裸机微内核上；WMOS 通过跨生态包管理接口 + 原生纯 Rust Chrome-UI 浏览器提供立即可用的桌面浏览与本地 4K 看图体验。
- **7 格式 4K UHD 相片壁纸引擎与 4×2 可视化壁纸图库（`v14.0.0` 新增）**：
  - **支持 7 种常见相片格式与 4K UHD（`3840×2160`）**：内核堆上限扩至 `128 MiB`（`MAX_PAGES = 32768`），双缓冲上限扩至完整 4K（`8_847_360` 像素）；新增纯整数 `#![no_std]` Baseline JPEG（`gfx/jpeg.rs`）、GIF87a/89a（`gfx/gif.rs`）、TGA 解码器与流式 4K PNG 解码（`gfx/png.rs`），通吃 `.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm`（最高 `4096×4096`），开机默认加载内置 `3840×2160` 4K JPEG 风景壁纸 `sequoia_4k.jpg`（附 `alpine_sunset.jpg`、`ocean_wave.gif`）。
  - **UI 精修与 4K 适配**：`Settings` 升级为 4×2 实时预览缩略图壁纸图库并展示屏幕分辨率档位（HD/2K/4K）与源图格式/尺寸；`Finder` Quick Look 与 Bento 控制中心同步显示相片格式与 `4K` 标识；`MacOsPlugin` 适配 10 图标 Dock 与 `>=2560px` 4K 图标缩放。
- **Apple macOS Sequoia 像素级 UI 质感升级（`v13.0.0` / `v13.0.1`）**：
  - **纯整数真毛玻璃模糊与 4×4 抗锯齿**：全幅满铺双线性插值高清壁纸 + 实时 2-Pass 可分离盒式模糊毛玻璃菜单栏、悬浮 Dock、Bento 控制中心、Launchpad、Spotlight 与右键菜单；全部窗口与按钮启用 4×4 超采样抗锯齿圆角、空心外环柔化投影、`28px` 渐变高光标题栏、`12×12` 抗锯齿交通灯与 `13×19` 黑底白边苹果指针光标。
  - **原生 Squircle 像素图标库（`gfx/icons.rs`）**：内置全部 10 个 Dock 应用（含全新 4 色 Google Chrome）、9 款商店应用与桌面图标（铝制磁盘、雪山相册、空/满纸团金属网格废纸篓、Aqua 蓝文件夹）及顶栏矢量微图标。
  - **Bento 毛玻璃控制中心与中文防截断排布**：右上角控制中心采用 2×2 玻璃磁贴（网络/HTTP/语言/主题）+ 实时壁纸预览缩略图与格式/4K 标识 + 图形化分屏控制；顶栏动态宽度与悬层遮挡守护彻底消除中文截断与玻璃覆写。
- **原生中文 UTF-8 显示、双语切换与拼音输入法（`v12.0.0` -> `v22.0.0`）**：
  - 由 `tools/gen_cjk_font.ps1` 自动生成 `949` 个常用汉字与中文标点 `12×12` 点阵字模，支持中英混排自适应间距与裁剪；顶部菜单栏 `[中/EN]`、`Settings` 或终端 `lang zh|en` 一键切换中/英双语并持久化至 `/disk/lang.cfg`；`TextEdit` 按 `Ctrl+Space` 开启内置拼音候选词输入中文。
- **PNG 原生编解码 + Linux/macOS 壁纸与双生态软件兼容（`v12.0.0` 新增）**：
  - 纯整数 `#![no_std]` `gfx/png.rs` 支持 PNG 壁纸（预置 `cupertino.png` 及 `/System/Library/Desktop Pictures/`、`/usr/share/backgrounds/`），兼容 Linux `gsettings`（支持 `file://` URI）、`feh` 及 macOS `osascript` / `wallpaper`。
  - 商店扩充至 `8` 款应用（新增 `neovim` 与 `weather`），安装同时落盘 `/Applications/<Name>.app`（`Info.plist`）与 `/usr/share/applications/<id>.desktop` + `/usr/bin/<id>`；支持 `apt`/`apt-get`/`dpkg -i *.deb`、`hdiutil attach *.dmg`、`xdg-open` 与 `Finder` 双击安装/启动。
- **macOS Sequoia 控制中心、Launchpad 与窗口平铺（`v12.0.0` 新增）**：
  - 顶部 `[CC]` 控制中心聚合网络/HTTP、语言、壁纸与左/右/全屏窗口平铺；按 `F5` 或点击控制中心打开全屏 `Launchpad` 启动台；支持 `osascript -e 'display notification ...'` 顶部通知横幅。

- **完整鼠标交互、窗口缩放、智能回收站与 `Alt+Tab`（`v11.0.0`）**：
  - **PS/2 IntelliMouse 滚轮与 `Alt+Tab`**：启动自动探测 4 字节滚轮协议（`[wmos] mouse wheel=on|off`），支持 `Terminal` 历史回看与 `Finder` 列表/网格滚轮滚动；`Alt+Tab` 快速循环前置活动或最小化窗口。
  - **窗口角部缩放与双击启动**：所有活动窗口右下角提供 3 点缩放抓手支持拖拽调整大小；`Finder` 支持 500ms 内双击直接打开文件夹、文本、图片或 `.app`。
  - **智能回收站与跨应用剪贴板**：支持非系统目录移入/还原 `.Trash` 并按原始父路径自动还原；桌面 `Trash` 图标在非空时显示橙色桶身与红色计数角标，右键支持 `Empty Trash`，拖拽桌面快捷方式/文件图标落入 `Trash` 即可移除；新增 `gfx/clipboard.rs` 打通 `TextEdit`（`Ctrl+C`/`Ctrl+V`）与 `pbcopy`/`pbpaste`。

- **真图片壁纸引擎与 `Paint -> 壁纸` 工作流（`wallpaper.rs` & `fb.rs`）**：
  - 纯整数 `#![no_std]` 支持未压缩 `24/32-bit BMP` 与二进制 `P6 PPM` 图像解析及 `Cover` / `Stretch` / `Tile` 三种适配，在 `/home/wmos/Pictures/` 预置 `sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`。
  - 支持多入口切换壁纸：桌面右键 `Next Wallpaper`、`Settings` 壁纸面板、`Finder` 选中 `.bmp`/`.ppm` 实时显示 `40x28` 缩略图与 `[Set BG]` 按钮、`Paint` 画板一键 `[Save]` / `[SetBG]`、以及终端 `wallpaper set|fit|pull`，状态自动持久化至 `/disk/wall.cfg`。
- **桌面图标网格、右键菜单与软件快捷方式（`shortcuts.rs` & `desktop.rs`）**：
  - 桌面预置 `WMOS Disk`、`Pictures`、`App Store`、`Trash` 4 个系统图标，支持左键单击选中、双击启动、拖拽网格重排、`F4` / 顶栏 `[DT]` 显示桌面，以及空白区/图标上右键弹出上下文菜单（新建桌面文件夹/笔记、切换壁纸、清理网格、移除快捷方式）。
  - **安装即设快捷方式**：在 `App Store` 点击 `[+DT]` 或开启 `[AutoDT]`、在 `Finder` 点击 `[+DT]`、或在终端使用 `brew install <id> --desktop` / `shortcut add <target>`，均可生成 `/home/wmos/Desktop/<id>.lnk` 并在桌面绘制带角落角标的快捷方式，状态保存于 `/disk/desk.cfg`（卸载 `.app` 自动清理关联快捷方式）。
- **macOS Sequoia 视觉文件操作与软件商店（`Finder`、`App Store` & `pkg/mod.rs`）**：
  - **Sequoia `Finder`（`FilesApp`）**：左侧集成 9 项收藏边栏（`All Root` / `Desktop` / `Home` / `Documents` / `Pictures` / `Downloads` / `Apps` / `Disk` / `Trash`），工具栏支持 `<` 返回、`Open`、`+Dir`、`+New`、`Copy`、`Paste|Empty`、`Ren`（键盘行内重命名）、`Trash|Rest`（移入/还原废纸篓）、`Grid|List` 及 Quick Look 预览栏。
  - **可视化 `App Store` 与 `/Applications/<Name>.app` 包管理器**：预置 `9` 款开箱即用软件（含 `Google Chrome`、`HelloApp.app`、`SysBench.app`、`WorldClock.app`、`MarkNote.app`、`DevTools.app`、`HomeDash.app`、`Neovim.app`、`Weather.app`），安装自动生成 `Info.plist`、`.desktop` 与 Windows 兼容入口并持久化至 `/disk/apps.cfg` 跨冷重启恢复。
- **macOS 风格个人桌面与可插拔 UI 外壳框架（`kernel/src/gfx/plugin.rs` & `desktop.rs`）**：
  - **开箱即用个人模式**：启动后默认 `[wmos] httpd standby (personal mode)`、`[wmos] pkg ok`、`[wmos] wallpaper ok`、`[wmos] shortcuts ok` 与 `[wmos] ui plugin=macos`。
  - **4 套热插拔 `UiShellPlugin` 界面外壳**（`macos`、`classic`、`terminal`、`kiosk`）与 4 套主题（`Dark`、`Light`、`Ocean`、`Amber`），支持 `F1` Spotlight（含壁纸/软件包检索）、`F2` 切 UI、`F3` 切主题、`F4` 显示桌面。
- **跨生态兼容 POSIX Shell 与树形目录（`143` 条指令）**：
  - 完整兼容 `;`/`&&`/`|` 管道、`>`/`>>` 重定向、`$VAR`/`$?`/`~`、`alias`，支持 `codec`/`play`/`media`/`mediainfo`/`ffprobe`/`ca`/`ota`/`httpd auth|token`/`qq e2ee`/`lsusb`/`audio`/`spawn`/`jobs`/`wait`/`kill`/`proctest`/`lscpu`/`smp [bench|runq]`/`sched`/`blktest`/`curl`/`https`/`tls`/`useradd`/`userdel`/`passwd`/`su`/`sudo`/`lock`/`audit`/`js`/`qjs`/`node`/`qq`/`chat`/`ping`/`telnet`/`nslookup`/`dns`/`winget`/`chrome`/`google-chrome`/`apt`/`apt-get`/`dpkg`/`brew [--cask]`/`hdiutil`/`xdg-open`/`gsettings`/`feh`/`osascript`/`locale`/`lang`/`launchpad`/`controlcenter`/`wallpaper`/`shortcut`/`desktop`/`pkg`/`installer`/`trash` 等 `143` 条指令。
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
  - **Intel e1000 NIC + IPv4/ARP/DHCP/DNS/ICMP/UDP/TCP/Telnet/HTTP/MQTT/Modbus-TCP**：支持 e1000 DMA 收发环、`DHCP`（含 Option 6 DNS）、共享 RFC-1035 UDP DNS、`http_get_body_host`（带真实 `Host:` 头，`512 KiB` 上限）、RFC-854 `TelnetSession`、MQTT 3.1.1 QoS-0 `PUBLISH` 以及 **Modbus/TCP FC `0x03` / FC `0x06`**。
  - **IoT 设备中心与 Fleet 数字标牌（`iot/mod.rs` & `iot/fleet.rs`）**：内置 4 类设备链路（`lamp` HTTP、`ac` MQTT、`plug` UDP、`mcu` COM2 UART）与远程标牌同步 `fleet sync`。
- **双缓冲 10 窗口个人桌面与跨生态 POSIX 兼容终端**：
  - **可插拔 UI 外壳、4K 相片壁纸与桌面图标**：默认加载 `macOS Desktop` + `sequoia_4k.jpg`（`3840×2160` 4K JPEG）壁纸与 4 项系统桌面图标，支持 `F1` Spotlight、`F2` 切 UI、`F3` 切主题、`F4` 显示桌面、`F5` 启动台、`ui use <id>`、桌面右键菜单与快捷键拖拽。
  - **`Terminal`（兼容 Mac / Linux / Windows `winget` 常用命令 + 可插拔影音解码 / USB xHCI / HDA 音频 / 多进程 POSIX / SMP/NVMe/VirtIO / 原生 TLS 1.3 HTTPS / 多用户权限 / QuickJS ES2023 / QQ 聊天 / 域名网络 / Chrome / 4K 壁纸 / 包管理 + 管道/重定向 + Tab 补全，共 `143` 条命令）**：
    - POSIX 文件、目录与废纸篓：`pwd`、`cd`、`ls [-l|-a|-la] [path]`、`mkdir [-p]`、`rmdir`、`cp`、`mv`、`rm [-r]`、`trash <list|put|move|restore|empty>`、`touch`、`cat`、`write`、`append`、`head`、`tail`、`wc`、`grep [-i|-n]`、`find`、`diff`、`sort`、`uniq`、`tee`、`hexdump`/`xxd`、`tree`、`stat`、`sha256`、`df`
    - 跨生态桌面、全能影音插件、Chrome、4K 壁纸与软件包集成：`codec [list|install|install-file|pull|rm]`、`play [--decode] [path|list] [start_ms]`、`media`、`mediainfo`/`ffprobe`、`chrome`/`google-chrome`、`winget`、`apt`/`apt-get`/`dpkg`、`brew [--cask]`、`hdiutil`、`xdg-open`、`gsettings`、`feh`、`osascript`、`locale`/`lang`、`launchpad`、`controlcenter`、`wallpaper`、`shortcut`、`desktop`、`pkg`、`installer`、`sw_vers`、`uname [-a]`、`neofetch`、`ui [list|info|use <id>]`、`defaults [read|write]`、`theme <dark|light|ocean|amber>`、`spotlight`、`open <monitor|term|finder|notes|calc|paint|store|settings|iot|chrome|qq|media|url|.app|file>`、`pbcopy`、`pbpaste`、`kiosk <start|stop|ro on|ro off>`
    - 多进程、外设音频、多核硬件、账号与系统：`lsusb`、`audio [info|beep|chime|vol|mute]`、`spawn`、`jobs`、`wait`、`kill`、`proctest`、`lscpu`、`smp [bench|runq]`、`sched [preempt on|off]`、`blktest <nvme|virtio|ahci>`、`useradd`、`userdel`、`passwd`、`su`、`sudo`、`lock`、`audit`、`help`、`man`、`which`、`info`、`about`、`whoami`、`hostname`、`id`、`env`、`export`、`unset`、`alias`、`unalias`、`history`、`mem`、`free`、`date`、`uptime`、`cal`、`ps`、`top`、`wdt`、`lspci`、`disks`、`lsblk`、`sleep`、`true`、`false`、`seq`、`expr`、`echo`、`clear`、`reboot`、`poweroff`/`shutdown`
    - 网络、TLS 1.3、JS 引擎、聊天、IoT 与沙箱服务：`curl`、`https`、`tls`、`js`、`qjs`、`node`、`httpd [status|start|stop]`、`ifconfig`、`ip`、`dhcp`、`ipset`、`dns`、`nslookup`、`ping`、`telnet`、`qq`、`chat`、`udp`、`http`、`mqtt`、`modbus`、`mcu`、`iot`、`ota`、`fleet`、`license`、`appliance`、`snap`、`sandbox`、`exec`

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
├── android/
│   └── wmos-launcher/            # 零 Root 安卓启动器 APK 源码工程（com.wmos.launcher + scripts/build-apk.sh）
├── tools/
│   ├── wmos_flash_usb.ps1        # Windows 安全 USB 启动盘写盘脚本（仅限 BusType=USB 非系统盘 + GPT/SHA-256 校验）
│   ├── android/wmos_android_launcher.sh  # 安卓 Termux + QEMU + UEFI 竖屏真核一键启动脚本
│   ├── wmos_agent_sdk.py         # 纯标准库 Python 3 AI Agent 沙箱客户端与 --smoke-test 套件
│   ├── wmos_chrome_microvm_guest.c   # 纯整数 C99 Linux Chrome MicroVM Guest 守护进程（Xvfb + WMFB/WMIN 桥接与 --self-test）
│   ├── wmos_build_linux_chrome_disk.sh # 离线 Linux Chrome MicroVM 镜像构建脚本（dry-run / alpine-chromium / debian-chrome）
│   └── wmos_chat_relay.py        # 纯标准库 Python 3 WMOS QQ 局域网 UDP :19999 / 广域网 TCP :19998 中继服务端与 CLI 客户端
├── scripts/
│   ├── build-images.sh           # 构建 Ring-3 ELF、ISO / RAW / QCOW2 / VMDK / VHD、wmos-android-kit.tar.gz、wmos-pc-installer-kit.tar.gz、wmos_flash_usb.ps1 与 SHA256SUMS.txt
│   └── verify-qemu.sh            # 无头 QEMU 6 阶段验证（BIOS + 4 核/iPadOS/iOS/MP3/TinyCC/FFmpeg + 冷重启 SDK + Cloud VirtIO-Only + 640x960 竖屏移动启动 + 裸机 PC USB HID/RTL8139/GPT 安装与独立 NVMe UEFI 冷启动）
├── user/
│   ├── hello.S                   # Ring-3 x86_64 汇编示例程序（链接打包为 /bin/hello.elf）
│   ├── proc_test.c               # Ring-3 POSIX pipe/dup/spawn/wait4 多进程验证程序（打包为 /bin/proc_test.elf）
│   ├── wmos_mp4dec.c             # Ring-3 ISO BMFF + H.264/AVC Baseline (h264bsd) 静态 musl 解码器（打包为 /bin/h264dec.elf）
│   ├── wmos_ffdec.c              # Ring-3 官方 FFmpeg 7.1 全能影音解码插件（静态 x86-64-v1 musl 打包为 /plugins/wmos_ffdec.elf）
│   └── wmos_qjs.c                # 官方 bellard/quickjs ES2023 静态 musl Ring-3 运行器（打包为 /bin/qjs.elf）
└── kernel/
    ├── .cargo/config.toml        # x86_64-unknown-none 静态内核编译参数
    ├── Cargo.toml                # wmos-kernel crate 配置（依赖 limine 0.5）
    ├── build.rs                  # 传入 linker-x86_64.ld 链接脚本
    ├── linker-x86_64.ld          # 高半核 (0xffffffff80000000) ELF64 链接脚本
    └── src/
        ├── main.rs               # kmain 初始化（pkg/wallpaper/shortcuts/license/sandbox/httpd）、wdt_kick 与主循环
        ├── boot_info.rs          # BootSummary / FramebufferInfo 引导信息抽象
        ├── license/mod.rs        # 硬件绑定 SHA-256 离线授权与 ApplianceMode 状态机
        ├── sandbox/mod.rs        # RAMFS 快照、能力位掩码、不可变审计与 JSON-RPC 调度
        ├── auth/mod.rs           # PBKDF2-HMAC-SHA256 多用户认证、RBAC、安全审计与 Sequoia 锁屏状态
        ├── crypto/               # 纯 Rust 商业密码学套件（SHA-256、HMAC/HKDF/PBKDF2、X25519、ChaCha20-Poly1305、AES-128-GCM、X.509）
        ├── ota/mod.rs            # HTTP + SHA-256 自验签 OTA 下载与落盘引擎
        ├── pkg/mod.rs            # 跨平台包管理器（12 款目录含 FFmpeg 解码插件、Media Player、Chrome 与 QQ，兼容 .app/.desktop/.deb/.dmg/.exe/.msi）
        ├── installer.rs          # 裸机 PC 硬件就绪度审计（hwcheck）与真实 GPT+FAT32 UEFI 硬盘安装器（install）
        ├── shell.rs              # 跨平台 POSIX 终端（superdev/airdrop/ime/hwcheck/install/device/mp3/cc/codec/play/ca/ota/lsusb/audio/spawn/lscpu/smp/blktest/curl/https/tls/auth/js/qq/chrome，共 156 条命令）
        ├── task/mod.rs           # 3 任务 PIT IRQ0 硬件定时器优先级抢占调度器、global_asm! 上下文切换与软件看门狗
        ├── user/                 # Ring-3 POSIX 进程表（proc.rs）、ELF64 加载器（elf.rs）与 QuickJS ES2023 调度（js.rs）
        ├── net/                  # IPv4/ARP/DHCP/RFC-1035 DNS/ICMP/UDP/TCP/RFC 8446 TLS 1.3 (tls.rs)/超级终端隔空投送 (superdev.rs)/QQ (chat.rs)/Telnet/HTTP/MQTT/Modbus + httpd :8080
        ├── iot/                  # IoT 设备控制总线与 Fleet 远程标牌同步（mod.rs、fleet.rs）
        ├── fs/                   # 统一文件系统（RAMFS 树形目录 + fat32.rs 多层子目录与 VFAT LFN 持久化读写）
        ├── arch/                 # x86_64 多核架构（acpi MADT、apic、smp Per-CPU 无锁运行队列与工作窃取、cpu、io、serial、gdt、pic、pit、rtc、idt、4 层嵌套 syscall）
        ├── mem/                  # 内存管理（pmm 位图、vmm 4 级页表/用户空间+invlpg、heap 128 MiB 全局分配器）
        ├── drivers/              # 统一商业驱动（pci、block/nic 抽象、ahci、nvme 1.4、virtio 1.0/blk/net、xhci USB 3.0+HID、audio Intel HDA/AC97、e1000/e1000e、rtl8169/rtl8139、ps2/kbd/mouse）
        └── gfx/                  # 4K 双缓冲毛玻璃合成器、苹果三形态 UI（智能叠放/手势/编辑/App 资源库）、全局拼音 IME 与软键盘 vkb.rs、超级终端雷达面板、通知中心、自适应设置、影音与 QQ 引擎、4K 壁纸、1,266 字中文字库与 12 大应用
```

---

## 从 GitHub Releases 直接下载

无需配置本地构建环境，直接前往仓库 Releases 页面即可下载已通过 QEMU BIOS/UEFI、SATA 持久化、硬件授权持久化、HTTP `:8080` Python Agent SDK 实时冒烟、Modbus/TCP、SHA-256 OTA、Fleet/Kiosk 与 Ring-3 ELF64 全量验证的正式版本镜像：

- **Releases 页面**：https://github.com/wmsir/wmos/releases
- **每次 `v*` 标签自动随附 14 项资产**：
  - `wmos.iso`（Hybrid BIOS + UEFI 可引导 ISO）
  - `wmos.img`（64 MiB GPT RAW 磁盘镜像，含 `/bin/`、`/sdk/`、`/plugins/` 与 `/Media/`，可直接写入 U 盘启动旧 Windows PC）
  - `wmos.qcow2` / `wmos.vmdk` / `wmos.vhd`（QEMU / VMware / VirtualBox 磁盘镜像）
  - `wmos_flash_usb.ps1`（Windows 一键安全 USB 启动盘写盘脚本）
  - `wmos-pc-installer-kit.tar.gz`（Windows PC 写盘脚本与完整实机安装中文指南套件）
  - `WMOS-Launcher.apk`（Android 8–15 零 Root 启动器签名 APK）
  - `wmos-android-kit.tar.gz`（安卓移动启动脚本、APK 源码与中文指南套件）
  - `SHA256SUMS.txt`（全部镜像与安装包 SHA-256 校验文件）
  - `boot-preview.png`（UEFI macOS Sequoia 桌面实机截图）
  - `ipados-preview.png`（UEFI iPadOS 18 台前调度 + 双屏分屏实机截图）
  - `ios-preview.png`（UEFI `640×960` 原生竖屏 iOS 18 灵动岛与 SpringBoard 实机截图）
  - `kiosk-preview.png`（UEFI 全屏 Kiosk 数字标牌实机截图）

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
     - `wmos.iso` — Hybrid BIOS + UEFI 可引导光盘镜像（内置 `/bin/hello.elf` 与 `/bin/qjs.elf`）
     - `wmos.img` — 64 MiB GPT（`ef02` BIOS Boot + `ef00` FAT32 ESP）原始磁盘镜像（内置 `::/bin/hello.elf` 与 `::/bin/qjs.elf`）
     - `wmos.qcow2` — QEMU / KVM 推荐镜像
     - `wmos.vmdk` — VMware 虚拟磁盘镜像
     - `wmos.vhd` — VirtualBox / Hyper-V 固定大小虚拟磁盘镜像
     - `SHA256SUMS.txt` — 所有镜像的 SHA-256 校验值
   - **`wmos-ci-logs-and-preview`**：包含 CI 验证日志与实时截图：
     - `qemu-bios.log` — QEMU Legacy BIOS 串口启动日志（含 `[wmos] httpd standby (personal mode)`、`[wmos] ui plugin=macos`）
     - `qemu-uefi.log` — QEMU UEFI (OVMF) 4 核 SMP + AHCI/NVMe/VirtIO-Blk + e1000 + OpenSSL TLS 1.3 + COM2 MCU 全流程交互验证日志
     - `qemu-virtio.log` — QEMU Cloud/KVM VirtIO-Only（2 核 SMP、零 AHCI/e1000，仅 `virtio-blk` FAT32 + `virtio-net` DHCP/ICMP）验证日志
     - `boot-preview.png` — UEFI macOS 风格个人桌面实时截图
     - `kiosk-preview.png` — UEFI 全屏 Kiosk 数字标牌实时截图

---

## 本地运行镜像指南

### 1. QEMU（推荐）

#### 运行 `.iso` + 4 核 SMP、NVMe/SATA 磁盘、Intel e1000 或云主机 VirtIO（UEFI OVMF 模式）
```bash
# 桌面工作站模式（4 核 SMP + SATA FAT32 + Intel e1000 + COM2 MCU）
qemu-system-x86_64 -M q35 -m 256M -smp 4 \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -cdrom wmos.iso -drive file=wmos.img,format=raw \
  -netdev user,id=n0,hostfwd=tcp:127.0.0.1:18080-:8080 -device e1000,netdev=n0 \
  -vga std -serial stdio -serial unix:/tmp/wmos-mcu.sock,server,nowait

# 云主机 / KVM VirtIO-Only 模式（2 核 SMP + VirtIO-Blk FAT32 + VirtIO-Net，零 AHCI/e1000）
qemu-system-x86_64 -M q35 -m 256M -smp 2 \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -cdrom wmos.iso -drive file=wmos.img,format=raw,if=none,id=vroot -device virtio-blk-pci,drive=vroot \
  -netdev user,id=vnet0 -device virtio-net-pci,netdev=vnet0 -vga std -serial stdio
```

#### 启动 `WMOS QQ` 局域网/广域网中继服务端（`tools/wmos_chat_relay.py`）
```bash
# 在局域网主机或公网 VPS 启动 UDP :19999（局域网发现/群聊）+ TCP :19998（广域网多人中继）
python3 tools/wmos_chat_relay.py --server --tcp-host 0.0.0.0 --tcp-port 19998 --udp-port 19999

# 在另一台 Linux/macOS/Windows 电脑加入同一个广域网中继，与 WMOS QQ 实时对话
python3 tools/wmos_chat_relay.py --client --host <你的服务器IP或域名> --port 19998 --nick Alice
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
# 安装依赖（Ubuntu / Debian；scripts/build-images.sh 会自动从源码构建纯 x86-64-v1 musl-1.2.5、QuickJS、h264bsd 与 FFmpeg 7.1 全能解码插件，并生成 11 份全格式示例媒体）
sudo apt-get update && sudo apt-get install -y \
  xorriso mtools gdisk qemu-utils qemu-system-x86 ovmf build-essential openssl python3 ffmpeg libjpeg-turbo-progs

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

---

## 📄 开源协议与商业授权 / License

> Required Notice: Copyright (c) 2026 FWPT.CN (wmsir) (https://fwpt.cn)

本项目采用 **「源码可见 · 禁止商用 + 商业授权 / 收益分成」** 双协议模式：

- **非商业使用**：源码基于 [PolyForm Noncommercial License 1.0.0](./LICENSE) 开放，允许个人学习、研究与非商业自用，**严禁任何未经授权的商业使用、商用分发、SaaS 托管或广告/内购/订阅变现**。
- **商业授权与分成合作**：如需商用部署、二次开发变现或游戏/产品联运，请先查阅 [COMMERCIAL-LICENSE.md](./COMMERCIAL-LICENSE.md) 并联系版权方 **FWPT.CN (wmsir)** 取得书面商业授权或签署收益分成合作协议（邮箱：`admin@fwpt.cn` ｜ 官网：https://fwpt.cn）。
