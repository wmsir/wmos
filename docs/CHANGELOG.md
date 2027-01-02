# WMOS 变更日志 (CHANGELOG)

记录 WMOS 从初始引导原型到 `v29.0.0` 及后续演进的全部里程碑与代码级变更。

---

## 变更条目格式规范

未来每次代码、脚本或配置变更**必须**按以下模板在本文件顶部（`Unreleased` 或对应版本小节下）追加一条记录：

```markdown
### [版本号或 Unreleased] - YYYY-MM-DD
- **变更类型**：`feat` / `fix` / `docs` / `ci` / `refactor`
- **改动文件**：列出受影响的文件路径
- **变更摘要**：简述实现逻辑或接口/契约变更（含新增串口标记、命令或配置）
- **验证结果**：记录本地编译/静态检查及 GitHub Actions 运行结果
```

---

## [v92.0.0] - 2027-01-02 (Full Apple Ecosystem Parity Swarm: Sequoia Snap/24-App Launchpad/iPhone Mirroring, Quick Look/Passwords RFC 6238 TOTP/Xcode 4-Zone IDE, Reminders/Clock/Math Notes Q16.16/Office/Time Machine/Freeform, Apple Intelligence/Color Emoji/CoreAudio, Ring-3 AF_INET TCP+UDP+epoll & ARM64 1280x800/EL0 Parity)

- **变更类型**：`feat` / `arch` / `gfx` / `ui` / `net` / `audio` / `arm64` / `toolchain` / `ci` / `docs`
- **改动文件**：
  - `S1-Sequoia-Fluid-Continuity`：`kernel/src/gfx/{sequoia_continuity,desktop,plugin,blur,clipboard}.rs`
  - `S2-Finder-Passwords-Xcode`：`kernel/src/gfx/{apps,apple_utils}.rs`、`kernel/src/auth/keychain.rs`
  - `S3-Reminders-MathNotes-Office-TM`：`kernel/src/gfx/{calendar,shortcuts,office_suite,productivity,apple_suite}.rs`
  - `S4-AppleIntel-Emoji-CoreAudio`：`kernel/src/gfx/{apple_intelligence,image_editor,ttf,richtext,player}.rs`、`kernel/src/user/ai_multimodal.rs`、`kernel/src/drivers/coreaudio.rs`
  - `S5-Ring3-INET-Epoll-Brew`：`kernel/src/arch/syscall.rs`、`kernel/src/net/sock.rs`、`kernel/src/shell_compat/macos_cli.rs`、`scripts/build-gnu-gcc.sh`
  - `S6-ARM64-HD1280-EL0-Core`：`kernel-aarch64/src/{gpu,ui,shell_ux,apps_ui,el0_live}.rs`、`wmos-core/src/unified_suite.rs`
  - 集成、校验与文档：`kernel/src/gfx/mod.rs`、`kernel/src/main.rs`、`kernel-aarch64/src/main.rs`、`scripts/verify-qemu.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `92.0.0` / `26M9200`
- **变更摘要**：
  - **Sequoia 流体交互与连续互通**：边缘磁吸平铺预览、绿灯平铺浮层、Q12 余弦抛物线 Dock 悬停放大（空闲严格 `1.0x`）、24 应用分页启动台与玻璃文件夹、灵动岛实时活动与 `Default`/`Dark`/`Tinted` 图标模式、`300×600` `iPhone 镜像` 悬浮窗、AirDrop 同心圆发现雷达、通用剪贴板历史及 SoftBus 编解码、脏矩形盒式模糊/Vibrancy/HiDPI 缩放。
  - **访达 / 密码 / Xcode 四区 IDE**：访达 3 栏分栏视图、7 色标签/智能文件夹与空格毛玻璃 Quick Look；钥匙串纯整数 RFC 6238 TOTP（HMAC-SHA1/SHA256）、Base32、弱/重复密码审计、`25×25` Wi-Fi QR 与独立 `Passwords` 应用；`CodeStudioPro` 工程树 + 断点编辑器 + Live Canvas + 可跳转诊断/调试控制台。
  - **第一方套件与苹果智能/排版/声效**：提醒事项 2×2 看板、四合一时钟、可视化快捷指令链、iPadOS 18 `Math Notes`（`Q16.16` 求解+曲线绘制）、Numbers CSV 与柱/折线图、Keynote/PDF 批注序列化、时间机器层叠星空时间轴、Freeform 无限白板；8 模式 `Writing Tools`、流光 Siri、`AppIntent`+TTS、专注模式通知摘要、照片语义搜索/`Clean Up`/直方图、CoreText 彩色 Emoji 与 4 档字重、`RichDragPayload`、6 枚 CoreAudio 系统声效与菜单栏 `Now Playing`。
  - **Ring-3 `AF_INET` TCP/UDP + `epoll` 与 ARM64 追平**：完整 `OpenFileKind::InetSocket` 回环 TCP/UDP + 外部 IPv4 桥接、`epoll`/`poll`/`select` 与协作式 `pthread` 让权唤醒、Stage `[10/10]` 机内真编译 `posix_net_epoll.cpp`（`WMOS_GNU_POSIX_NET_EPOLL_OK tcp_http=200 epoll_events=2 udp_bytes=6`）与 `brew`/`open -a`/`osascript` 升级；ARM64 动态 `1280×800` HD VirtIO-GPU 切换、`wmos-core` 第 12 条单测与 EL0 `clone`/`futex`/`statx`/`AF_INET` Socket/`epoll` SVC 追平（新增 `h41_v92` 与 `[wmos-arm64] parity_v92` 自检）。
- **验证结果**：
  - 本地双架构门禁：`x86_64` release（`cargo build --release`）、`wmos-core`（`12/12` 测试）、`kernel-aarch64`（`-D warnings`）全部 **0 errors, 0 warnings**；`wmos_gnu_gcc_toolchain.py` 与 `wmos_sdk.py` 自测通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`244` Rust 文件 / `480,475` 行、`15/15`、`f32/f64 = 0`）；`bash -n` 与 `CR = 0` 全部通过。
  - 云端 10 阶段 QEMU CI：[`#53264947505`](https://github.com/wmsir/wmos/actions/runs/53264947505)（`00ecbfc`）全绿 **`success`**，实机通过 `[wmos] h41_v92 selftest ok fluid_mirror=ok finder_pw_xcode=ok apps_math_tm=ok ai_emoji_audio=ok inet_epoll_brew=ok`（含全部 5 项子模块标记）、双链路 `[wmos-arm64] parity_v92 ok hd1280_snap=ok el0_posix_net=ok`，并在 Stage `[10/10]` 机内真编译运行 C++20 多线程 `AF_INET` TCP/UDP + `epoll`（`WMOS_GNU_POSIX_NET_EPOLL_OK tcp_http=200 epoll_events=2 udp_bytes=6`）；Benchmark Scorecard 零回归（`PASS`）、OSS Certification `10/10 CERTIFIED`。
  - 6 屏商业视觉 QA：**`58.6 / 60`（PASS，0 Blockers / 0 Minor UI Bugs）**，`boot-preview-v92.png` 终端与接力卡零重叠、全屏 `v92.0.0` / `WMOS 92` 徽章无遮挡（`boot` 9.8 / `chrome` 9.7 / `ios` 9.8 / `ipados` 9.7 / `kiosk` 9.9 / `arm64` 9.7）。

---

## [v91.0.0] - 2027-01-01 (Ring-3 C++20 <filesystem>/<chrono> + SYS_STATX/Timed Futex/SYS_SELECT, Zero-Overlap Continuity Banner, Sequoia Spotlight/Menus/Finder/Settings/DiskUtil & ARM64 Overlays Parity)

- **变更类型**：`feat` / `arch` / `gfx` / `ui` / `arm64` / `toolchain` / `ci` / `docs`
- **改动文件**：
  - `T1-CPP20-FS-Chrono-STATX-Select`：`kernel/src/arch/syscall.rs`、`scripts/build-gnu-gcc.sh`
  - `T2-ZeroOverlap-Toast-Sequoia-Overlays`：`kernel/src/gfx/{desktop,sys_overlays}.rs`
  - `T3-Sequoia-Finder-Settings-DiskUtil`：`kernel/src/gfx/{apps,apple_utils}.rs`
  - `T4-ARM64-Sequoia-Overlays-Apps`：`kernel-aarch64/src/{shell_ux,apps_ui}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`kernel-aarch64/src/main.rs`、`scripts/verify-qemu.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `91.0.0` / `26M9100`
- **变更摘要**：
  - **Ring-3 C++20 `<filesystem>` / `<chrono>` / 定时 `futex` / `SYS_STATX (332)` / `SYS_SELECT`（`syscall.rs`、`build-gnu-gcc.sh`）**：实现 256 字节 Linux `SYS_STATX (332)`、修正 `unlinkat`/`rmdir`/`dir lseek`、`BlockedFutexTimed` 真实超时唤醒（RTC 锚定单调时钟，支撑 `std::condition_variable::wait_for`）、管道感知 `SYS_POLL` 与 `SYS_SELECT (23)`/`SYS_PSELECT6 (270)`（新增 `posix_statx_fs_chrono_v91_selftest()` 与随盘实测样例 `/opt/gcc/examples/cpp20_fs_chrono.cpp`）。
  - **零重叠 `苹果多端接力` 横幅与 Sequoia 全局浮层（`desktop.rs`、`sys_overlays.rs`）**：`1280×800` 右侧终端底边止于 `y = 652`（距 `y = 662..718` 接力横幅净空 `10px`，彻底消除右下角滚动条重叠）；全面升级接力卡片、Spotlight、菜单栏下拉、上下文菜单、`Alt+Tab` 切换器、通知中心及 `sys_overlays.rs` 5 枚系统浮层的 `1px` 顶部玻璃高光与 SF Symbols（新增 `desktop_toast_layout_v91_selftest()`、`desktop_overlays_v91_selftest()`）。
  - **Sequoia 访达/系统设置/磁盘工具与 ARM64 交互浮层追平（`apps.rs`、`apple_utils.rs`、`kernel-aarch64/src/{shell_ux,apps_ui}.rs`）**：访达侧边栏新增 SF Symbols 与 `/opt/gcc` `/ext4` 实时浏览及面包屑路径胶囊；系统设置 7 大类目升级 `20×20` 彩色圆角 SF Symbols 徽标与 `v91` 工具链/存储卡；磁盘工具完善 4 端口 AHCI / `WMOSGCC` / `16 MiB ext4` 展示（新增 `apps_sequoia_ui_v91_selftest()` 与 `h40_v91`）；ARM64 控制中心同步升级 `22px` `2px` 同心内边距胶囊滑块、高对比 SDF 符号、Spotlight/通知中心与 24 应用侧栏/播控符号（新增 `[wmos-arm64] overlays_v91`）。
- **验证结果**：
  - 本地双架构门禁：`x86_64` release（`cargo build --release`）、`wmos-core`（`11/11` 测试）、`kernel-aarch64`（`-D warnings`）全部 **0 errors, 0 warnings**；`wmos_gnu_gcc_toolchain.py` 与 `wmos_sdk.py` 自测通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`242` Rust 文件 / `462,608` 行、`15/15`、`f32/f64 = 0`）；`bash -n` 与 `CR = 0` 全部通过。
  - 云端 10 阶段 QEMU CI：[`#53012434219`](https://github.com/wmsir/wmos/actions/runs/53012434219)（`8558d51`）一次性 **`success`**，实机通过 `[wmos] h40_v91 selftest ok statx_fs_chrono=ok toast_layout=ok overlays_sf=ok apps_sequoia=ok`、双链路 `[wmos-arm64] overlays_v91 ok cc_capsule=ok spotlight_notif=ok`，并在 Stage `[10/10]` 机内真编译运行 C++20 `<filesystem>`/`<chrono>` 验证通过（`WMOS_GNU_CPP20_FS_CHRONO_OK files=2 bytes=40 renamed=ok cv_timeout=ok removed=ok`）；Benchmark Scorecard 零回归（`PASS`）、OSS Certification `10/10 CERTIFIED`。
  - 6 屏商业视觉 QA：**`58.9 / 60`（PASS，0 Blockers, 0 Minors）**，`boot-preview-v91.png` 右下角 Continuity 接力提示卡与终端窗口**零重叠验证 PASS**（`boot` 9.8 / `chrome` 9.8 / `ios` 9.8 / `ipados` 9.8 / `kiosk` 9.9 / `arm64` 9.8）。

---

## [v90.0.0] - 2026-12-31 (Apple macOS Sequoia / iOS 18 / iPadOS 18 Flagship Dual-Arch UI Icon & SF Symbols Master Overhaul: True G2 Superellipse Squircles + Specular Rim + Contact Shadows, Finder-First HIG Dock + Sequoia Frosted-Mesh Trash, 22 Unified SF Symbols across Control Center / Kiosk / Chrome / Media & 4x Supersampled ARM64 Icons)

- **变更类型**：`feat` / `gfx` / `ui` / `arm64` / `ci` / `docs`
- **改动文件**：
  - `R1-x86_64-Icons-SF-Symbols`：`kernel/src/gfx/icons.rs`
  - `R2-Dock-HIG-CC-iOS-Player`：`kernel/src/gfx/{plugin,desktop,player}.rs`
  - `R3-Chrome-Kiosk-SF-Symbols`：`kernel/src/gfx/{browser,kiosk}.rs`
  - `R4-ARM64-Supersampled-Icons`：`kernel-aarch64/src/{ui,apps_ui,shell_ux}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`kernel-aarch64/src/main.rs`、`scripts/verify-qemu.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `90.0.0` / `26M9000`
- **变更摘要**：
  - **真苹果 G2 连续超椭圆图标引擎与 22 枚统一 SF Symbols（`icons.rs`）**：全面升级纯整数 Q12 G2 超椭圆 SDF、底部接触阴影与顶部高光内描边；全量重绘 15 款核心应用与桌面图标（Finder 柔化 S 形分割、去除 Notes 过时铅笔、无白框深石墨 Terminal、12 齿双层金属 Settings、3 层半透琥珀 Home、放大圆键+橙色 `=` 胶囊 Calculator、珍珠灰底 4×4 SSAA Chrome、正片叠底 Photos、交叉阴影 App Store、拉丝铝 Macintosh HD、Sequoia 磨砂玻璃废纸篓、8 位平滑 `` 与空气留白电池），导出 22 枚 `SfSymbolKind`（`icons_v90_selftest()`）。
  - **macOS/iPadOS HIG Dock、控制中心胶囊滑块、灵动岛与媒体播放器精修（`plugin.rs`、`desktop.rs`、`player.rs`）**：macOS/iPadOS Dock 对齐苹果 HIG 顺序（访达居左第 1 位 + 分隔线右侧磨砂废纸篓；彻底移除未打开/最小化应用暗灰圆点，修复 iPadOS 分屏双窗亮白圆点与底部指示条 `19px` 留白）；升级球面高光暗边红绿灯、纯黑深蓝宝石镜片灵动岛、控制中心高对比 SF Symbols + `22px` Sequoia 胶囊滑块（`100%` 满格 `2px` 同心内边距）+ `14px` 底部快捷按钮图标，以及媒体播放器分段栏磨砂激活胶囊、`AirPlay`/`16px` 高亮 `SpeakerWave` & `StarOutline`（`dock_cc_icons_v90_selftest()`、`desktop_ui_icons_v90_selftest()`）。
  - **Kiosk/Chrome 全量 SF Symbols 与 ARM64 4× 超采样图标追平（`kiosk.rs`、`browser.rs`、`kernel-aarch64/src/{ui,apps_ui,shell_ux}.rs`）**：彻底替换 Kiosk 全部圆点占位为分级 SF Symbols 徽标（`ArrowRefresh` 补齐顺时针实心箭头、底部状态条升级 `14px` 高亮圆角胶囊），精修 Chrome 标签页 Favicon/`14px` 挂锁/工具栏与无边界截断 SDF 门户苹果徽标球（`h39_v90`）；ARM64 落地 `i128` G2 超椭圆 + 4×4 连续 SDF 超采样 7 槽 HIG Dock（32×32 超采样 `13×15` ``、4080 级 Safari 45° 四面指南针、细长花瓣 Photos、12 齿 Settings、弧形顶口带纸页 Trash、80° 开口 `PSCI Power` 与护盾十字 `MMU ON`，`[wmos-arm64] icons_v90`）。
- **验证结果**：
  - 本地双架构门禁：`x86_64` release（`cargo build --release`）、`wmos-core`（`11/11` 测试）、`kernel-aarch64`（`-D warnings`）全部 **0 errors, 0 warnings**；`wmos_gnu_gcc_toolchain.py` 与 `wmos_sdk.py` 自测通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`242` Rust 文件 / `457,348` 行、`15/15`、`f32/f64 = 0`）；`bash -n` 与 `CR = 0` 全部通过。
  - 云端 10 阶段 QEMU CI：Round 1 [`#52981217798`](https://github.com/wmsir/wmos/actions/runs/52981217798)（`0877f28`）与 Round 2 [`#52999515089`](https://github.com/wmsir/wmos/actions/runs/52999515089)（`b580f0d`）均 **`success`**，双架构实机通过 `icons_v90`、`dock_cc_icons_v90`、`desktop_ui_icons_v90`、`h39_v90` 与 `[wmos-arm64] icons_v90`。
  - 苹果 HIG 2×/3× 像素放大两轮视觉复审：**`APPLE_FLAGSHIP_READY` — `VERDICT: SHIP`**（商业视觉 QA `60/60`；严格苹果主设计师 2×/3× 像素放大复审全 7 项图标维度均达 **`9.6–9.8 / 10`**，较 `v89` 基线 `2.5–5.0 / 10` 全面跃升，零回归）。

---

## [v89.0.0] - 2026-12-31 (True Ring-3 POSIX Threads & Futex Cooperative Switching for Real C11 pthread / C++20 std::thread, Multi-Group 16 MiB Depth-1 Extent ext4, Native C/C++20 Code Studio & 60/60 Desktop/Chrome Visual Polish)

- **变更类型**：`feat` / `arch` / `user` / `fs` / `gfx` / `toolchain` / `tools` / `ci` / `docs`
- **改动文件**：
  - `Q1-Ring3-POSIX-Threads-Futex`：`kernel/src/arch/syscall.rs`、`kernel/src/user/futex.rs`、`user/ipc_test.c`
  - `Q2-MultiGroup-16MiB-Extent-Ext4`：`kernel/src/fs/{ext4,mod}.rs`
  - `Q3-Code-Studio-60-60-Polish`：`kernel/src/gfx/{apps,desktop}.rs`
  - `Q4-Pthread-Examples-CLI-Guide`：`scripts/build-gnu-gcc.sh`、`tools/wmos_{gnu_gcc_toolchain,sdk}.py`、`docs/GNU_GCC_GUIDE.md`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `89.0.0` / `26M8900`
- **变更摘要**：
  - **真 Ring-3 POSIX 多线程与 `futex` 协作切换（`syscall.rs`、`futex.rs`）**：实现非阻塞 `CLONE_THREAD`（`MAX_PROCESS_THREADS = 32`、独立 `SyscallRegs`/`IA32_FS_BASE`/`FXSAVE64`、`CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID`/`CLONE_CHILD_CLEARTID`）、`FUTEX_WAIT`/`WAIT_BITSET`/`WAKE`/`WAKE_BITSET`/`REQUEUE`/`CMP_REQUEUE`、每 8 次系统调用协作公平切换、`SYS_EXIT (60)` 单线程退出自动清零并唤醒 `clear_child_tid` 以及 `mprotect`/`munmap` 线程栈保护页 VMA 分裂（新增 `posix_pthreads_futex_v89_selftest()`）。
  - **多块组 `16 MiB` 大文件 `ext4` 与 Depth-1 Extent 索引树（`ext4.rs`、`fs/mod.rs`）**：单文件上限由 `512 KiB` 提至 `16 MiB`，实现全块组 `0..group_count` 分配回收、`EXT4_BG_INODE_UNINIT`/`BLOCK_UNINIT` 位图合成、超 4 段自动升级为 Depth-1 Extent 索引树（4 KiB 块最高 `1,360` 段，`i_blocks` 计入索引叶块保持 `e2fsck -fn` 零错误）、元数据块回收与满目录扩块（新增 `ext4_large_multigroup_v89_selftest()`）。
  - **原生 C/C++20 Code Studio、`60/60` 桌面视觉清屏与多线程工具链实测（`apps.rs`、`desktop.rs`、`build-gnu-gcc.sh`、`verify-qemu.sh`、`wmos_{gnu_gcc_toolchain,sdk}.py`）**：内置编辑器支持 C++20 语法高亮、`▶ Run F5` 实时调用 GNU `gcc`/`g++` 编译运行抽屉及报错行号跳转（新增 `code_studio_v89_selftest()` 与 `h38_v89`）；`desktop.rs` 新增 `tidy_wide_macos_stage` 与 `1280×800` Chrome 宽屏净距布局消除底窗微露；CI 第 10 阶段实机编译运行 C11 `pthread` 与 C++20 4 线程 `std::thread` + `std::mutex` + `std::condition_variable` + `thread_local`。
- **验证结果**：
  - 本地双架构门禁：`x86_64` release（`cargo build --release`）、`wmos-core`（`11/11` 测试）、`kernel-aarch64`（`-D warnings`）全部 **0 errors, 0 warnings**；`WMOS_GNU_GCC_TOOLCHAIN_SELFTEST_PASS` 与 `[wmos_sdk] self-test PASS` 通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`242` Rust 文件 / `451,224` 行、`15/15`、`f32/f64 = 0`）；`bash -n` 与 `CR = 0` 全部通过。
  - 云端 10 阶段 QEMU CI：[`#52966342339`](https://github.com/wmsir/wmos/actions/runs/52966342339)（`4eb2616`）**`success`**，Stage `[2/10]` 通过多块组 `ext4` 全量读写与 `e2fsck -fn` 零错误检验，Stage `[10/10]` 实机挂载 `WMOSGCC`（`files=2113`），通过 `h38_v89`、C11/C++20/混合 `make`、真 C11 `pthread`（`WMOS_GNU_PTHREAD_C11_OK threads=2 total=5050`，`25,776 B`）及真 C++20 4 线程 `std::thread` + `std::mutex` + `std::condition_variable` + `thread_local`（`WMOS_GNU_PTHREAD_CPP20_OK threads=4 sum=40000 cv=ok tls=1,2,3,4`，`1,212,560 B`）。
  - 6 屏商业视觉 QA：**`59/60`**（`VERDICT: SHIP`，`boot-preview` 竖向缝隙/底部与 `chrome-preview` `10/10` 均已验证 100% 纯净壁纸、零底窗微露）。

---

## [v88.0.0] - 2026-12-31 (Native & Cross GNU G++ 13.3.0 C++20 + libstdc++, Multi-Port SATA AHCI 4-Disk + O(log N) Indexed 64 KiB Burst FAT32, 4-Slot Hot Compiler Driver Cache, Mixed C11+C++20 make & 60/60 Desktop Layout Polish)

- **变更类型**：`feat` / `perf` / `drivers` / `fs` / `user` / `gfx` / `shell` / `toolchain` / `tools` / `ci` / `docs`
- **改动文件**：
  - `P1-MultiPort-AHCI-Indexed-FAT32`：`kernel/src/drivers/{ahci,block}.rs`、`kernel/src/fs/{fat32,mod}.rs`、`kernel/src/gfx/apple_utils.rs`、`kernel/src/shell_compat/linux_sys.rs`
  - `P2-Native-GXX-CPP20-HotCache`：`kernel/src/user/gnu_gcc.rs`、`kernel/src/shell.rs`
  - `P3-GXX-Builder-Desktop-Polish`：`scripts/build-gnu-gcc.sh`、`kernel/src/gfx/desktop.rs`
  - `P4-Host-GXX-SDK-Docs`：`tools/wmos_gnu_gcc_toolchain.py`、`tools/wmos_sdk.py`、`docs/GNU_GCC_GUIDE.md`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `88.0.0` / `26M8800`
- **变更摘要**：
  - **多端口 SATA AHCI（最多 4 盘）与 `O(log N)` 索引 / `64 KiB` 突发读 FAT32（`ahci.rs`、`block.rs`、`fat32.rs`、`fs/mod.rs`）**：支持 `ahci`/`ahci1`/`ahci2`/`ahci3` 最多 4 块 SATA 硬盘（每槽 16 页 `64 KiB` PRDT DMA 缓冲），挂载第 2 块 SATA 工具链盘自动挂载 `/opt/gcc`；FAT32 扩展至深度 16 / `4096` 文件 / `96 MiB` 单文件 / `128` 扇区（`64 KiB`）连续簇合并突发读，并引入零堆分配 `O(log N)` 二分文件/目录索引加速数千份 C/C++ STL 头文件检索（新增 `storage_fat32_v88_selftest()`）。
  - **原生 GNU `g++` 13.3.0（C++17/C++20 + `libstdc++`）、4 槽热点驱动缓存与混合 C11+C++20 `make`（`gnu_gcc.rs`、`shell.rs`）**：完整支持 `g++`/`c++`/`x86_64-wmos-g++`（`--run`、`-std=c++17`/`c++20`、`CPLUS_INCLUDE_PATH`、STL 与 `try`/`catch` 异常）；新增 4 槽 `HOT_BIN_CACHE`（上限 `4 MiB`/槽）缓存 `gcc`/`g++`/`as`/`ld`/`ar` 并自动绕过大体积 `cc1`/`cc1plus`；`make` 支持 `CXX=g++`、`CXXFLAGS`、多轮变量展开与只读 `/opt/gcc/` 源文件的 `/tmp/wmos_mk_*.o` 自动重定向（新增 `gnu_gxx_cpp20_v88_selftest()` 与 `h37_v88`）。
  - **全量 C+C++20 `x86-64-v1` 工具链盘、宿主机 `g++` 交叉工具链与 `1280×800` 桌面布局无重叠精修（`build-gnu-gcc.sh`、`wmos_gnu_gcc_toolchain.py`、`wmos_sdk.py`、`desktop.rs`、`verify-qemu.sh`）**：`build-gnu-gcc.sh` Stage 2 开启 `--enable-languages=c,c++` 并对 `g++`/`cc1plus`/`libstdc++.a` 及 C++20/混合 C+C++ 冒烟程序执行 `objdump` ISA 门禁；`desktop.rs` 精调 `1280×800` `Media Player` 坐标消除与右侧终端的边缘重叠；CI 第 10 阶段升级至 `-m 1024M` 并实机验证 `g++ --version`、`g++ --run -O2 -Wall -std=c++20 /opt/gcc/examples/cpp20_demo.cpp`、`make -C /opt/gcc/examples/mix_proj` 与 `run /tmp/mix_demo.elf`。
- **验证结果**：
  - 本地双架构门禁：`x86_64` release（`cargo build --release`）、`wmos-core`（`11/11` 测试）、`kernel-aarch64`（`-D warnings`）全部 **0 errors, 0 warnings**；`WMOS_GNU_GCC_TOOLCHAIN_SELFTEST_PASS` 与 `[wmos_sdk] self-test PASS` 通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`242` Rust 文件 / `447,666` 行、`15/15`、`f32/f64 = 0`）；`bash -n` 与 `CR = 0` 全部通过。
  - 云端 10 阶段 QEMU CI：[`#52930222673`](https://github.com/wmsir/wmos/actions/runs/52930222673)（`55db161`）一次 **`success`**，Stage `[10/10]` 实机挂载 `WMOSGCC`（`files=2111`），通过 `h37_v88` 自检、`gcc (GCC) 13.3.0` C11、`g++ (GCC) 13.3.0` C++20 STL + `try/catch` 异常（`WMOS_GNU_GXX_CPP20_OK gnuc=13 std=202002 sum=55 caught=wmos-cpp20 sorted=1,2,3,4,5`，`1,129,248 B` 静态 ELF64）以及混合 C11+C++20 `make -C /opt/gcc/examples/mix_proj`（`WMOS_GNU_MIX_MAKE_OK res=42`，`1,128,816 B`）。
  - 6 屏商业视觉 QA：**`59.0/60`**（`VERDICT: SHIP`，`1280×800` `Media Player` 与右侧 `Terminal` 零重叠净间距已确认修复）。

---

## [v87.0.0] - 2026-12-26 (Real Native & Cross GNU GCC 13.3.0 + GNU Binutils 2.44 Compilation Support: Ring-3 vfork/posix_spawn/execve + Shared Arc Pipes/O_CLOEXEC + Unique FNV-1a st_ino + /proc/self/exe, FAT32 /opt/gcc Auto-Mount & Native gcc/as/ld/ar/make Driver, Static x86-64-v1 musl GCC Toolchain Disk & 10-Stage QEMU CI + 22 Release Assets)

- **变更类型**：`feat` / `arch` / `user` / `fs` / `shell` / `toolchain` / `tools` / `ci` / `docs`
- **改动文件**：
  - `G1-Kernel-Execve-GCC-ABI`：`kernel/src/arch/syscall.rs`、`kernel/src/user/{elf,proc}.rs`
  - `G2-FAT32-OptGcc-Driver`：`kernel/src/fs/{fat32,mod}.rs`、`kernel/src/user/{gnu_gcc,mod}.rs`、`kernel/src/shell.rs`
  - `G3-Static-Musl-GCC-Builder`：`scripts/build-gnu-gcc.sh`、`user/exec_gcc_test.c`、`user/sdk/{libwmos.c,include/wmos*.h}`
  - `G4-Host-GCC-SDK-Docs`：`tools/wmos_gnu_gcc_toolchain.py`、`tools/wmos_sdk.py`、`docs/GNU_GCC_GUIDE.md`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `87.0.0` / `26M8700`
- **变更摘要**：
  - **Ring-3 GNU GCC Linux/POSIX ABI 升级（`syscall.rs`、`elf.rs`、`proc.rs`）**：实现真实 `SYS_VFORK (58)`、`SYS_EXECVE (59)`、`SYS_CLONE (CLONE_VFORK)`、`Arc<PipeLock>` 跨进程共享管道与 `O_CLOEXEC` EOF、`envp` + `AT_EXECFN (31)` 初始栈、每文件唯一 FNV-1a `st_ino`、`O_EXCL`/`EEXIST`、`readlink("/proc/self/exe")`、`chdir`/`fchdir`/真实 `getcwd`、`dup2`/`dup3` 重定向 `fd 0/1/2`、`umask`/`getrusage`/`times`/`statfs`/`waitid` 及 `2 MiB` 栈 / `256 MiB` 动态 `mmap`/`brk` / 8 层嵌套（`posix_execve_gcc_abi_v87_selftest()`）。
  - **FAT32 `/opt/gcc` 自动挂载与原生 GNU GCC / Binutils / `make` 驱动（`fat32.rs`、`fs/mod.rs`、`gnu_gcc.rs`、`shell.rs`）**：扩展 FAT32 至深度 12 / 2048 文件 / 64 MiB，自动识别卷标 `WMOSGCC` 挂载至 `/opt/gcc`；`gcc` 自动注入 `--sysroot=/opt/gcc`、`-B` 与环境变量，支持真实 `-O2 -Wall -std=gnu11`、`-E`/`-S`/`-c`/`--run`、`as`/`ld`/`ar`/`nm`/`objdump`/`strip`/`ranlib`/`readelf` 及 `make CC=gcc`（未挂扩展盘时无缝回退 TinyCC；新增 `gnu_gcc_driver_v87_selftest()` 与 `h36_v87`）。
  - **静态纯 `x86-64-v1` `musl` GNU GCC 13.3.0 构建流水线与跨平台交叉编译工具（`build-gnu-gcc.sh`、`exec_gcc_test.c`、`wmos_gnu_gcc_toolchain.py`、`wmos_sdk.py`、`GNU_GCC_GUIDE.md`）**：产出并通过 `objdump` ISA 门禁与宿主机 `-O2` 冒烟的 `dist/wmos-gnu-gcc.img` 与 `dist/wmos-gnu-gcc-toolchain.tar.gz`，CI 升级为 **10 阶段 QEMU 校验**（Stage `[10/10]` 在 WMOS 内实机用 GNU GCC 13.3.0 编译并运行 GNU C11 程序）并发布 **22 项 GitHub Release 资产**。
- **验证结果**：
  - 本地双架构门禁：`x86_64`、`wmos-core` (`aarch64`)、`kernel-aarch64` 全部 **0 errors, 0 warnings**；`WMOS_GNU_GCC_TOOLCHAIN_SELFTEST_PASS` 与 `[wmos_sdk] self-test PASS` 通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`242` Rust 文件 / `446,057` 行、`15/15`、`f32/f64 = 0`）；`bash -n` 与 `CR = 0` 全部通过。
  - 云端 10 阶段 QEMU CI：[`#52001628833`](https://github.com/wmsir/wmos/actions/runs/52001628833)（`735a751`）**`success`**，Stage `[10/10]` 实机挂载 `dist/wmos-gnu-gcc.img`（`bus=virtio-blk label=WMOSGCC mount=/opt/gcc files=1287`），通过 `WMOS_EXEC_GCC_ABI_V87_OK`、`gcc (GCC) 13.3.0`、`gcc --run -O2 -Wall -std=gnu11`（输出 `WMOS_GNU_GCC_SMOKE_OK gnuc=13 align16=1 stmt_expr=25 clz=11 ctz=20 sqrt=12 rgb=123456`，`25,688 B` 静态 ELF64）、`gcc -S`、`gcc -c` 与 `ar rcs`。
  - 6 屏商业视觉 QA：**`59/60`**（`VERDICT: SHIP`）。

---

## [v86.0.0] - 2026-12-26 (Wave 3 ARM64 UEFI BOOTAA64.EFI Dual Images + wmos-core Shared FAT32/HTTP/PNG/WAV Stack + Full GB2312 6,763-Hanzi WMFNT2 Font Pack & 512-Slot Glyph LRU + /Users/wmos Persistent Home Sync + 9-Stage AAVMF CI & 20 Release Assets)

- **变更类型**：`feat` / `arm64` / `uefi` / `core` / `gfx` / `fs` / `tools` / `ci` / `docs`
- **改动文件**：
  - `A1-ARM64-UEFI-BOOTAA64`：`tools/wmos_arm64_uefi_builder.py`、`kernel-aarch64/src/uefi_boot.rs`
  - `A2-wmos-core-Shared-Stack`：`wmos-core/src/{shared_stack,lib}.rs`、`kernel-aarch64/src/{vfs,net_audio}.rs`
  - `A3-GB2312-Font-LRU`：`tools/wmos_pack_gb2312_font.py`、`kernel/src/gfx/{font_cjk,ttf}.rs`
  - `A4-HomeSync-DESIGN-v86`：`kernel/src/fs/{home_sync,mod}.rs`、`docs/DESIGN.md`
  - 集成、校验与文档：`kernel/src/main.rs`、`kernel-aarch64/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/CHANGELOG.md`、`README.md` 及全栈版本常量同步至 `86.0.0` / `26M8600`
- **变更摘要**：
  - **ARM64 UEFI `BOOTAA64.EFI` 与双镜像构建器（`wmos_arm64_uefi_builder.py`、`uefi_boot.rs`）**：生成符合 UEFI CA 2023（`.sbat`、`NX_COMPAT`、`SectionAlignment=4096`、`10/10 PASS`）的 `PE32+` `0xAA64` `BOOTAA64.EFI`，构建 GPT+FAT32 `dist/wmos-arm64.img` 与 El Torito `0xEF` `dist/wmos-arm64.iso`；`verify-qemu.sh` 升级为 **9 阶段**（新增 Stage `[9/9]` `qemu-system-aarch64 -M virt` `AAVMF` 引导 `dist/wmos-arm64.img`），`.github/workflows/build.yml` 发布 **20 项 GitHub Release 资产**。
  - **`wmos-core::shared_stack` 跨架构协议下沉（`shared_stack.rs`、`vfs.rs`、`net_audio.rs`）**：在 `#![no_std]` + `#![forbid(unsafe_code)]` 下实现共享 `CoreFat32Volume`、`CoreHttpCodec` 与 `CoreMediaCodec`（PNG/WAV）并接入 `kernel-aarch64`（`[wmos-arm64] uefi_core_v86`）。
  - **全量 GB2312 6,763 汉字 `WMFNT2` 字库、512 槽 `GlyphLruCache` 与 `/Users/wmos` 自动持久化（`wmos_pack_gb2312_font.py`、`font_cjk.rs`、`ttf.rs`、`home_sync.rs`、`DESIGN.md`）**：随盘内置 `/fonts/gb2312_6763.wmfnt`（459,912 字节，O(log n) 检索）与 512 槽真 LRU 缓存；新增 `WMHOME86` 持久化清单支持 `/Users/wmos`（兼容 `/home/wmos`）跨重启同步与 Live ISO 只读横幅（`h35_v86`）；全面刷新 `docs/DESIGN.md` 第 6/7 节至 `v86.0.0`。
- **验证结果**：
  - 本地双架构门禁：`x86_64`、`wmos-core` (`aarch64`)、`kernel-aarch64` 全部 **0 errors, 0 warnings**；`WMOS_ARM64_UEFI_BUILDER_SELFTEST_PASS` 与 `WMOS_GB2312_FONT_PACK_SELFTEST_PASS` 通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`241` Rust 文件 / `442,214` 行、`15/15`、`f32/f64 = 0`）；`bash -n` 与 `CR = 0` 全部通过。
  - 云端 9 阶段 QEMU CI：[`#51922197736`](https://github.com/wmsir/wmos/actions/runs/51922197736)（`7ebaa75`）一次 **`success`**，`[wmos] h35_v86 selftest ok gb2312_lru=ok home_sync=ok`、`[wmos-arm64] uefi_core_v86 ok uefi=ok core_stack=ok`，且 **Stage `[9/9]` `AAVMF` UEFI 实机引导 `dist/wmos-arm64.img` 通过**（`[wmos-arm64-uefi] BOOTAA64.EFI Stub OK -> Jumping 0x40080000` → `[wmos-arm64] boot ok (v86.0.0)`）。
  - 6 屏商业视觉 QA：**`60/60`**（每屏 `10/10`，`VERDICT: SHIP`）。

---

## [v85.0.0] - 2026-12-26 (Wave 2 Ring-3 FXSAVE64/FXRSTOR64 SIMD Isolation + Shared musl 1.2.5, Win64 GS_BASE/MS-x64↔SysV Trampoline/UNWIND_INFO + Android AXML/ARSC/Dalvik Exceptions, IA32_PAT WC Framebuffer & xHCI USBLEGSUP 3-Tier Hub Enumeration)

- **变更类型**：`feat` / `arch` / `user` / `compat` / `mem` / `gfx` / `drivers` / `tools` / `docs`
- **改动文件**：
  - `H1-Ring3-FXSAVE-musl`：`kernel/src/arch/cpu.rs`、`kernel/src/arch/syscall.rs`、`kernel/src/user/{proc,r3sched}.rs`、`scripts/build-images.sh`
  - `H2-Win64-ABI-Android-AXML`：`kernel/src/user/{compat_win,pe_apk}.rs`
  - `H3-PAT-WC-Framebuffer`：`kernel/src/mem/vmm.rs`、`kernel/src/gfx/fb.rs`
  - `H4-xHCI-Handoff-Hub-FW`：`kernel/src/drivers/xhci.rs`、`tools/wmos_pack_linux_fw.py`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `85.0.0` / `26M8500`
- **变更摘要**：
  - **Ring-3 16 字节对齐 `FXSAVE64`/`FXRSTOR64` 与共享 `musl 1.2.5` 运行时（`cpu.rs`、`proc.rs`、`r3sched.rs`、`build-images.sh`）**：新增 `Ring3FxSaveArea([u8; 512])`（零内核浮点、`FCW=0x037F`、`MXCSR=0x1F80`）实现每进程/线程 SSE/x87 上下文严格隔离，随盘打包基线 `x86-64-v1` `/lib/ld-musl-x86_64.so.1` 与 `/bin/musl_dyn_app.elf`（`ring3_fxsave_musl_v85_selftest()`）。
  - **Win64 `GS_BASE`/MS-x64↔SysV 跳板/`.pdata` 与 Android `AXML`/`resources.arsc`/Dalvik 异常展开（`compat_win.rs`、`pe_apk.rs`）**：补齐 `Win64GsBaseGuard`、`emit_msx64_to_sysv_trampoline`、`parse_pe_pdata_xdata`、二进制 `AXML`/`resources.arsc` 解析与 Dalvik 数组/`try_item` 异常展开（`win64_abi_android_axml_v85_selftest()`）。
  - **`IA32_PAT` Write-Combining 帧缓冲、xHCI `USBLEGSUP` 交接与三级 Hub 级联枚举（`vmm.rs`、`fb.rs`、`xhci.rs`、`wmos_pack_linux_fw.py`）**：编程 `IA32_PAT` (`0x277`) `PA4=WC (0x01)` 与 64 字节展开 `sfence` 扫描线刷新（`pat_wc_fb_v85_selftest()`）；xHCI 在 `HCRST` 前执行 `CapID=1` `USBLEGSUP` 交接与 20-bit `Route String` 三级 Hub 枚举（`xhci_handoff_hub_v85_selftest()` 与 `h34_v85` 聚合自检）；固件打包工具新增 `--harvest-upstream` 与 `--coverage-report`。
- **验证结果**：
  - 本地双架构门禁：`x86_64`、`wmos-core` (`aarch64`)、`kernel-aarch64` 全部 **0 errors, 0 warnings**；`wmos_pack_linux_fw.py --self-test` 通过；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`15/15`、`f32/f64 = 0`）；`scripts/*.sh` `CR = 0`。
  - 云端 8 阶段 QEMU CI：[`#51918959925`](https://github.com/wmsir/wmos/actions/runs/51918959925)（`16de31a`）一次 **`success`**，全部 5 条 `v85` 串口自检标记通过（`ring3_fxsave_v85`、`win64_axml_v85`、`pat_wc_v85`、`xhci_hub_v85`、`h34_v85`）。
  - 6 屏商业视觉 QA：**`59/60`**（`VERDICT: SHIP`）。

---

## [v84.0.0] - 2026-12-26 (Wave 1 Async Non-Blocking Live-Web Browser + HTTP Chunked/Deflate/Brotli/RFC 6265 Cookies/@media/ext-JS, Live Desktop Wine64/APK/Wayland GUI Windows, Photo Booth 6-Filter UVC Camera & Live TCP :631 IPP/2.0 Spooler + .wmvm Chromium Bundle Manager)

- **变更类型**：`feat` / `browser` / `gfx` / `desktop` / `camera` / `print` / `tools` / `ci` / `docs`
- **改动文件**：
  - `B1-Async-Browser-LiveWeb`：`kernel/src/gfx/{browser,web_engine}.rs`、`kernel/src/net/cookie.rs`
  - `B2-XPlatform-Desktop-Windows`：`kernel/src/gfx/{xplatform_win,mod,desktop}.rs`、`kernel/src/shell.rs`
  - `B3-PhotoBooth-UVC-App`：`kernel/src/drivers/uvc_cam.rs`、`kernel/src/gfx/apple_utils.rs`
  - `B4-IPP-Live-WMVM-Mgr`：`kernel/src/net/ipp_cups.rs`、`kernel/src/gfx/sys_overlays.rs`、`tools/wmos_chromium_bundle_mgr.py`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `84.0.0` / `26M8400`
- **变更摘要**：
  - **异步非阻塞现代浏览器协议长尾（`browser.rs`、`web_engine.rs`、`cookie.rs`）**：新增分帧 `AsyncNavJob` 非阻塞加载状态机与顶部 3px 进度条、`301/302/303/307/308` 多跳重定向、`chunked`/`deflate`/`zlib`/纯整数 RFC 7932 `Brotli` (`br`) 解码、完整 RFC 6265 Cookie Jar、视口 `@media` 过滤、外链 `<script src>` 与 `chrome://linux-vm` `.wmvm` 检查挂载页。
  - **跨生态桌面活窗口（`xplatform_win.rs`、`desktop.rs`、`shell.rs`）**：新增 `XPlatformWindowManager` 在桌面原生渲染可拖动/聚焦/关闭并转发键鼠事件的 Win64 Wine GDI/D3D11 窗口、Android APK `SurfaceFlinger`/Binder 手机窗口与 Wayland `wl_shm`/`xdg_toplevel` 顶层窗口，打通访达双击 `.exe`/`.apk` 与 `wine-gui`/`apk-gui`/`wayland-win` 命令。
  - **Photo Booth 6 滤镜相机、TCP `:631` IPP/2.0 打印与 `.wmvm` 工具（`uvc_cam.rs`、`apple_utils.rs`、`ipp_cups.rs`、`sys_overlays.rs`、`wmos_chromium_bundle_mgr.py`）**：新增 `AppleUtilTab::PhotoBooth` 实时相机（6 种纯整数滤镜、闪光胶片条与 BMP24 相册直存），打印弹窗接入 TCP `:631` HTTP/1.1 `POST /ipp/print` 与 `/tmp/spool/cups/` 假脱机队列，新增 `WMVMBND1` 校验和扩展镜像打包器与 `h33_v84` 聚合自检。
- **验证结果**：
  - 本地门禁：`x86_64` `cargo build --release` **0 errors, 0 warnings**；`wmos_redteam_audit.py audit` **`OVERALL VERDICT: PASS`**（`15/15`、`f32/f64 = 0`）；`scripts/*.sh` `CR = 0`。
  - 云端 8 阶段 QEMU CI：[`#51915803202`](https://github.com/wmsir/wmos/actions/runs/51915803202)（`c4aace4`）**`success`**，全部 5 条 `v84` 串口自检标记通过（`browser_async_v84`、`xplat_win_v84`、`photobooth_v84`、`ipp_live_v84`、`h33_v84`）。
  - 6 屏商业视觉 QA：**`60/60`**（每屏 `10/10`，`VERDICT: SHIP`）。
  - 注：修复 `xplatform_gui_windows_v84_selftest()` Z 序点击坐标（`(wcx + 80, wcy + 90)` → `(wcx + 12, wcy + 12)`，避开层叠的 `apk_id`）。

---

## [v83.0.0] - 2026-12-26 (Wave 3 Linux glibc/musl PT_INTERP + Ring-3 vDSO + Binary Wayland Compositor, Deep Win64 Wine Multi-DLL GDI/D3D11 + Android ART/Binder/SurfaceFlinger, Multi-Core Lockless Epoch-RCU/SeqLock/IrqWaitQueue & Dual-Arch wmos-core 24-App Suite + Microsoft UEFI CA .sbat/TPM2 Kit)

- **变更类型**：`feat` / `user` / `wayland` / `wine` / `android` / `smp` / `arm64` / `core` / `security` / `build` / `ci` / `docs`
- **改动文件**：
  - `U1-Glibc-vDSO-Wayland`：`kernel/src/user/{wayland_sysroot,elf,mod}.rs`
  - `U2-Wine64-GDI-D3D11-ART-Binder`：`kernel/src/user/pe_apk.rs`
  - `U3-SMP-Lockless-RCU-IrqWaitQueue`：`kernel/src/arch/sync.rs`、`kernel/src/fs/mod.rs`、`kernel/src/net/mod.rs`
  - `U4-DualArch-24Apps-MSFT-UEFI-CA`：`wmos-core/src/{unified_suite,lib}.rs`、`kernel-aarch64/src/apps_ui.rs`、`tools/wmos_msft_uefi_ca_kit.py`
  - 集成、校验与文档：`kernel/src/main.rs`、`kernel/src/gfx/{kiosk,browser}.rs`、`kernel-aarch64/src/{main,ui}.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `83.0.0` / `26M8300`
- **变更摘要**：
  - **Linux `glibc`/`musl` `PT_INTERP` 动态链接、W^X Ring-3 `vDSO` 与真实二进制 Wayland 合成器（`wayland_sysroot.rs`、`elf.rs`）**：支持 `PT_INTERP` Sysroot `.so` 解析与 TLS 重定位、4 KiB Ring-3 `linux-vdso.so.1` ELF64 页（`AT_SYSINFO_EHDR`），以及真实 32 位小端二进制 Wayland 线协议合成器 `WaylandWireCompositor`（`wl_shm_pool` `SCM_RIGHTS` `memfd` `ARGB8888` 与 `xdg_wm_base`/`xdg_toplevel` 双缓冲窗口合成）。
  - **深度 Win64 Wine 多 DLL 子系统与 Android ART `.oat` / `/dev/binder` / `SurfaceFlinger`（`pe_apk.rs`）**：构建 64 位 Windows `GS` TEB/PEB 与 7-DLL 模块表，实现 `ntdll`/`advapi32` 层级注册表、`user32`+`gdi32` 离屏 `ARGB8888` 窗口绘制及 `d3d11`+`dxgi` Q16.16 Z-buffer 3D 三角形光栅化；Android 容器升级支持 `OatArchive` (`oat\n088\0`) 多类分派、`BinderParcel`/`BinderIpcBus` 四大系统服务与 4×4 超采样 `AndroidSurfaceCanvas`。
  - **多核无锁 Epoch-RCU / `SeqLock` / `IrqWaitQueue`、双架构 `wmos-core` 24 应用全量统一与微软 UEFI CA 工具包（`sync.rs`、`fs/mod.rs`、`net/mod.rs`、`unified_suite.rs`、`apps_ui.rs`、`wmos_msft_uefi_ca_kit.py`）**：落地 64 字节对齐无锁 RCU 宽限期回收、`SeqLock`、`PerCpuMagazine`、64 槽无锁 RCU VFS Dentry 缓存与 MSI-X 中断完成队列；将全部 24 款商业应用跨架构统一至 `wmos-core` 并接入原生 `ARM64` 三形态 UI；配套 `PE32+` `.sbat` 注入、`MSCF` `.cab` 提交档案、外部 PKCS#7 签名拼接与 TPM 2.0 `PCR0..PCR7` 校验工具；新增 `h32_v83` 与 `[wmos-arm64] unified_24apps_v83` 聚合自检。
- **验证结果**：
  - 本地双架构门禁与红队审计：`x86_64-unknown-none` + `wmos-core` + `aarch64` **0 errors, 0 warnings**；`tools/wmos_msft_uefi_ca_kit.py --self-test` `WMOS_MSFT_UEFI_CA_KIT_SELFTEST_PASS`；`tools/wmos_redteam_audit.py audit` `OVERALL VERDICT: PASS`（`247` Rust 文件 / `436,471` 行，`0` 浮点、`0` 密钥泄露、`15/15` 协议解析器全部通过）。
  - 云端 8 阶段双架构 QEMU 实机校验与 6 屏商业视觉终审：GitHub Actions [`#51893879308`](https://github.com/wmsir/wmos/actions/runs/51893879308) `success`（`[wmos] h32_v83 selftest ok glibc_wayland=ok wine_art=ok smp_rcu=ok core_24apps=ok`、`[wmos-arm64] unified_24apps_v83 selftest ok catalog=24 core_shared=ok render_all=ok`、`lockstats acq=9458 cont=0 viol=0`），6 屏独立视觉终审满分通过 `VERDICT: SHIP`（`10 / 10 / 10 / 10 / 10 / 10`）。

---

## [v82.0.0] - 2026-12-26 (Wave 2 Bare-Metal GPU 3D SPIR-V Shader & 4K60 VA-API HEVC/AV1/HDR10 + Pre-Bundled Wi-Fi/BT Firmware / OEM BIOS AML Quirks / 1080p UVC 1.5 / IPP AirPrint CUPS: Intel Xe GuC/RCS & AMD RDNA PM4 3D Rings + SPIR-V 0x07230203 Q16 Shader + DMA-BUF Zero-Copy, QuickSync/VCN VA-API + HEVC/AV1/4K P010 HDR10 Scanline, ISO Built-In WMFWBND1 + CN/US/EU/JP RegDom + OEM _OSI/LPS0, 1080p Isochronous UVC & RFC 8010/8011 IPP/2.0 PDF/PWG-Raster Printing)

- **变更类型**：`feat` / `gpu` / `media` / `drivers` / `arch` / `net` / `build` / `ci` / `docs`
- **改动文件**：
  - `G1-GPU3D-SPIRV-DMABUF`：`kernel/src/drivers/virtio_gpu.rs`、`kernel/src/gfx/compositor_v2.rs`
  - `G2-4K60-VAAPI-HEVC-AV1-HDR10`：`kernel/src/gfx/{codec,media}.rs`
  - `G3-Builtin-Firmware-OEM-AML`：`scripts/build-images.sh`、`kernel/src/drivers/wifi_hw.rs`、`kernel/src/arch/aml.rs`
  - `G4-1080p-UVC-IPP-AirPrint`：`kernel/src/drivers/uvc_cam.rs`、`kernel/src/net/{ipp_cups,mod}.rs`、`kernel/src/gfx/sys_overlays.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `82.0.0` / `26M8200`
- **变更摘要**：
  - **裸金属 GPU 3D 命令环、SPIR-V Q16 着色器编译与 DMA-BUF 零拷贝合成（`virtio_gpu.rs`、`compositor_v2.rs`）**：实现 4 KiB 对齐 Intel Gen12/Xe `XeRcsCommandRing` 与 AMD RDNA `AmdRdnaPm4Ring` 3D 命令环及 64 位围栏回写、`DmaBufRegistry` 零拷贝跨设备表面共享，以及 Khronos SPIR-V (`0x07230203`) Q16.16 纯整数着色器编译器与 `Gpu3dTileCompositor` 64×64 瓦片卸载管线。
  - **4K60 VA-API 硬解描述符与纯整数 HEVC/AV1/HDR10 逐扫描线解码（`codec.rs`、`media.rs`）**：扩展 Intel QuickSync VDBOX、AMD VCN 3/4 与 VirtIO-Video VA-API 封包，原生实现 HEVC (H.265) 帧内 CTU 解码器、AV1 OBU 帧内解码器及 64 项单调 PQ→sRGB 查表逐扫描线将 `3840×2160` 4K `P010` HDR10 零全帧重分配降采样输出。
  - **随盘内置无线固件包、零售笔记本 DSDT `_OSI`/`LPS0` 方言、1080p 等时 UVC 与 IPP/2.0 免驱打印（`build-images.sh`、`wifi_hw.rs`、`aml.rs`、`uvc_cam.rs`、`ipp_cups.rs`、`sys_overlays.rs`）**：构建镜像时自动将 12 项 `WHENCE` 无线/蓝牙微码内置进 `/lib/firmware/wmos-linux-fw.wmfw`，支持 `CN/US/EU/JP` DFS 频谱与射频校准及 ThinkPad/Dell/HP/ASUS/MacBook BIOS DSDT `_OSI`/`_REG`/`Mutex`/`LPS0` S0ix（`oem_aml_osi_v82_selftest()` 使用 RAII 暂存并还原全局 `AML_EC_BRIDGE` 以无损验证未挂载→`_REG(3,1)` 自动激活闭环）；新增 USB 3.x 高速等时 1080p UVC 1.5 无撕裂帧重组与 RFC 8010/8011 IPP/2.0 AirPrint/CUPS 免驱 PDF 1.4 & `"RaS2"` PWG-Raster 打印系统；新增 `h31_v82` 聚合自检。
- **验证结果**：
  - 本地双架构门禁与红队审计：`x86_64-unknown-none` + `wmos-core` + `aarch64` **0 errors, 0 warnings**；`tools/wmos_redteam_audit.py audit` `OVERALL VERDICT: PASS`（`237` Rust 文件 / `419,633` 行，`0` 浮点、`0` 密钥泄露、`15/15` 协议解析器全部通过）。
  - 云端 8 阶段双架构 QEMU 实机校验与 6 屏商业视觉终审：GitHub Actions [`#51886832940`](https://github.com/wmsir/wmos/actions/runs/51886832940) `success`（`[wmos] h31_v82 selftest ok gpu_3d_spirv=ok vaapi_4k=ok silicon_fw=ok uvc_ipp=ok`、`lockstats acq=9063 cont=0 viol=0`），6 屏独立视觉终审 `VERDICT: SHIP`（`10 / 9.5 / 10 / 10 / 10 / 9.5`）。

---

## [v81.0.0] - 2026-12-26 (Wave 1 256 GiB x86_64 / 32 GiB ARM64 Dynamic Buddy RAM & Non-VT-x Native Modern Web Engine: 64-Zone 256 GiB PMM + Order-9 2 MiB Buddy + 4 GiB Auto-Growing Heap + 2 MiB HugePage VMM, 16-Stripe 2 GiB Unified PageCache + 4 GiB Sparse Zswap, ARM64 32 GiB DTB MMU + Multi-Arena Heap, Non-VT-x Flex/Grid/calc() + Live DOM/Wasm + WebGL-Q16 3D Shader + WebRTC SRTP & Pre-Bundled Browser Assets)

- **变更类型**：`feat` / `mem` / `arm64` / `gfx` / `web` / `build` / `ci` / `docs`
- **改动文件**：
  - `M1-256GB-PMM-4GB-Heap-VMM`：`kernel/src/mem/{pmm,vmm,heap}.rs`
  - `M2-2GB-PageCache-4GB-Zswap`：`kernel/src/mem/{pagecache,swap}.rs`
  - `M3-ARM64-32GB-Dynamic-MMU`：`kernel-aarch64/src/{mmu_live,mmu,alloc_heap,main}.rs`
  - `M4-NonVTx-WebGL-Wasm-WebRTC`：`kernel/src/gfx/{web_engine,browser}.rs`、`scripts/build-images.sh`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `81.0.0` / `26M8100`
- **变更摘要**：
  - **突破 4 GB 物理内存墙与 GB 级大内存子系统（`pmm.rs`、`vmm.rs`、`heap.rs`、`pagecache.rs`、`swap.rs`、`kernel-aarch64`）**：`x86_64` 升级为 64 区段 `256 GiB` HHDM 自举高位物理内存 + Order 0..=9 `2 MiB` 连续伙伴分配器（保留 `<4 GiB` DMA32 池）、VMM `2 MiB` 大页映射与 `4 GiB` 按需自动扩容内核堆；16 分片统一页缓存按 RAM 比例自适应扩展至 `2 GiB`（64 页自适应预读），两级稀疏目录 + `WZR1` `ZswapPool` 提供 `4 GiB` 内存压缩交换；原生 `ARM64` 自动解析 DTB `/memory` 动态映射最高 `32 GiB` 物理 RAM 与 8-Arena 多区段堆。
  - **免 VT-x 原生现代 Web 引擎与开箱内置运行包（`web_engine.rs`、`browser.rs`、`build-images.sh`）**：原生实现 Q16.16 嵌套 Flexbox/Grid/`calc()` 盒布局求解器、实时 `<script>` DOM + 内联 `WebAssembly.instantiate` 运行时、`<canvas>` WebGL-Q16 3D 深度缓冲可编程着色器及 WebRTC（SDP + STUN + SRTP + SCTP DataChannel），并在 ISO/IMG 内开箱预置 `/system/browser/` 运行资产；新增 `h30_v81` 与 `[wmos-arm64] mem_scale_v81` 聚合自检。
- **验证结果**：
  - 本地门禁：`V81_X64_RC=0 V81_X64_WARN=0`、`V81_ARM64_CORE_RC=0 V81_ARM64_ALL_RC=0`、`SH_CR_TOTAL=0`、`wmos_redteam_audit.py` **OVERALL VERDICT: PASS**（236 Rust 文件 / 405,903 行、`f32/f64=0`、`15/15 PASS`）。
  - 8 阶段双架构 CI：[Run #51879964134](https://github.com/wmsir/wmos/actions/runs/51879964134)（`a01e340`，耗时 `27m05s`，**`success`**，零回归）：`[wmos] h30_v81 selftest ok mem_256g=ok cache_zswap=ok native_web=ok`、`lockstats acq=23725 cont=0 viol=0`、`[wmos-arm64] boot ok (v81.0.0)` + `[wmos-arm64] mem_scale_v81 selftest ok dtb_32g_mmu=ok block_2m_wx=ok multi_arena_heap=ok`。
  - 六屏 Chrome + Apple 视觉终审：Chrome `9.5/10` / macOS `10/10` / iPadOS `10/10` / iOS `10/10` / Kiosk `10/10` / ARM64 `10/10`（**6/6 PASS，`VERDICT: SHIP`**）。

---

## [v80.0.0] - 2026-12-26 (Wave 3 App Ecosystem, Live Internet Protocols & Commercial Production Ops: Linux ABI io_uring/inotify/SCM_RIGHTS+memfd/AF_NETLINK, Win64 PE32+ & Android APK/DEX Sandbox Containers, Live SMTP/IMAP4rev1/CalDAV/Open-Meteo/OSM/Multi-Account Chat, UEFI Secure Boot PE32+ Authenticode Signer, SQLite-WAL HA Cloud & NTFS/JBD2 Power-Loss Hardening)

- **变更类型**：`feat` / `syscall` / `user` / `gfx` / `fs` / `installer` / `tools` / `deploy` / `ci` / `docs`
- **改动文件**：
  - `E1-Linux-ABI-v80`：`kernel/src/arch/syscall.rs`、`kernel/src/fs/procfs.rs`
  - `E2-Win64-PE-Android-APK-VM`：`kernel/src/user/{pe_apk,mod}.rs`、`kernel/src/shell.rs`
  - `E3-Live-Internet-Protocol-Apps`：`kernel/src/gfx/{apple_suite,calendar,chat}.rs`
  - `E4-UEFI-Authenticode-SecureBoot`：`tools/wmos_uefi_authenticode.py`、`scripts/build-images.sh`
  - `E5-Prod-HA-Cloud-NTFS-JBD2`：`tools/wmos_prod_cloud_ha.py`、`deploy/docker-compose.prod.yml`、`tools/wmos_ntfs_powerloss_burnin.py`、`kernel/src/{installer,fs/fsck}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `80.0.0` / `26M8000`
- **变更摘要**：
  - **Linux ABI 深度扩展与跨生态 Win64 PE / Android APK 沙箱容器（`syscall.rs`、`procfs.rs`、`pe_apk.rs`、`shell.rs`）**：补齐 `io_uring` (`425..427` SQE/CQE 共享环)、`inotify` (`294/254/255`)、`memfd_create` 文件密封、`AF_UNIX` `SCM_RIGHTS` 描述符传递、`AF_NETLINK` (`RTM_GETLINK`/`RTM_GETADDR`) 与 `eventfd2`/`signalfd4`/`timerfd`；新增 Windows PE32+ (`.exe` 重定位 + Win32 `KERNEL32`/`USER32` IAT 桥接，`pe-run`/`wine-lite`) 与 Android `.apk`/`classes.dex` Dalvik 字节码虚拟机沙箱 (`apk-run`)。
  - **默认应用接入真实标准互联网协议（`apple_suite.rs`、`calendar.rs`、`chat.rs`）**：邮件接入 RFC 5321 ESMTP + RFC 3501 IMAP4rev1 字面量收件同步、日历接入 RFC 5545 `.ics` / RFC 4791 CalDAV 双向同步、天气接入 Open-Meteo HTTPS JSON 纯整数十分位解析、地图接入 172 项 Q30 墨卡托 OSM XYZ 瓦片 16 槽 LRU 缓存、聊天支持多账号 HMAC 会话与持久化离线发件队列。
  - **UEFI Secure Boot Authenticode 签名、生产高可用云与 NTFS 双系统无损缩容 / 200 轮掉电 JBD2 烤机（`wmos_uefi_authenticode.py`、`build-images.sh`、`wmos_prod_cloud_ha.py`、`docker-compose.prod.yml`、`wmos_ntfs_powerloss_burnin.py`、`installer.rs`、`fsck.rs`）**：构建镜像时自动对 `BOOTX64.EFI` 嵌入标准 PE32+ Authenticode PKCS#7 签名并输出 `PK/KEK/db.esl` MOK 套件；配套 SQLite-WAL 商店 `206 Range` CDN + `WMDELTA2` 灰度熔断 OTA + `WMOS-SYNC2:` 乐观锁零知识库 + `WMOSDUMP1` 自动崩溃符号化，以及 NTFS `$Boot`/`$Bitmap` 无损缩容、`WMBCDKP1` GPT+BCD 一键回滚胶囊与突发掉电 JBD2 零损坏自测；新增 `h29_v80` 聚合自检。
- **验证结果**：
  - 本地门禁：`V80_X64_RC=0 V80_X64_WARN=0`、`V80_ARM64_CORE_RC=0 V80_ARM64_ALL_RC=0`、`WMOS_UEFI_AUTHENTICODE_SELFTEST_PASS`、`WMOS_PROD_CLOUD_HA_SELFTEST_PASS`、`WMOS_NTFS_POWERLOSS_SELFTEST_PASS`、`SH_CR_TOTAL=0`、`wmos_redteam_audit.py` **OVERALL VERDICT: PASS**（236 Rust 文件 / 393,329 行、`f32/f64=0`、`verify_user_=72`、`15/15 PASS`）。
  - 8 阶段双架构 CI：[Run #51851005631](https://github.com/wmsir/wmos/actions/runs/51851005631)（`1a87a38`，耗时 `23m13s`，**`success`**，零回归）：`BOOTX64.EFI` PE32+ Authenticode 实机 OVMF 引导通过、`[wmos] h29_v80 selftest ok linux_abi=ok pe_apk_vm=ok live_net_apps=ok ntfs_jbd2=ok`、`lockstats acq=23044 cont=0 viol=0`、`[wmos-arm64] boot ok (v80.0.0)` + `mobile_soc_v79 ok`。
  - 六屏 Chrome + Apple 视觉终审：Chrome `9.5/10` / macOS `10/10` / iPadOS `10/10` / iOS `10/10` / Kiosk `10/10` / ARM64 `10/10`（**6/6 PASS，`VERDICT: SHIP`**）。

---

## [v79.0.0] - 2026-12-26 (Wave 2 Bare-Metal Silicon Display/Wi-Fi/ACPI DSDT Stack & Native Mobile ARM64 Hardware HAL: Intel Gen9/Xe & AMD DCN VSync + 64x64 HW Cursor + DP/CEA-861 HPD, WMFWBND1 Firmware DMA + 802.11ax HE + WPA2/WPA3 4-Way EAPOL + BT HCI Patch/mSBC, Laptop DSDT AML Dynamic Evaluator + S3 RLE/CRC32 VRAM Vault, ARM64 Snapdragon/Dimensity/RK3588 FDT + MIPI-DSI + 10-Point Multi-Touch + SDHCI/UFS + PMIC + 5G QMI)

- **变更类型**：`feat` / `drivers` / `arch` / `gfx` / `arm64` / `tools` / `ci` / `docs`
- **改动文件**：
  - `B1-GPU-VSync-HPD`：`kernel/src/drivers/{virtio_gpu,edid}.rs`、`kernel/src/gfx/compositor_v2.rs`
  - `B2-WiFi-BT-Firmware-DMA`：`tools/wmos_pack_linux_fw.py`、`kernel/src/drivers/{wifi_hw,bt}.rs`
  - `B3-Laptop-DSDT-S3-Vault`：`kernel/src/arch/aml.rs`、`kernel/src/drivers/acpi_ec.rs`
  - `B4-ARM64-Mobile-SoC-HAL`：`kernel-aarch64/src/{dtb,gpu,virtio_blk,soc,main}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `79.0.0` / `26M7900`
- **变更摘要**：
  - **裸金属显示管线、硬件光标快径与 DP/HDMI HPD 链路训练（`virtio_gpu.rs`、`edid.rs`、`compositor_v2.rs`）**：实现 Intel Gen9/Xe 与 AMD DCN 显示寄存器 HAL、三缓冲 VBlank/VSync 无撕裂翻转、`64×64` ARGB 硬件光标层零脏块直通、DisplayPort DPCD 时钟恢复+信道均衡链路训练与 CEA-861 HPD 热插拔重协商。
  - **物理无线固件合法打包、4 KiB DMA 上传、802.11ax HE 与 WPA2/WPA3 四次握手（`wmos_pack_linux_fw.py`、`wifi_hw.rs`、`bt.rs`）**：校验 `WHENCE` 许可打包 `WMFWBND1` 容器，实现 4 KiB 页对齐 DMA 环固件上传、802.11ax HE 160MHz 协商、完整 WPA2-PSK/WPA3-SAE 四次 EAPOL 握手与蓝牙 HCI 补丁/mSBC 宽带语音。
  - **真机笔记本 DSDT AML 动态求值、S3 显存防花屏恢复与移动 ARM64 SoC 外设栈（`aml.rs`、`acpi_ec.rs`、`kernel-aarch64/src/{dtb,gpu,virtio_blk,soc}.rs`）**：动态求值笔记本 DSDT `_BST`/`_PSR`/`_TMP`/`_LID`/`_PTS`/`_WAK`，联动 256 字节 EC 空间、5 档迟滞风扇曲线、`_Qxx` 热键与 S3 RLE+CRC-32 显存恢复；原生 ARM64 新增 Snapdragon/Dimensity/RK3588 FDT 发现、MIPI-DSI DCS、Goodix/FocalTech 10 点电容触控、SDHCI ADMA2 + UFS UPIU 闪存、PMIC USB-PD 电量计与 5G QMI 基带；新增 `h28_v79` 与 `[wmos-arm64] mobile_soc_v79` 聚合自检。
- **验证结果**：
  - 本地门禁：`V79_X64_RC=0 V79_X64_WARN=0`、`V79_ARM64_CORE_RC=0 V79_ARM64_ALL_RC=0`、`WMOS_LINUX_FW_PACK_SELFTEST_PASS`、`SH_CR_TOTAL=0`、`wmos_redteam_audit.py` **OVERALL VERDICT: PASS**（235 Rust 文件 / 379,216 行、`f32/f64=0`、`15/15 PASS`）。
  - 8 阶段双架构 CI：[Run #51843960236](https://github.com/wmsir/wmos/actions/runs/51843960236)（`6acd40c`，耗时 `21m44s`，**`success`**，零回归）：`[wmos] h28_v79 selftest ok gpu_vsync_hpd=ok wifi_bt_dma=ok acpi_dsdt_s3=ok`、`lockstats acq=23239 cont=0 viol=0`、`[wmos-arm64] boot ok (v79.0.0)` + `[wmos-arm64] mobile_soc_v79 selftest ok fdt_dsi=ok mt10_touch=ok sdhci_ufs=ok pmic_qmi=ok`。
  - 六屏 Chrome + Apple 视觉终审：Chrome `9.5/10` / macOS `10/10` / iPadOS `10/10` / iOS `10/10` / Kiosk `10/10` / ARM64 `10/10`（**6/6 PASS，`VERDICT: SHIP`**）。

---

## [v78.0.0] - 2026-12-26 (Wave 1 Next-Gen Browser Engine & 1080p Multimedia/HDA Audio Matrix: Pure-Rust WebP VP8L/VP8 + Inline SVG RGBA + 9,098-Char GBK/GB18030, Blink CSS Vars/Sticky/Z-Index/Pseudo + SPA Observers/IndexedDB/WebSocket + HTML5 Video/Audio + Offline Chromium VM Builder, 1080p VideoStreamRing + Lossless FLAC + Zero-Disk EBML, 12-Codec Realtek/HDMI HDA EAPD Unmute + Jack-Sense + UAC/BT A2DP SBC)

- **变更类型**：`feat` / `gfx` / `drivers` / `media` / `tools` / `ci` / `docs`
- **改动文件**：
  - `W1-WebP-SVG-GBK`：`kernel/src/gfx/{webp_gbk,svg,mod}.rs`
  - `W2-Blink-CSS-SPA-WebAPIs`：`kernel/src/gfx/web_engine.rs`
  - `W3-Chrome-HTML5-ChromiumVM`：`kernel/src/gfx/browser.rs`、`tools/wmos_build_chromium_vm.py`
  - `W4-1080p-Ring-FLAC-EBML`：`kernel/src/gfx/{media,player}.rs`
  - `W5-HDA-Matrix-JackSense-A2DP`：`kernel/src/drivers/{audio,coreaudio}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `78.0.0` / `26M7800`
- **变更摘要**：
  - **WebP、内联 SVG 与 GBK/GB18030 中文网页支持（`webp_gbk.rs`、`svg.rs`）**：实现纯整数 RFC 9649 `VP8L` 无损与 RFC 6386 `VP8` 关键帧 WebP 透明解码、SVG 椭圆弧/`data:image/svg+xml` 8 位直通 Alpha 光栅化，以及覆盖 9,098 字的 `GB2312/GBK/GB18030 → UTF-8` 自动检测转码。
  - **Blink 级 CSS、SPA 运行时、HTML5 音视频与离线真 Chromium 构建器（`web_engine.rs`、`browser.rs`、`wmos_build_chromium_vm.py`）**：补齐 CSS `--*`/`var()`、`position: sticky/fixed/absolute`、`z_index`、伪类/伪元素、`box-shadow`、线性渐变、`MutationObserver`、`IntersectionObserver`、`IndexedDB`、RFC 6455 `WebSocket`、HTML5 `<video>`/`<audio>` 网页内联交互播放器及离线 Linux Chromium MicroVM 镜像构建器。
  - **1080p 流式环形视频缓冲、纯 Rust 无损 FLAC 与实体机 HDA 声卡/蓝牙 A2DP 矩阵（`media.rs`、`player.rs`、`audio.rs`、`coreaudio.rs`）**：实现 8 槽复用 `1920×1080` `VideoStreamRing`、零插件 RFC 9639 `.flac` 无损音频编解码与零盘 EBML `.mkv`/`.webm` 解复用；新增 12 款 Realtek `ALC256/269/285/295/897/1220`/Cirrus/Conexant/HDMI HDA EAPD 自动解静音矩阵、3.5mm `Jack Sense` 耳机热切、USB Audio 1ms 同步分包与 80 阶 PQMF 蓝牙 A2DP SBC 编码器；新增 `h27_v78` 聚合自检纳入双架构 CI。
- **验证结果**：
  - 本地门禁：`X64_RC=0 X64_WARN=0`、`ARM64_CORE_RC=0 ARM64_ALL_RC=0`、`WMOS_CHROMIUM_VM_BUILDER_SELFTEST_PASS`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`、`SH_CR_TOTAL=0`、`wmos_redteam_audit.py` **OVERALL VERDICT: PASS**（235 Rust 文件 / 366,410 行、`f32/f64=0`、`15/15 PASS`）。
  - 8 阶段双架构 CI：[Run #51840900205](https://github.com/wmsir/wmos/actions/runs/51840900205)（`17c54c6`，耗时 `21m57s`，**`success`**，零回归）：`[wmos] h27_v78 selftest ok webp_gbk=ok spa_css=ok browser_v78=ok media_1080p_flac=ok hda_a2dp=ok`、`lockstats acq=9773 cont=0 viol=0`、`dualboot ok`、`[wmos-arm64] boot ok (v78.0.0)` + `parity_v75 ok`。
  - 六屏 Chrome + Apple 视觉终审：Chrome `9.0/10` / macOS `9.5/10` / iPadOS `9.5/10` / iOS `9.0/10` / Kiosk `9.8/10` / ARM64 `9.5/10`（**6/6 PASS，`VERDICT: SHIP`**）。

---

## [v77.0.0] - 2026-12-25 (Chrome-Authentic 2D Web Renderer + PNG RGBA Transparency, Out-of-the-Box 0-Disk Built-in Studio MP3/MP4 Playback & Complete Removal of Coarse/Low-Res Pictures)

- **变更类型**：`feat` / `gfx` / `media` / `assets` / `boot` / `ci` / `docs`
- **改动文件**：
  - `C1-PNG-RGBA-CSS-Engine`：`kernel/src/gfx/{png,web_engine}.rs`
  - `C2-Chrome-2D-Clean-Browser`：`kernel/src/gfx/browser.rs`
  - `C3-Builtin-MP3-MP4-0Disk`：`scripts/build-images.sh`、`boot/limine.conf`、`kernel/src/gfx/{media,player}.rs`、`kernel/src/installer.rs`
  - `C4-Clean-Studio-Pictures`：删除 `kernel/assets/{cupertino_photo.png,ocean_wave.gif}`，重制 `kernel/assets/arm64_{sequoia,silk}_640x480.jpg`，更新 `kernel/src/gfx/{wallpaper,apple_utils,apps,desktop,image_editor}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `77.0.0` / `26M7700`
- **变更摘要**：
  - **浏览器真实谷歌 Chrome 级显示与净化（`png.rs`、`web_engine.rs`、`browser.rs`）**：移除网页正文强插的 `TLS 1.3 TOFU` 调试框（改为点击地址栏锁图标弹出证书浮层）与每张图下方内联 `设为桌面壁纸` 按钮/原始 URL（改为右键图片菜单）；实现 PNG 完整 8 位 RGBA + `tRNS` 透明通道与实时 Alpha 混合彻底消除透明头像黑底框；外网页面默认纯白 `#FFFFFF` 画布并支持 `<style>`/外链 CSS 级联、`display: none` 裁剪、水平导航栏 `NavRow`、并排搜索表单 `FormRow`、行内混排 `RichLine`、多列新闻网格 `CardGrid`、HTML `Table` 及 24 图并发缓存与 GZIP 自动解压。
  - **开箱内置 MP3/MP4 音视频与 0 盘 Live ISO 播放（`build-images.sh`、`limine.conf`、`main.rs`、`installer.rs`、`media.rs`、`player.rs`）**：全部清除 `testsrc2`/`smptebars` 彩条视频，基于高清摄影母片生成带立体声和弦配乐的 `demo_h264.mp4`、`clip_mjpeg.mp4` 及 `music.mp3`/`aurora_chill.mp3` 并通过 Limine 引导模块直载入 RAMFS `/bin/`、`/home/wmos/Music/` 与 `/home/wmos/Videos/`；`media.rs` 补齐 MP4 内嵌 MP3 音轨解码与库扫描优先级，`player.rs` 实现开箱自动播放与连续音频流。
  - **系统粗糙图片彻底清除（`kernel/assets/`、`wallpaper.rs`、`apple_utils.rs`、`apps.rs`、`desktop.rs`、`image_editor.rs`）**：永久删除 8 位颗粒感 `cupertino_photo.png`、色带失真 `ocean_wave.gif` 以及 320×180 `*.bmp` 与 `paint.bmp`，`/home/wmos/Pictures/` 仅保留 6 张 4K/1080p 真实摄影母片并重制 ARM64 高清壁纸；新增 `h26_v77` 聚合自检、0 盘 ISO 实机 MP3/MP4 解码验收与 `chrome-preview.png` 网页渲染实拍截图。
- **验证结果**：
  - 本地门禁：`X64_RC=0 X64_WARN=0`、`ARM64_CORE_RC=0 ARM64_V77_ALL_RC=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`、`SH_CR_TOTAL=0`、`wmos_redteam_audit.py` **OVERALL VERDICT: PASS**（234 Rust 文件 / 351,458+ 行、`f32/f64=0`、`15/15 PASS`）。
  - 8 阶段双架构 CI：[Run #51822987950](https://github.com/wmsir/wmos/actions/runs/51822987950)（`a04228d`，耗时 `21m25s`，**`success`**，零回归）：7/7 零盘 Limine 模块（含 `mp3dec.elf`、`h264dec.elf`、内置 MP3/MP4）全部加载并通过 Stage `[6c/6]` 0 磁盘实时解码、`[wmos] h26_v77 selftest ok css_rgba=ok chrome_2d=ok builtin_media=ok clean_assets=ok`、`chrome img ok .../avatar.png w=48 h=48 rgba=true`、`lockstats acq=22848 cont=0 viol=0`、`10/10 CERTIFIED`、`Ring-3 ELF exit=0 Count = 64`、`net_nat ok`、`[wmos-arm64] boot ok (v77.0.0)` + `parity_v75 ok`。
  - 六屏 Chrome + Apple 视觉终审：Chrome `9.5/10` / macOS `10/10` / iPadOS `10/10` / iOS `10/10` / Kiosk `10/10` / ARM64 `10/10`（**6/6 PASS，`VERDICT: SHIP`**）。

---

## [v76.0.0] - 2026-12-25 (Wave 3 Bare-Metal Hardware Daily-Driver & Modern Cloud/Web Parity: WPA3 Encrypted Wi-Fi + BT SSP/A2DP, Multi-Display Retina HiDPI + I2C-HID Precision Touchpad + S3 Lid/PWM, xHCI Auto-Mount/Safe Eject + UVC Photo Booth + Audio Routing/Mic Ring, Web Engine v7 + 7-Domain E2EE Cloud Sync + Signed Dependency App Store)

- **变更类型**：`feat` / `drivers` / `gfx` / `net` / `pkg` / `ci` / `docs`
- **改动文件**：
  - `H1-WiFi-BT-DriverHardening`：`kernel/src/drivers/{wifi_hw,bt}.rs`
  - `H2-MultiDisplay-HiDPI-Touchpad-Power`：`kernel/src/drivers/{edid,i2c_hid,acpi_ec}.rs`、`kernel/src/gfx/compositor_v2.rs`
  - `H3-USB-Hotplug-Automount-UVC-Audio`：`kernel/src/drivers/{xhci,uvc_cam,coreaudio}.rs`
  - `H4-WebEngine-CloudSync-AppStore`：`kernel/src/gfx/{web_engine,browser}.rs`、`kernel/src/net/cloud.rs`、`kernel/src/pkg/mod.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `76.0.0` / `26M7600`
- **变更摘要**：
  - **无线与蓝牙实机硬化（`wifi_hw.rs`、`bt.rs`）**：实现 802.11 Beacon/WPA3-SAE/Wi-Fi 6 扫描、PBKDF2+Encrypt-then-MAC 零明文加密 Wi-Fi 配置持久化（`WMOS-WIFI1:`）与防降级自动重连、`iwlwifi` TLV/`rtw88` DMA 固件校验；蓝牙补齐 HCI Inquiry/EIR、SSP 6 位数字比对配对码、设备绑定与自动重连及 A2DP SBC 码流协商（新增 `wifi_bt_v76_selftest()`）。
  - **多屏 HiDPI、精密多指触控板与笔记本电源（`edid.rs`、`i2c_hid.rs`、`acpi_ec.rs`、`compositor_v2.rs`）**：实现 4 屏扩展/镜像拓扑与每屏独立 1×/1.5×/2× Retina HiDPI 缩放及热插拔晋升、I2C-HID Q8 双指惯性滚动/防误触/捏合/三指四指手势、ACPI EC 电池续航估算/合盖 S3-S0ix 休眠唤醒令牌与感知二次方 PWM 背光曲线（新增 `hw_display_power_v76_selftest()`）。
  - **USB 热插拔挂载、UVC 拍照与多声卡路由（`xhci.rs`、`uvc_cam.rs`、`coreaudio.rs`）**：实现 xHCI PSC 热插拔探测 FAT32/exFAT/ext4 自动挂载 `/Volumes/<Label>` 与 SCSI `0x1B` 安全弹出、UVC 双缓冲 YUY2→XRGB 采集与 Photo Booth BMP24 拍照、CoreAudio 5 端点平滑热切换与 16/48 kHz 麦克风录音环（新增 `usb_media_hw_v76_selftest()`）。
  - **Web Engine v7、7 域 E2EE 云同步与签名依赖商店（`web_engine.rs`、`browser.rs`、`cloud.rs`、`pkg/mod.rs`、`main.rs`、`verify-qemu.sh`）**：升级 CSS Grid、DOM 冒泡点击、跨源 `localStorage` 与重度 SPA 自动检测一键移交 Linux Chrome MicroVM；实现 7 域 `WMOS-SYNC2:` 端到端加密增量同步；实现 Ed25519 仓库索引验签、拓扑依赖解析（含环检测）与原子升级回滚；新增 `web_cloud_store_v76_selftest()` 与 `h25_v76` 聚合自检纳入双架构 CI。
- **验证结果**：
  - 本地门禁：`X64_RC=0 X64_WARN=0`、`ARM64_CORE_RC=0 ARM64_W3_ALL_RC=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`、`SH_CR_TOTAL=0`、`wmos_redteam_audit.py` **OVERALL VERDICT: PASS**（234 Rust 文件 / 344,977 行、`f32/f64=0`、`15/15 PASS`）。
  - 8 阶段双架构 CI：[Run #51794549863](https://github.com/wmsir/wmos/actions/runs/51794549863)（`40cd7c5`，耗时 `19m04s`，**`success`**，零回归）：`[wmos] h25_v76 selftest ok wifi_bt=ok display_power=ok usb_media=ok web_cloud_store=ok`、`[wmos-arm64] boot ok (v76.0.0)`、`parity_v75 selftest ok`、`lockstats acq=8794 cont=0 viol=0`、`10/10 CERTIFIED`、`Ring-3 ELF exit=0 Count = 64`、`net_nat ok`。
  - 五屏 Apple 视觉终审：macOS `10/10` / iPadOS `10/10` / iOS `10/10` / Kiosk `10/10` / ARM64 `10/10`（**5/5 PASS，`VERDICT: SHIP`**）。

---

## [v75.0.0] - 2026-12-25 (Wave 2 Native ARM64 Full Feature & CJK Parity: 689-Glyph AA CJK Atlas + Pinyin/Xiaohe IME + Touch VKB, 10-App Apple Liquid Glass Suite, Multi-Touch Gestures/CC/Spotlight, ARM64 IPv4/DNS/HTTP + 48 kHz PCM Audio & Retina HiDPI/DVFS Power)

- **变更类型**：`feat` / `arm64` / `gfx` / `ime` / `net` / `audio` / `ci` / `docs`
- **改动文件**：
  - `A1-ARM64-CJK-Font-IME-VKB`：新增 `kernel-aarch64/src/cjk_ime.rs`
  - `A2-ARM64-Apps-10-Suite`：`kernel-aarch64/src/apps_ui.rs`
  - `A3-ARM64-Gestures-CC-Spotlight`：新增 `kernel-aarch64/src/shell_ux.rs`
  - `A4-ARM64-Net-Browser-Audio`：新增 `kernel-aarch64/src/net_audio.rs`
  - `A5-ARM64-HiDPI-Power-Main`：`kernel-aarch64/src/{gpu,soc,ui,main}.rs`
  - 集成、校验与文档：`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `75.0.0` / `26M7500`
- **变更摘要**：
  - **ARM64 抗锯齿中文字库、双语切换、拼音/双拼 IME 与触控软键盘（`cjk_ime.rs`、`ui.rs`）**：内置 689 枚 12×12 真实宋体抗锯齿字形（`.rodata` 18.8 KiB）、无锁 `ArmLocale::{En, Zh}`、接入 `wmos_core::pinyin_ime` 的 146 词组 + 249 音节 + 小鹤双拼 + 用户词频学习引擎及 5 布局液态玻璃触控软键盘，并与 `ui.rs` 256 级 AA 比例字库混排无缝衔接。
  - **ARM64 10 款完整苹果液态玻璃应用（`apps_ui.rs`）**：在桌面/平板/手机三形态全面落地计算器（`i128` 定点+历史纸带）、日历与 4 城世界时钟、VFS Markdown 备忘录、6 栏系统设置、Safari 浏览器与 16 频段频谱音乐播放器（新增 `apps_v75_selftest()`）。
  - **多点触控手势与控制中心/Spotlight/通知中心/应用切换器（`shell_ux.rs`）**：纯整数实现 9 类触控手势识别、液态玻璃控制中心（Wi-Fi/蓝牙/夜览/专注/亮度音量/壁纸主题速切）、Spotlight 递归纯整数计算器与模糊搜索、通知中心及卡片式应用切换器。
  - **ARM64 网络协议栈与 48 kHz 纯整数音频引擎（`net_audio.rs`）**：基于 `wmos_core::net_proto` + `virtio_net.rs` 零 `unsafe` 实现 ARP/IPv4/ICMP/UDP/DNS/TCP/HTTP 1.1、`ping_ipv4` 与 `http_fetch`，配套 4 声纯整数 48 kHz PCM 提示音、4 通道混音器与 16 频段频谱分析。
  - **DTB 动态分辨率、Retina HiDPI 缩放、功耗/DVFS 遥测与集成校验（`gpu.rs`、`soc.rs`、`ui.rs`、`main.rs`、`verify-qemu.sh`）**：新增 4 档显示模式与 1×/1.5×/2× 纯整数 HiDPI 缩放、`lowpower`/`balanced`/`performance` DVFS 功耗档位、顶栏电池胶囊及 14 项 ARM64 交互命令，新增 `[wmos-arm64] parity_v75 selftest ok cjk_ime=ok apps10=ok gestures_ux=ok net_audio=ok hidpi_power=ok` 纳入双架构 CI。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`wmos-core` + `kernel-aarch64` 14 模块联编 `-D warnings`：**`ARM64_CORE_RC=0 ARM64_W2_ALL_RC=0`**；`SH_CR_TOTAL=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`234` 个 Rust 文件 / `337,169` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51789795400](https://github.com/wmsir/wmos/actions/runs/51789795400)，`28ab95e`）：**`success`**（`20m56s`）！一次通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v75.0.0`（`29 KiB`，`versionCode=7500`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 29 MiB`、`dist/wmos-aarch64.bin = 1.1 MiB`、`Ring-3 exit=0 Count = 64`）；全线通过 `[wmos-arm64] boot ok (v75.0.0)`、`[wmos-arm64] parity_v75 selftest ok cjk_ime=ok apps10=ok gestures_ux=ok net_audio=ok hidpi_power=ok`、`glass_v73 ok`、`shell_compat_v72 ok`、`mmulive ok`、`el0live ok`、`[wmos] h24_v74 selftest ok`、`lockstats acq=22731 cont=0 rw_r=4 rw_w=1 viol=0`、`hotstorage ok snaps=1 dedup_pct=37` 与 Stage `[6e/6]` `net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok`（`exits=579024 frame_seq=57`）。
  - 5 屏 + ARM64 顶栏 3× 放大高分辨率视觉审查（`boot-preview-v75.png` `9.8/10` / `ipados-preview-v75.png` `9.8/10` / `ios-preview-v75.png` `9.8/10` / `kiosk-preview-v75.png` `9.9/10` / `arm64-preview-v75.png` `9.8/10`；实测验证 ARM64 新增电池 `100%` 胶囊与 `Cortex-A72`/`MMU ON`/时钟净距清晰零遮挡、`640x480 · v75.0` 与 `WMOS 75` 精准无残留）：**`VERDICT: SHIP`**（`5/5 PASS`）。

---

## [v74.0.0] - 2026-12-25 (Wave 1 Apple Basic Feature Parity: Sequoia 7-Zone Window Tiling & DND, 20-Slot Rich Clipboard, Mail/Contacts/Weather/Maps, Photos/PDF Preview/Voice Memos/Disk/Archive/Time Machine, 32-Color Emoji & Pinyin IME Pro, Print-to-PDF & AirDrop)

- **变更类型**：`feat` / `gfx` / `ui` / `ux` / `apps` / `ime` / `ci` / `docs`
- **改动文件**：
  - `S1-WindowTiling-DND-Clipboard-UX`：`kernel/src/gfx/{clipboard,ui,desktop}.rs`
  - `S2-Mail-Contacts-Weather-Maps`：新增 `kernel/src/gfx/apple_suite.rs`
  - `S3-Photos-PDF-VoiceMemos-Utils`：新增 `kernel/src/gfx/apple_utils.rs`
  - `S4-Emoji-IMEPro-Print-AirDrop-Audio`：新增 `kernel/src/gfx/sys_overlays.rs`；修改 `kernel/src/gfx/{richtext,ime}.rs`
  - `S5-SuiteIcons-Finder-Settings-Chrome`：`kernel/src/gfx/{icons,apps,plugin}.rs`
  - 集成、校验与文档：`kernel/src/gfx/mod.rs`、`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `74.0.0` / `26M7400`
- **变更摘要**：
  - **窗口平铺、跨窗口拖放、20 槽富剪贴板与交互闭环（`clipboard.rs`、`ui.rs`、`desktop.rs`）**：扩展剪贴板支持图文/文件路径与 20 槽保固定历史及 `Ctrl+Shift+V` 浮窗；实现 Sequoia 7 区磁吸平铺 + 绿灯平铺弹层 + 多窗口标签合并条；打通 `DragDropManager` 跨窗口文件拖放（访达/桌面直拖文本编辑器/画板/终端/邮件附件/废纸篓）；接入 `Cmd+Shift+5` BMP24 截图与 RLE 录屏缩略图闭环、4 角可配置热角、动态应用菜单栏、全局 `Undo`/`Redo` 及多用户锁屏头像切换（新增 `desktop_ux_v74_selftest()`）。
  - **苹果四大日常应用套件（`apple_suite.rs`）**：新增原生交互式 **邮件（Mail）**（RFC 5322 + `.mbox`）、**通讯录（Contacts）**（vCard 3.0 导出导入）、**天气（Weather）**（同步 `drivers::location` 与 7 日温差条）与 **地图（Maps）**（纯整数矢量瓦片 + POI 搜索 + A→B 路径导航，新增 `apple_suite_v74_selftest()`）。
  - **苹果六大媒体与系统实用工具（`apple_utils.rs`）**：新增 **照片库（Photos）**（`72×54` 缩略图缓存 + Lightbox）、**预览/PDF 阅读器（Preview）**（真 PDF 1.4 渲染、全文检索、批注签名与导出）、**语音备忘录（Voice Memos）**（16 kHz WAV 录音/波形/裁剪）、**磁盘工具 GUI**（`fsck` 急救）、**归档工具**（真 `.tar`/`.gz`/`.zip` 解压与打包）与 **时间机器 GUI**（SHA-256 快照时间轴还原，新增 `apple_utils_v74_selftest()`）。
  - **32 枚彩色 Emoji、拼音输入法 Pro 与系统级浮层（`richtext.rs`、`ime.rs`、`sys_overlays.rs`）**：扩展 32 枚 16×16 纯整数彩色 Emoji 图集与选择器；拼音输入法升级 240+ 多音节词组、持久化自学习用户词库、小鹤双拼与智能中英文标点配对；新增打印/另存 PDF 1.4 对话框、局域网 AirDrop 雷达互传、分应用混音器/多输出设备切换与纯整数 PCM 提示音合成及截屏 HUD（新增 `sys_overlays_v74_selftest()`）。
  - **12 枚套件 SDF 图标与访达/设置全串联（`icons.rs`、`apps.rs`、`plugin.rs`、`main.rs`、`verify-qemu.sh`）**：实现 12 枚新应用/浮层 SDF 苹果图标，打通访达双击 `.pdf`/归档与右键 `AirDrop`/`Print`、设置中心热角/混音/磁盘工具/时间机器/多账户面板及动态菜单栏；新增 `apps_integration_v74_selftest()` 与 `h24_v74` 聚合自检纳入双架构 CI。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`wmos-core` 8/8 单元测试通过；`kernel-aarch64` UI/图标/字体 `-D warnings` 0 告警；`SH_CR_TOTAL=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`231` 个 Rust 文件 / `324,223` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51782406099](https://github.com/wmsir/wmos/actions/runs/51782406099)，`136486f`）：**`success`**（`22m47s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v74.0.0`（`29 KiB`，`versionCode=7400`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 29 MiB`、`dist/wmos-aarch64.bin = 801 KiB`、`Ring-3 exit=0 Count = 64`）；全线通过 `[wmos] desktop_ux_v74 selftest ok tiling=ok dnd=ok clip_hist=ok capture_hud=ok hot_corners=ok`、`[wmos] apple_suite_v74 selftest ok mail=ok contacts=ok weather=ok maps=ok`、`[wmos] apple_utils_v74 selftest ok photos=ok pdf_preview=ok voice_memos=ok disk_archive_tm=ok`、`[wmos] sys_overlays_v74 selftest ok emoji32=ok ime_phrase=ok print_pdf=ok airdrop=ok audio_mixer=ok`、`[wmos] apps_integration_v74 selftest ok finder_archive_pdf=ok settings_tabs=ok suite_icons=ok`、`[wmos] h24_v74 selftest ok desktop_ux=ok apple_suite=ok apple_utils=ok sys_overlays=ok apps_integ=ok`、`heap ok size=76916 KiB`、`lockstats acq=20654 cont=0 rw_r=4 rw_w=1 viol=0`、`hotstorage ok snaps=1 dedup_pct=37 selftest=true` 与 `[wmos] kiosk rendered`；Stage `[6e/6]` 实时输出 `net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok` 与 `microvm session state=running exits=460857 frame_seq=60 ram=512MiB nat_tx=13 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 一次通过 `[wmos-arm64] boot ok (v74.0.0)`、`glass_v73 ok`、`shell_compat_v72 ok`、`mmulive ok` 与 `el0live ok`。
  - 5 屏 `v73` vs `v74` 高分辨率视觉审查（`boot-preview-v74.png` / `ipados-preview-v74.png` / `ios-preview-v74.png` / `kiosk-preview-v74.png` / `arm64-preview-v74.png`，全线 **`9.8/10`**，零 `v73` 残留、零默认弹层干扰、零回归）：**`VERDICT: SHIP`**（`5/5 PASS`）。

---

## [v73.0.0] - 2026-12-25 (Apple Release-Grade UI Icons, Studio Wallpapers & Interactive UX Perfection across x86_64 & ARM64)

- **变更类型**：`feat` / `gfx` / `ui` / `ux` / `arm64` / `ci` / `docs`
- **改动文件**：
  - 壁纸母版资产：更新 `kernel/assets/{sequoia_4k.jpg,ios18_silk.jpg,arm64_sequoia_640x480.jpg}`，新增 `kernel/assets/arm64_silk_640x480.jpg`
  - `V1-FB-Icons-Apple-Perfection`：`kernel/src/gfx/{fb,icons}.rs`
  - `V2-Wallpaper-Kiosk-Player-Polish`：`kernel/src/gfx/{wallpaper,kiosk,player}.rs`
  - `V3-Plugin-UI-Dock-Chrome`：`kernel/src/gfx/{plugin,ui}.rs`
  - `V4-Desktop-Spotlight-CC-Interactive`：`kernel/src/gfx/desktop.rs`
  - `V5-Settings-Gallery-Apps-Polish`：`kernel/src/gfx/apps.rs`
  - `V6-ARM64-Apple-Silicon-Polish`：新增 `kernel-aarch64/src/font_aa.rs`；修改 `kernel-aarch64/src/{icons,ui,apps_ui,main}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `73.0.0` / `26M7300`
- **变更摘要**：
  - **Apple 发布级壁纸母版与保护性暗角（`kernel/assets/*.jpg`、`wallpaper.rs`、`kiosk.rs`、`player.rs`）**：全面重制 4 幅无星空噪点、光影均衡的 Baseline `SOF0` `4:4:4` Studio 壁纸（Sequoia 暮光红杉雪山 `3840×2160` + iOS 18 液态玻璃流光丝绸 `1920×1200` + ARM64 双壁纸 `640×480`），iOS 竖屏启动默认启用 `silk`；新增 `draw_protective_scrim()`、`draw_album_art_thumb()`、Bayer 抖动 Sequoia Mesh Aurora 渐变与 `"4K"` 徽标缩略图；Kiosk 消除底图透污与杂色边框并精炼标语；影音播放器消除重复红心、合并四态分段控件并修正省略号与 3px 进度条（新增 `wallpaper_kiosk_v73_selftest()`）。
  - **48 槽预乘图标精灵缓存与全套图标 4× 精修（`fb.rs`、`icons.rs`）**：`fill_gradient_rows` 启用 4×4 Bayer 抖动、实现 3 层柔和焦点光环 `draw_focus_ring_aa`；新增 48 槽无嵌套锁预乘 Alpha 图标缓存；逐一精修 `Calendar`/`Calculator`/`Terminal`/`Finder`/`Home`/`iOS Files`/`Settings`/`App Store`/`Chrome`/`Messages`/`Music`/`Notes`/`Paint` 及全部套件图标；桌面快捷方式角标缩窄为 `10×10` 磨砂圆角徽标；新增扩展名感知文件类型 SDF 图标（并接入 Finder 列表/网格）及 5 项 SF 微图标（新增 `icons_v73_selftest()`）。
  - **连续抛物线 Dock 放大/按压/弹跳与多形态壳层精修（`plugin.rs`、`ui.rs`）**：macOS Dock 升级为像素级连续抛物线放大波、动态胶囊宽扩张、按压微缩、6 帧启动弹跳、统一纯净 4px 磨砂白运行圆点与对称分隔线；顶栏升级半粗体活跃应用名、柔化底边线与可点击 Wi-Fi/专注/夜览托盘；iPadOS `work_area` 顶边距升至 `IPADOS_STATUS_H + 38` 彻底分离接力胶囊与分屏 `•••` 手柄并柔化 `分屏` 磨砂胶囊；iOS 18 灵动岛加精细外高光环且音乐小组件显示真实专辑封面；活跃/非活跃窗口强化 3 层投影与交通灯球面高光（新增 `plugin_dock_v73_selftest()`）。
  - **交互体验全维度升级（`desktop.rs`、`apps.rs`）**：桌面新增橡皮筋多选框、图标悬停胶囊、拖拽虚影/废纸篓高亮、11px 完整无裁切 TrueType 阴影标签与桌面右键 `New Folder`/`Clean Up Icons`/`About This WMOS`；Spotlight 升级 `520×286` 双栏液态玻璃布局（含纯整数实时计算器、模糊排序、微图标与右侧 Quick-Look 预览）；控制中心新增真屏幕暖光 Night Shift、真实静音弹窗的 Focus/DND、6 色块内联壁纸切换条并全面升级 TrueType；苹果菜单新增居中 `340×310` 液态玻璃「关于本机」弹窗；`draw_toast_overlay_ex` 统一将 Continuity ` -> ` 自动渲染为 Unicode `→` 并配居中 AA `×`；设置显示页升级 Hero 预览 + `48px` 高清壁纸画廊及焦点光环微交互（新增 `desktop_ux_v73_selftest()`、`apps_v73_selftest()`）。
  - **原生 ARM64 视觉与交互全面对标（`kernel-aarch64/src/{font_aa,icons,ui,apps_ui,main}.rs`）**：新增零分配纯整数 256 级抗锯齿无衬线比例字库 `font_aa.rs`（Regular + Bold `14px`）彻底消除 8×8 像素字锯齿；落地三预设多壁纸、三套曲角高光液态玻璃主题、纯整数矢量时钟数字、1.5px SDF AA 全套图标精修、修复文本编辑器/访达圆角溢色，以及实时命令日志、`ui`/`wallpaper`/`theme`/`edit append` 命令与串口退格/方向键历史回溯（新增 `[wmos-arm64] glass_v73 selftest ok`）。
  - **集成自检、Best-Fit 堆抗碎片升级与 CI 覆盖（`main.rs`、`mem/heap.rs`、`verify-qemu.sh`）**：内核堆升级为 best-fit 地址有序合并分配器并将堆配额提至可用 PMM 45%（上限 `128 MiB`），彻底杜绝图标/玻璃缓存与 `wmos_ffdec.elf` 并发大块分配碎片 OOM；新增 `h23_v73` 聚合自检与 ARM64 `glass_v73`，全线纳入 UEFI Boot #1、冷重启 Boot #2、Stage `[6e/6]` 与 ARM64 校验。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`kernel-aarch64` UI/图标/字体模块 `-D warnings` 零告警；`SH_CR_TOTAL=0`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`227` 个 Rust 文件 / `303,520` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51757658176](https://github.com/wmsir/wmos/actions/runs/51757658176)，`fc51c50`）：**`success`**（`18m19s`）！一次通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v73.0.0`（`29 KiB`，`versionCode=7300`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 26 MiB`、`dist/wmos-aarch64.bin = 801 KiB`、`Ring-3 exit=0 Count = 64`）；全线通过 `[wmos] icons_v73 selftest ok cache=ok sf_micro=ok file_types=ok focus_ring=ok`、`[wmos] wallpaper_kiosk_v73 selftest ok scrim=ok album_art=ok kiosk_clean=ok player_ui=ok`、`[wmos] plugin_dock_v73 selftest ok dock_mag=ok feedback=ok ios_chrome=ok win_depth=ok`、`[wmos] desktop_ux_v73 selftest ok spotlight_math=ok night_dnd=ok marquee=ok about_modal=ok`、`[wmos] apps_v73 selftest ok gallery=ok display_toggles=ok focus_ux=ok`、`[wmos] h23_v73 selftest ok icons=ok wallpaper_kiosk=ok plugin_dock=ok desktop_ux=ok apps=ok`、`heap ok size=79440 KiB`、`lockstats acq=9232 cont=0 rw_r=4 rw_w=1 viol=0`、`hotstorage ok snaps=1 dedup_pct=37 selftest=true` 与 `[wmos] kiosk rendered`；Stage `[6e/6]` 实时输出 `net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok` 与 `microvm session state=running exits=812086 frame_seq=60 ram=512MiB nat_tx=13 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 一次通过 `[wmos-arm64] boot ok (v73.0.0)`、`[wmos-arm64] glass_v73 selftest ok wallpaper=ok glass_themes=ok icons_aa=ok clip=ok`、`[wmos-arm64] shell_compat_v72 selftest ok parser=ok linux_cmds=ok macos_cmds=ok`、`mmulive ok` 与 `el0live ok`。
  - 3 轮 5 屏 `v72` vs `v73` 高分辨率及 3×–4× 放大像素级 Apple 视觉复审（`boot-preview-v73.png` `9.8/10` / `ipados-preview-v73.png` `9.8/10` / `ios-preview-v73.png` `9.8/10` / `kiosk-preview-v73.png` `9.8/10` / `arm64-preview-v73.png` `9.7/10`；逐一闭环修复桌面 `系统性能跑分` 裁切、接力 Unicode `→`、iPadOS 分屏手柄隔离与 `Color::blend` 柔和暗磨砂胶囊、Music Dock 纯净圆点及 ARM64 256 级 AA 比例字库 `font_aa.rs`）：**`VERDICT: SHIP`**（`5/5 PASS`，零缺陷、零回归）。

---

## [v72.0.0] - 2026-12-25 (Full macOS & Linux Command Line Compatibility Suite: POSIX/Bash/Zsh Parser + Emacs Readline, 53 Text/Hash/Archive Tools, 30 FS/Symlink/xattr Tools, Linux Systemd/iproute2/Pkg & macOS Sequoia CLI across x86_64 & ARM64)

- **变更类型**：`feat` / `shell` / `posix` / `linux` / `macos` / `arm64` / `ci` / `docs`
- **改动文件**：
  - `T1-Shell-Parser-Readline`：新增 `kernel/src/shell_compat/{mod,parser}.rs`；修改 `kernel/src/shell.rs`
  - `T2-POSIX-Text-Hash-Archive`：新增 `kernel/src/shell_compat/text_utils.rs`
  - `T3-POSIX-FS-Tools`：新增 `kernel/src/shell_compat/fs_utils.rs`
  - `T4-Linux-Sys-Net-Pkg`：新增 `kernel/src/shell_compat/linux_sys.rs`
  - `T5-macOS-Sequoia-CLI`：新增 `kernel/src/shell_compat/macos_cli.rs`
  - `T6-ARM64-Mac-Linux-Shell`：新增 `kernel-aarch64/src/shell_compat.rs`；修改 `kernel-aarch64/src/{vfs,main}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `72.0.0` / `26M7200`
- **变更摘要**：
  - **POSIX / Bash / Zsh 语法引擎与 Emacs Readline（`shell_compat/{mod,parser}.rs`、`shell.rs`）**：完整实现单双引号、转义、花括号展开、`~`、参数展开（`$VAR`/`${VAR:-def}`/`${VAR:+alt}`/`${#VAR}`/`$?`/`$$`/`$0..$9`/`$@`）、纯整数 `$((expr))` 算术求值、`$(cmd)`/反引号替换、VFS 通配符展开、`;`/`&&`/`||`/`|`/`!`、`>`/`>>`/`2>`/`2>&1`/`&>`/`<`/`<<<` 重定向、`if`/`for`/`while`/`until`/`case` 控制流、`test`/`[`/`[[`、`source`/`.`/`sh`/`bash`/`zsh` 脚本子 Shell、`pushd`/`popd`/`dirs`/`cd -`/`type`/`whereis`/`printenv`/`set`/`umask`/`ulimit` 与 `!` 历史展开；终端交互补齐 Emacs Readline（`Ctrl+K/U/W/Y/R/B/F/P/N/D/T` 含 `Ctrl+R` 反向搜索）与 353 条命令+全路径多词 Tab 补全（新增 `parser_v72_selftest()`）。
  - **53 项 POSIX 文本、哈希、纯整数数学、JSON 与真实归档工具（`shell_compat/text_utils.rs`）**：实现纯整数正则引擎 `grep`/`egrep`/`fgrep`、`sed`（含 `-i` 与回溯引用）、`awk`（关联数组与 `BEGIN`/`END`）、LCS `diff -u`、`cut`/`tr`/`sort`/`uniq`/`cmp`/`comm`/`paste`/`tee`/`xargs`、`echo`/`printf`/`cat`（保留 `[wmos] fs cat <norm> ok`）/`head`/`tail`/`wc`/`tac`/`rev`/`nl`/`fold`/`column`/`yes`/`seq`/`shuf`/`strings`/`hexdump`/`xxd`/`od`、`base64`（`-d`/`-D`）、RFC 1321 `md5sum`/`md5`、`sha1sum`/`sha256sum`/`sha512sum`/`shasum`/`cksum`、`expr`/`i128` 定点 `bc`/`factor`、零浮点 `jq`、USTAR `tar`、含动态哈夫曼完整 Inflate 的 RFC 1952 `gzip`/`gunzip`/`zcat`、PKZIP `zip`/`unzip` 与 `dd`（新增 `text_utils_v72_selftest()`）。
  - **30 项 POSIX / GNU / BSD / macOS 文件系统与路径工具（`shell_compat/fs_utils.rs`）**：新增持久化符号链接表（`ln -s`/`readlink -f`/`resolve_symlink_path`）、`xattr` 与 `chflags`（`hidden`/`uchg` 防删除），实现完整参数 `ls`/`ll`/`la`/`dir`、`find`、`du`、`df`、GNU `-c` & macOS `-f` `stat`、多格式魔数探测 `file`、`basename`/`dirname`/`realpath`/`mktemp`/`tree`/`cp -r`/`mv`/`rm -rf`/`mkdir -p`/`rmdir -p`/`touch`/符号+八进制 `chmod`/POSIX+3参 `chown`/`mount`/`umount`/`sync`/`ditto`（新增 `fs_utils_v72_selftest()`）。
  - **Linux 系统、Systemd 监督器、网络与多发行版包管理（`shell_compat/linux_sys.rs`）**：建立全局 `ServiceSupervisor` 单例驱动 9 项 WMOS 守护进程（与 macOS `launchctl` 共享），实现 `systemctl`/`service`/`journalctl`、`uname`/`nproc`/`arch`/`getconf`/`dmesg`/`lsb_release`/`hostnamectl`/`timedatectl`/`date +FORMAT`/`cal`/`sleep`/`time`/`timeout`/`watch`/`free`/`vmstat`/`lsblk`/`blkid`/`fdisk`/`lsmod`/`sysctl`、`id`/`who`/`w`/`users`/`groups`/`logname`/`ps`/`pgrep`/`pkill`/`killall`/`kill -l`/`top`/`htop`、`ip`/`ss`/`netstat`/`route`/`arp`/`dig`/`host`/`traceroute`/`wget`/`nc`/`nmcli`/`iwconfig` 及 `pacman`/`dnf`/`yum`/`apk`（新增 `linux_sys_v72_selftest()`）。
  - **macOS Sequoia / Darwin 完整 CLI（`shell_compat/macos_cli.rs`）**：实时接入内核状态实现 `sw_vers`、`system_profiler`（8 项 `SP*DataType`）、`ioreg`、`vm_stat`、`lsof`、`launchctl`、持久化 plist `defaults`（保留 `theme`/`ui`/`wallpaper`）、`diskutil`、`scutil`、`networksetup`、`dscacheutil`、`pmset`、`mdfind`（保留 `[wmos] mdfind ok`）、`mdls`、`tmutil`、`say`（`tts`+`audio`）、`softwareupdate`、`csrutil`、`spctl`、`plutil`、`xcode-select`、`caffeinate`、`screencapture`、`pbcopy`/`pbpaste` 与无损扩展 `open`/`osascript`/`brew`/`hdiutil`（新增 `macos_cli_v72_selftest()`）。
  - **原生 ARM64 Mac + Linux POSIX 命令行统一（`kernel-aarch64/src/{vfs,shell_compat,main}.rs`）**：扩展 ARM64 VFS 完整递归复制/重命名/统计/路径解析，新增 5,011 行 `shell_compat.rs` 实现 AST 解析器与 60+ 真实 Linux+macOS 命令，零回归保留全部 38 项 `[wmos-arm64]` 标记并新增 `[wmos-arm64] shell_compat_v72 selftest ok parser=ok linux_cmds=ok macos_cmds=ok`。
  - **集成自检、内核栈扩容与 CI 覆盖（`main.rs`、`verify-qemu.sh`）**：新增 Limine `STACK_SIZE_REQUEST`（`256 KiB` 内核栈保障嵌套 POSIX 脚本与 `hotstorage` 零栈溢出）及无嵌套锁初始化的 `DEFAULTS_STORE`（保持 `lockstats viol=0`），加固 `verify-qemu.sh` `focus_terminal()` 防 QEMU TCG 重绘延迟导致的重复 `Alt+Tab` 失焦竞态，新增 `h22_v72` 聚合自检与 ARM64 `shell_compat_v72`，全线纳入 UEFI Boot #1、冷重启 Boot #2、Stage `[6e/6]` 与 ARM64 校验。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`226` 个 Rust 文件 / `293,568` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51723785611](https://github.com/wmsir/wmos/actions/runs/51723785611) Attempt 2）：**`success`**（`18m24s`）！一次通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v72.0.0`（`versionCode=7200`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 26.57 MiB`、`dist/wmos-aarch64.bin = 0.67 MiB`、`Ring-3 exit=0 Count = 64`）；全线通过 `[wmos] parser_v72 selftest ok chains=ok redir=ok expand=ok control=ok script=ok`、`[wmos] text_utils_v72 selftest ok sed_awk=ok grep_diff=ok hash_b64=ok jq_tar=ok`、`[wmos] fs_utils_v72 selftest ok ls_find=ok du_stat_file=ok ln_xattr=ok chmod_cp=ok`、`[wmos] linux_sys_v72 selftest ok sys_date_cal=ok proc_systemd=ok net_ip_ss=ok pkg_cli=ok`、`[wmos] macos_cli_v72 selftest ok profiler_sw=ok disk_net_pm=ok defaults_plist=ok vm_lsof_tm=ok`、`[wmos] h22_v72 selftest ok parser=ok text_utils=ok fs_utils=ok linux_sys=ok macos_cli=ok`、`lockstats acq=855 cont=0 rw_r=4 rw_w=1 viol=0`、`hotstorage ok snaps=1 dedup_pct=37 selftest=true` 与 `[wmos] kiosk rendered`；Stage `[6e/6]` 实时输出 `net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok` 与 `microvm session state=running exits=816030 frame_seq=58 ram=512MiB nat_tx=12 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 一次通过 `[wmos-arm64] boot ok (v72.0.0)`、`[wmos-arm64] shell_compat_v72 selftest ok parser=ok linux_cmds=ok macos_cmds=ok`、`[wmos-arm64] icons_v71 selftest ok squircle=ok dock6=ok micro=ok`、`mmulive ok` 与 `el0live ok`。
  - 5 屏 `v71` vs `v72` 高分辨率并排视觉审查（`boot-preview-v72.png` / `ipados-preview-v72.png` / `ios-preview-v72.png` / `kiosk-preview-v72.png` / `arm64-preview-v72.png`；实测验证 Kiosk 升级至 `v72.0.0`、ARM64 升级至 `640x480 · v72.0`、零 `v71` 残留、全套 Apple SDF 图标与液态玻璃布局零回归）：**`VERDICT: SHIP`**（`5/5 PASS`）。

---

## [v71.0.0] - 2026-12-25 (Apple-Level UI Icon & Micro-Glyph Craft: Pure-Integer Analytical SDF Engine, All 13 App / Desktop / Package / System Icons Overhaul & Unified Zero-Alloc ARM64 Icon Engine)

- **变更类型**：`feat` / `gfx` / `ui` / `arm64` / `ci` / `docs`
- **改动文件**：
  - `W1-FB-Apple-SDF-Primitives`：`kernel/src/gfx/fb.rs`
  - `W2-ARM64-Apple-Icons-Unified`：新增 `kernel-aarch64/src/icons.rs`；修改 `kernel-aarch64/src/{ui,apps_ui,main}.rs`
  - `W3-Icons-Apple-Masterpiece`：`kernel/src/gfx/icons.rs`
  - `W4-Plugin-Desktop-Chrome-Icons`：`kernel/src/gfx/{plugin,desktop}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `71.0.0` / `26M7100`
- **变更摘要**：
  - **纯整数解析 SDF 图形原语引擎（`fb.rs`）**：新增 `isqrt_u64` 并将全系统 `draw_line_aa` 升级至 256 级解析 SDF；新增 11 项零浮点 SDF 原语（`draw_capsule_seg_aa`/`grad`、`draw_arc_aa`、`fill_ellipse_aa`、`draw_circle_shaded_aa`、`fill_triangle_aa`/`rounded`、`fill_quad_aa`、`draw_quad_bezier_aa`、`draw_squircle_shadow_aa` 与 3 层光照 `fill_squircle_apple_base`），新增 `fb_sdf_v71_selftest()`。
  - **全套 `x86_64` 应用/桌面/套件/微图标苹果级重绘（`icons.rs`）**：基于 3 层光照超椭圆底座全面重绘 13 款应用图标——包括 Hermite S 型鼻梁访达、露纸苹果蓝 iOS 文件、拉丝铝边框终端、单遍发光 ECG 活动监视器、立体多段铅笔文本编辑器、4×4 立体球形键帽计算器、肾形调色盘+立体画笔画板、交叠投影 `'A'` 应用商店、12 齿机加工 3 辐齿轮设置、3 层半透琥珀屋顶家庭、3D 蓝球浏览器、翠绿对话气泡信息（替代旧像素企鹅）、珊瑚红粉倾斜双音符音乐（替代细圈三角）与加大加粗日历（`<30px` 零位图回退）；桌面升级 3D 透视 Macintosh HD、8 瓣叠底苹果照片花朵与满/空拟物金属网废纸篓；14 项系统微图标升级为 14×16 抗锯齿苹果徽标、3 弧圆端 Wi-Fi 与光学居中播放三角（新增 `icons_v71_selftest()`）。
  - **全壳层与桌面图标接入（`plugin.rs`、`desktop.rs`）**：将 macOS/iPadOS/iOS 顶栏与小组件微图标全面委托至 `icons::*_aa` 并光学居中菜单栏苹果徽标；桌面废纸篓彻底移除违和红点改用满/空拟物态、快捷方式升级曲线箭头、图标加接地投影、iOS 切换器关闭升级 AA `×`、控制中心瓦片与滑块升级 SDF 矢量微图标（新增 `chrome_icons_v71_selftest()`）。
  - **原生 ARM64 统一零堆分配苹果图标引擎（`kernel-aarch64/src/{icons,ui,apps_ui,main}.rs`）**：新建 `icons.rs` 统一 9 款参数化应用图标（24 刻度 Safari 指南针、S 型鼻梁访达、12 齿设置齿轮、8 瓣叠底照片等）与 5 项微图标，消除 `ui.rs`/`apps_ui.rs` 778 行重复实现，新增 `[wmos-arm64] icons_v71 selftest ok squircle=ok dock6=ok micro=ok`。
  - **集成自检与 CI 覆盖（`main.rs`、`verify-qemu.sh`）**：新增 `h21_v71` 聚合自检（`fb_sdf` + `icons` + `chrome_icons`）与 ARM64 `icons_v71`，全线纳入 UEFI Boot #1、冷重启 Boot #2、Stage `[6e/6]` 与 ARM64 校验。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`219` 个 Rust 文件 / `254,715` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51703764434](https://github.com/wmsir/wmos/actions/runs/51703764434)）：**`success`**（`17m16s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v71.0.0`（`versionCode=7100`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 24.67 MiB`、`dist/wmos-aarch64.bin = 0.42 MiB`、`Ring-3 exit=0 Count = 64`）；全线通过 `[wmos] fb_sdf_v71 selftest ok isqrt=ok capsule=ok arc_tri=ok squircle_apple=ok`、`[wmos] icons_v71 selftest ok apps13=ok desktop=ok micro=ok sizes=ok`、`[wmos] chrome_icons_v71 selftest ok micro_chrome=ok trash_state=ok switcher_x=ok`、`[wmos] h21_v71 selftest ok fb_sdf=ok icons=ok chrome_icons=ok` 与 `[wmos] kiosk rendered`；Stage `[6e/6]` 实时输出 `net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok` 与 `microvm session state=running exits=813867 frame_seq=59 ram=512MiB nat_tx=13 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 一次通过 `[wmos-arm64] boot ok (v71.0.0)`、`[wmos-arm64] icons_v71 selftest ok squircle=ok dock6=ok micro=ok`、`mmulive ok` 与 `el0live ok`。
  - 5 屏 `v70` vs `v71` 高分辨率 4× 放大逐图标像素复审（`boot-preview-v71.png` / `ipados-preview-v71.png` / `ios-preview-v71.png` / `kiosk-preview-v71.png` / `arm64-preview-v71.png`；迭代精修了 `Calculator` 48px LCD 亚像素椭圆 `0` 上下边距及 `Paint` 调色盘拇指孔/颜料珠/画笔数学净距）：全部 13 款应用图标、7 款桌面图标、系统微图标与 ARM64 6 枚 Dock 图标均达 **`9.5–10/10`**，最终 **`VERDICT: SHIP`**（`5/5 PASS`，零缺陷、零回归）。

---

## [v70.0.0] - 2026-12-25 (System Default Built-In Text Editor Pro: Multi-Tab, Drag/Double-Click/Shift Selection, Open Picker & Save As, 9-Lang Syntax Highlighting, POSIX `edit`/`nano`/`vi` Commands & Native ARM64 TextEditor)

- **变更类型**：`feat` / `gfx` / `drivers` / `shell` / `arm64` / `ci` / `docs`
- **改动文件**：
  - `T1-TextEditor-Pro-Core`：`kernel/src/gfx/apps.rs`
  - `T2-Desktop-Keyboard-Shell-Editor`：`kernel/src/drivers/keyboard.rs`、`kernel/src/shell.rs`、`kernel/src/gfx/{desktop,plugin}.rs`
  - `T3-ARM64-TextEditor`：`kernel-aarch64/src/{apps_ui,main}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `70.0.0` / `26M7000`
- **变更摘要**：
  - **默认文本编辑器 Pro 核心（`apps.rs` `NotepadApp`）**：新增多标签文档栏（`MAX_EDITOR_TABS = 6`、脏标记圆点、单标签关闭与 `+` 新建、`Ctrl+T`/`Ctrl+W`）；新增真局部文本选区（`sel_anchor`、鼠标拖拽选区、双击选词、`Shift+方向键/Home/End` 扩展选区，复制/剪切/粘贴/删改与 `B`/`` ` `` 格式按钮全兼容）；新增真正的文件选择器浮层（`Ctrl+O` / `[Open]` 浏览 RAMFS 与 `/disk/`）与内联 `SaveAs` 另存为路径输入条；新增 9 类语言纯整数语法高亮（`Plain`/`Markdown`/`Rust`/`C`/`JavaScript`/`Python`/`Config`/`Html`/`Shell`）、`Ctrl+G` 跳转行、`Wrap` 自动换行切换、`Ctrl+/` 注释切换、`Dup` 复制当前行与 3 档字号缩放（新增 `text_editor_v70_selftest()`）。
  - **全系统直达与桌面交互集成（`keyboard.rs`、`shell.rs`、`desktop.rs`、`plugin.rs`）**：`keyboard.rs` 补齐 PS/2 `0xE0` 与 USB HID 的 6 项 `KeyEvent::Shift*` 选区导航键；`shell.rs` 新增顶层命令 `edit`/`nano`/`vi`/`textedit`/`notepad`（支持文件直开与 `--selftest`）并将 19 类文本/代码/配置扩展名（含 `.ts`）优先路由至文本编辑器；`plugin.rs` 与 `desktop.rs` 统一标签为 `TextEdit` / `文本编辑器`，接入窗口 3 鼠标拖拽选区、多标签感知 `Ctrl+W` 与 `Ctrl+T/O/G` 快捷键（新增 `editor_v70_desktop_selftest()`）。
  - **原生 ARM64 零分配文本编辑器（`kernel-aarch64/src/{apps_ui,main}.rs`）**：新增 `ArmActiveApp::TextEditor` 与 `.bss` 静态 4 KiB 编辑器缓冲、Liquid Glass 编辑面板（行号槽+语法着色+状态栏）及 `edit`/`nano`/`editor`/`ui editor` 实时 VFS 读写命令，开机自检输出 `[wmos-arm64] editor_v70 selftest ok vfs_edit=ok render=ok`。
  - **集成自检与 CI 覆盖（`main.rs`、`verify-qemu.sh`）**：新增 `h20_v70` 聚合自检（`text_editor` + `desktop_editor`）与 ARM64 `editor_v70` 标记，全线纳入 UEFI Boot #1、冷重启 Boot #2、Stage `[6e/6]` 与 ARM64 校验。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`218` 个 Rust 文件 / `249,104` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51670570000](https://github.com/wmsir/wmos/actions/runs/51670570000)）：**`success`**（`19m15s`）！一次通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v70.0.0`（`versionCode=7000`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 24.72 MiB`、`dist/wmos-aarch64.bin = 0.41 MiB`、`Ring-3 exit=0 Count = 64`）；全线通过 `[wmos] text_editor_v70 selftest ok tabs=ok selection=ok syntax=ok save_open=ok goto=ok`、`[wmos] editor_v70_desktop selftest ok shift_keys=ok shell_edit=ok drag_sel=ok`、`[wmos] h20_v70 selftest ok text_editor=ok desktop_editor=ok` 与 `[wmos] kiosk rendered`；Stage `[6e/6]` 实时输出 `net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok` 与 `microvm session state=running exits=425076 frame_seq=59 ram=512MiB nat_tx=12 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 一次通过 `[wmos-arm64] boot ok (v70.0.0)`、`[wmos-arm64] editor_v70 selftest ok vfs_edit=ok render=ok`、`mmulive ok` 与 `el0live ok`。
  - 5 屏 `v69` vs `v70` 高分辨率并排视觉审查（`boot-preview-v70.png` / `ipados-preview-v70.png` / `ios-preview-v70.png` / `kiosk-preview-v70.png` / `arm64-preview-v70.png`；实测验证 iOS 首屏 `文本编辑器` 居中清晰零裁切与 ARM64 `640x480 · v70.0`）：**`VERDICT: SHIP`**（`5/5 PASS`，零缺陷、零回归）。

---

## [v69.0.0] - 2026-12-24 (Apple-Parity Default Built-In Apps Pro Suite: Calendar/Week/Day/Clock/Stopwatch/WorldClock/SmartReminders, Fixed-Point Sci/Prog Calculator, Apple Notes/Finder/Settings/AppStore/Home, Safari/Messages/Music/Photos Pro & Live Activity Monitor)

- **变更类型**：`feat` / `gfx` / `ui` / `arm64` / `ci` / `docs`
- **改动文件**：
  - `T1-Calendar-Clock-Reminders-Pro`：`kernel/src/gfx/calendar.rs`
  - `T2-Productivity-Apps-Suite`：`kernel/src/gfx/apps.rs`
  - `T3-Safari-Messages-Music-Photos-Pro`：`kernel/src/gfx/{browser,chat,player,image_editor}.rs`
  - `T4-ActivityMonitor-Desktop-ARM64`：`kernel/src/gfx/desktop.rs`、`kernel-aarch64/src/apps_ui.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `69.0.0` / `26M6900`
- **变更摘要**：
  - **日历、时钟与提醒事项 Pro（`calendar.rs`）**：扩展 `ReminderItem`（定时 `start_min`/`duration_min`、4 色分类、优先级、日/周/月重复滚推，向后兼容 11/6/4 列 `/disk/reminders.cfg`），新增智能快捷解析（`09:30`/`14:00-15:30 !2`）、**月/周/日/时钟**四视图分段切换、周/日视图实时苹果红当前时间线与点击排期、方向键与 `T` 跨月/闰年导航、**`Day`/`Today`/`Sched`/`All`/`Done` 智能提醒列表**与内联编辑，以及完整苹果时钟套件（AA 进度环专注计时器、100 Hz PIT 计次秒表、5 城世界时钟，新增 `calendar_v69_selftest()`）。
  - **六大生产力默认应用升级（`apps.rs`）**：`CalculatorApp` 升级 `i128` 9 位纯整数定点小数、`.` 小数键、千分位、一元 `%`、`Basic | Sci | Prog` 模式与 16 条可点击历史纸带；`NotepadApp` 新增可折叠 `[Notes]` 侧栏、Markdown 格式条、可点击勾选清单、智能回车续写、查找替换（`Ctrl+H`）与未保存确认条；`FilesApp` 新增列排序、`Space`/`[Info]` Quick Look 简介面板与 `Ctrl+C/X/V/D/N`/`F2`/`Delete` 访达快捷键；`SettingsApp` 新增侧栏搜索、内联 `Hostname`/`DNS` + `Renew DHCP`、存储分类条与纵轴滚动；`AppStoreApp` 新增实时搜索、分类筛选与 Ed25519 信任详情页；`IotApp` 新增 HomeKit 场景栏、房间过滤、4 传感器瓦片、亮度/温度调节与自动化规则（新增 `productivity_apps_v69_selftest()`）。
  - **浏览器、信息、音乐照片与修图预览 Pro（`browser.rs`、`chat.rs`、`player.rs`、`image_editor.rs`）**：`browser.rs` 新增书签/历史/下载左侧栏、单页 `75%–150%` 缩放、`Aa` 四主题阅读器弹层、6 标签上限、固定标签与关闭恢复；`chat.rs` 新增会话/消息搜索、置顶会话、`+1`/`♥`/`HA`/`!`/`?` Apple Tapback 反应、引用回复与 `Delivered`/`Read HH:MM` 回执；`player.rs` 新增 `Up Next` 队列抽屉、专辑/年份元信息、`Bars`/`Mirror`/`Peak`/`Vinyl` 四模式频谱、`Mini` 模式、照片 `i` EXIF/缩放/幻灯片间隔与收藏红心；`image_editor.rs` 新增无损原图 6 档苹果滤镜 + `Compare`、比例裁剪 + 三分线、64 柱实时直方图 + 一键 `Auto` 增强与 `Arrow`/`Text` 标注工具（新增 `media_comms_v69_selftest()`）。
  - **活动监视器 Pro、桌面路由与 ARM64 同步精修（`desktop.rs`、`kernel-aarch64/src/apps_ui.rs`）**：0 号窗口重构为 `CPU | Memory | Disk | Network` 四标签活动监视器（48 采样滚动折线图、Ring-3 + Ring-0 实时合并可排序/可过滤进程表、安全 `Force Quit` 与内核任务保护，新增 `monitor_v69_selftest()`）；按 `wants_keyboard()` 严格隔离路由键盘与中文拼音输入（保留 CLI `open calc` 不劫持终端）并在 `handle_tick` 驱动监视器采样与日历秒表；ARM64 同步精修 `SysMon` 与 `Files` 列头斑马纹。
  - **集成自检与 CI 覆盖（`main.rs`、`verify-qemu.sh`）**：新增 `h19_v69` 聚合自检（`calendar` + `productivity` + `media_comms` + `monitor`），全线纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]` 断言。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`218` 个 Rust 文件 / `245,346` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51656403052](https://github.com/wmsir/wmos/actions/runs/51656403052)）：**`success`**（`17m30s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v69.0.0`（`versionCode=6900`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 24.17 MiB`、`dist/wmos-aarch64.bin = 0.37 MiB`、`Ring-3 exit=0 Count = 64`）；全线通过 `[wmos] calendar_v69 selftest ok views=ok timed_events=ok smart_lists=ok clock_suite=ok`、`[wmos] productivity_apps_v69 selftest ok calc=ok notes=ok finder=ok store=ok home=ok`、`[wmos] media_comms_v69 selftest ok photo_pro=ok browser_pro=ok chat_pro=ok player_pro=ok`、`[wmos] monitor_v69 selftest ok tabs=ok sparkline=ok proc_table=ok`、`[wmos] h19_v69 selftest ok calendar=ok productivity=ok media_comms=ok monitor=ok` 与 `[wmos] kiosk rendered`；Stage `[6e/6]` 实时输出 `net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok` 与 `microvm session state=running exits=805286 frame_seq=57 ram=512MiB nat_tx=12 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64（`boot ok (v69.0.0)`、`mmulive ok`、`el0live ok`）一次通过。
  - 5 屏 `v68` vs `v69` 高分辨率并排视觉审查（`boot-preview-v69.png` / `ipados-preview-v69.png` / `ios-preview-v69.png` / `kiosk-preview-v69.png` / `arm64-preview-v69.png`；同步修正 `player.rs` `fit_label_ellipsis_ttf()` 真实 TrueType 像素裁剪与 `desktop.rs` `340×28` iPadOS 顶栏走廊单行液态玻璃接力胶囊）：**`VERDICT: SHIP`**（`5/5 PASS`，零裁切、零遮挡、零回归）。

---

## [v68.0.0] - 2026-12-24 (Apple Golden Master Polish: All 7 Daily-Driver Apps & Input/OOBE Overhaul, Global Shortcuts & IBeam Cursor, iPadOS/iOS/Kiosk/ARM64 Pixel Perfection & UTF-8/Light-Mode Bug Fixes)

- **变更类型**：`feat` / `fix` / `gfx` / `ui` / `drivers` / `arm64` / `ci` / `docs`
- **改动文件**：
  - `T1-DailyApps-Browser-Chat-Cal-Paint`：`kernel/src/gfx/{browser,chat,calendar,image_editor}.rs`
  - `T2-Input-Icons-Kiosk-Player`：`kernel/src/gfx/{vkb,oobe,icons,kiosk,player}.rs`
  - `T3-Desktop-Plugin-Apps-Shortcuts`：`kernel/src/gfx/{desktop,plugin,apps}.rs`、`kernel/src/drivers/keyboard.rs`
  - `T4-ARM64-GoldenMaster-Polish`：`kernel-aarch64/src/{ui,apps_ui}.rs`
  - 集成、校验与文档：`kernel/src/{main,shell}.rs`、`kernel/src/gfx/color.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `68.0.0` / `26M6800`
- **变更摘要**：
  - **四款高频日常应用翻新与真实 Bug 修复（`browser.rs`、`chat.rs`、`calendar.rs`、`image_editor.rs`）**：修复 `chat.rs` 输入框多字节中文切片 UTF-8 边界 Panic 隐患与 `calendar.rs` 浅色模式黑底黑字输入框缺陷；四款应用全线接入 TrueType、悬浮苹果滚动条、悬停高亮与 `IBeam` 光标，Browser 升级矢量导航/琥珀 HTTP/HTTPS 锁与分级标题，Chat 升级字母头像/矢量侧栏/空输入置灰，Calendar 升级红圆今日徽章/矢量勾与滚轮，Paint 新增 `render_themed()` 浅色模式、圆形双环调色点、棋盘格投影画布与悬停工具提示（新增 `daily_apps_v68_selftest()`）。
  - **图标/Kiosk/Media/VKB/OOBE 细节清零（`icons.rs`、`kiosk.rs`、`player.rs`、`vkb.rs`、`oobe.rs`）**：移除日历图标 `▪DEC▪` 白点瑕疵、新增 iOS 珠光蓝文件夹 `draw_ios_files_icon()`；Kiosk 补全右卡 2×2 能力矩阵消除 320px 留白并修正 `1 Peer`/`1 log` 单复数与顶线错位；Media Player 强化筛选激活胶囊、底部留白与全控件悬停；VKB 修复浅色模式黑底键帽阴影并升级矢量功能键（新增 `input_oobe_v68_selftest()`）；OOBE 升级 `22px` TrueType 与全量中英双语本地化。
  - **全局苹果快捷键、iPadOS/iOS 布局、全桌面悬停与 HomeKit IoT（`keyboard.rs`、`shell.rs`、`plugin.rs`、`desktop.rs`、`apps.rs`）**：新增 `KeyEvent::{CtrlTab, PageUp, PageDown}` 与右 Ctrl/Alt（`keyboard_v68_selftest()`），全局打通 `Ctrl+W`/`Ctrl+M`/`Ctrl+H`/`Ctrl+N`/`Ctrl+Tab` 与 `PageUp`/`PageDown`；iPadOS Toast 移至顶中横幅彻底避让分屏影音栏、矢量键盘图标取代 `KB` 且 Dock 抬高留白；iOS 首屏过滤 4 款 Dock 应用呈对称 3×3 无重复网格、统一 `96%` 电量与一致化曲目信息（`Sequoia Nocturne` / `WMOS Studio · MP3`）；补齐 `2..=12` 全应用悬停与移出清理、`CursorStyle::IBeam`、Terminal 圆角滚动条、壳感知 TrueType 拼音浮窗、`IotApp` HomeKit 卡片+拨片重构及可点击拖拽滚动条（新增 `desktop_v68_gm_selftest()`）。
  - **ARM64 Golden Master 精修（`kernel-aarch64/src/{ui,apps_ui}.rs`）**：重绘大小写 `V`/`v` 点阵字形根治误读为 `U`、新增 UTF-8 宽度对齐、升级 `640x480 · v68.0` 与居中标题、加深菜单栏毛玻璃底色、4 胶囊等宽对齐、内缩 `Heap 1%` 条帽并精准仅点亮 Terminal 活跃圆点。
  - **集成自检与 CI 覆盖（`main.rs`、`verify-qemu.sh`）**：新增 `h18_v68` 聚合自检（`keyboard_v68` + `daily_apps` + `input_oobe` + `desktop_gm`），全线纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]` 断言。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`218` 个 Rust 文件 / `233306` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51634470688](https://github.com/wmsir/wmos/actions/runs/51634470688)）：**`success`**（`18m13s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v68.0.0`（`versionCode=6800`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 24.15 MiB`、`dist/wmos-aarch64.bin = 0.37 MiB`）；全线通过 `[wmos] keyboard_v68 selftest ok ctrl_tab=ok paging=ok shortcuts=ok`、`[wmos] daily_apps_v68 selftest ok utf8_safe=ok calendar_light=ok apps_hover=ok`、`[wmos] input_oobe_v68 selftest ok vkb_hover=ok oobe_i18n=ok`、`[wmos] desktop_v68_gm selftest ok ipad_toast=ok shortcuts=ok ibeam=ok ime_pos=ok`、`[wmos] h18_v68 selftest ok keyboard_v68=ok daily_apps=ok input_oobe=ok desktop_gm=ok` 与 `[wmos] kiosk rendered`；Stage `[6e/6]` 实时输出 `microvm session state=running exits=776561 frame_seq=55 ram=512MiB nat_tx=13 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 全形态与锐利 `V`/`v` 字形桌面一次通过。
  - 5 屏 `v67` vs `v68` 高分辨率 Golden Master 并排视觉审查（`boot-preview-v68.png` / `ipados-preview-v68.png` / `ios-preview-v68.png` / `kiosk-preview-v68.png` / `arm64-preview-v68.png`）：**`VERDICT: SHIP`**（`5/5 PASS`，零缺陷、零回归）。

---

## [v67.0.0] - 2026-12-24 (Apple Release-Grade Liquid Glass Visual System & Micro-Interaction Overhaul across macOS Sequoia, iPadOS 18, iOS 18, Commercial Kiosk & Native ARM64)

- **变更类型**：`feat` / `gfx` / `ui` / `arm64` / `ci` / `docs`
- **改动文件**：
  - `T1-LiquidGlass-Chrome-Cursors-Kiosk`：`kernel/src/gfx/{fb,ui,icons,kiosk}.rs`
  - `T2-Plugin-iPadOS-iOS-Dock-Media`：`kernel/src/gfx/{plugin,player}.rs`
  - `T3-Desktop-WindowMgmt-Overlays-Apps`：`kernel/src/gfx/{desktop,apps}.rs`
  - `T4-ARM64-Apple-LiquidGlass-UI`：`kernel-aarch64/src/{ui,apps_ui}.rs`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `67.0.0` / `26M6700`
- **变更摘要**：
  - **Liquid Glass 原语、Sequoia 窗框、8 向缩放、情景光标与商用 Kiosk 重构（`fb.rs`、`ui.rs`、`icons.rs`、`kiosk.rs`）**：圆角上限提至 `48px` 并升级弧形顶角高光与底边反光，新增苹果悬浮滚动条/胶囊拨片开关/圆柄滑块/尖角提示原语；窗体引入活跃/非活跃分层 Z 深度、交通灯悬停 `×`/`−`/`+` 矢量符号、移除 90 年代 3 方块缩放点、支持 iPadOS 无边框圆角窗格与 8 向四边/四角缩放及 7 态情景光标（支持触控隐藏）；精修 `Finder`/`Chrome`/`Calendar`/`Notes`/`Calculator`/`Settings` `n=4` 超椭圆与抗锯齿图标；Kiosk 重做为摄影壁纸 + 双栏液态玻璃时钟/Bento/招牌看板。
  - **7 槽菜单栏、Dock 放大、iPadOS 分屏拖拽、iOS 18 真灵动岛与精简影音播放器（`plugin.rs`、`player.rs`）**：升级 `macos_menu_layout_7`（`Apple|App|File|Edit|View|Window|UI`）与抛物线悬停放大 Dock；iPadOS 去除调试徽章并支持中轴分屏条拖拽与毛玻璃台前调度预览；iOS 18 切换无灰边纯黑 `#000000` 灵动岛、去除底层硬件字样的 `r=22` 液态玻璃小组件（音乐组件支持直接播放/切歌）、`文件` 命名与 13 图标首屏网格；Media Player 彻底消除 3× 重复标签与噪杂格式色块。
  - **Sequoia 窗口微交互与五大内置应用精修（`desktop.rs`、`apps.rs`）**：修复通知 Toast 遮挡标题栏与错图标并支持 `×` 关闭及局部脏矩形快路径合成（不拖慢终端键入）；修复 iOS 双标题栏并隐藏手机桌面光标；实现双击标题栏最大化、拖拽最大化窗体自动还原、Sequoia 拖边毛玻璃吸附预览与松手吸附、`Alt+Tab` 居中毛玻璃切换 HUD、7 槽双语悬停滑切菜单、Spotlight 上下键与鼠标点击、Control Center 连续拖拽与 Wi-Fi 切换、Activity Monitor Bento 卡片、TTF 锁屏时钟及 Calculator（GUI 聚焦即键入、CLI `open calc` 不抢占终端）/Finder/Settings/App Store/TextEdit 全线苹果微交互精修。
  - **ARM64 零分配毛玻璃引擎与全形态统一精修（`kernel-aarch64/src/{ui,apps_ui}.rs`）**：新增 `.bss` 两遍可分离毛玻璃模糊与外侧整数阴影、4×4 AA 与 `n=4` 超椭圆 Dock 图标；去除桌面假灵动岛、12 个灰框盒与 `[...]` 方括号；修复 `Heap 1%` 进度条底轨及 Desktop 标题栏/侧边栏圆角溢出；升级 Tablet 无边框分屏与 Phone 中空拉丝钛金属机身 + 纯黑灵动岛 + SpringBoard 应用行。
  - **集成自检与 CI 覆盖（`main.rs`、`desktop.rs`、`verify-qemu.sh`）**：新增 `h17_v67` 聚合自检（`ui_apple_v67` + `plugin_apple_v67` + `desktop_apple_v67`）与 Kiosk 首帧完成提交标记 `[wmos] kiosk rendered`（消除截屏竞态），全线纳入 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]` 断言。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`218` 个 Rust 文件 / `228737` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51553725275](https://github.com/wmsir/wmos/actions/runs/51553725275)）：**`success`**（`18m22s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v67.0.0`（`versionCode=6700`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 23.59 MiB`、`dist/wmos-aarch64.bin = 0.35 MiB`）；全线通过 `[wmos] ui_apple_v67 selftest ok chrome=ok resize_edges=ok cursor=ok`、`[wmos] plugin_apple_v67 selftest ok menubar=ok ipad_split=ok ios_hig=ok`、`[wmos] desktop_apple_v67 selftest ok zoom=ok resize=ok snap=ok switcher=ok spotlight=ok menubar=ok`、`[wmos] h17_v67 selftest ok ui_apple=ok plugin_apple=ok desktop_apple=ok` 与 `[wmos] kiosk rendered`（`kiosk-preview-v67.png = 432,160 B`）；Stage `[6e/6]` 实时输出 `microvm session state=running exits=437296 frame_seq=59 ram=512MiB nat_tx=12 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 全形态（`desktop`/`tablet`/`phone`）与真毛玻璃桌面一次通过。
  - 5 屏 `v66` vs `v67` 高分辨率苹果 HIG 并排视觉审查（`boot-preview-v67.png` / `ipados-preview-v67.png` / `ios-preview-v67.png` / `kiosk-preview-v67.png` / `arm64-preview-v67.png`）：**`VERDICT: SHIP`**（`5/5 PASS`，零阻塞视觉缺陷）。

---

## [v66.0.0] - 2026-12-24 (Boot Net Prefs & Live MicroVM NAT Telemetry, Signed `.wapp` Desktop/Finder/Settings Integration, Anti-Aliased PNG/GIF/BMP/PPM/TGA Box Downsampling & ARM64 Live-Data Photorealistic Unified UI)

- **变更类型**：`feat` / `arch` / `net` / `gfx` / `arm64` / `shell` / `ci` / `docs`
- **改动文件**：
  - `T1-Prefs-Net-MicroVM-NAT`：`kernel/src/arch/{microvm_nat,chrome_microvm}.rs`、`kernel/src/net/mod.rs`、`kernel/src/gfx/browser.rs`
  - `T2-Wapp-Finder-Shortcuts-Desktop`：`kernel/src/gfx/{shortcuts,apps,player,desktop}.rs`
  - `T3-ImageBox-Oobe`：`kernel/src/gfx/{wallpaper,png,gif,oobe}.rs`
  - `T4-ARM64-Unified-RealUI`：`kernel-aarch64/src/{ui,apps_ui,vfs,main}.rs`
  - 集成、校验与文档：`kernel/src/{main,shell}.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/wmos_installer_gui.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及全栈版本常量同步至 `66.0.0` / `26M6600`
- **变更摘要**：
  - **开机网络偏好活接线与 MicroVM NAT 实时遥测（`microvm_nat.rs`、`chrome_microvm.rs`、`net/mod.rs`、`browser.rs`、`main.rs`、`shell.rs`）**：`MicroVmNat` 新增实时流量统计 `NatStats` 与非网关外部 UDP 宿主代理；`chrome_microvm.rs` 暴露实时 NAT 原子计数并在 rootfs 模式下默认读取 `prefs.microvm_ram_mib`；`main.rs` 开机优先加载 `/disk/wmos-prefs.cfg` 并执行 `net::apply_persisted_net_prefs()`（支持开机跳过自动 DHCP 与自定义 DNS 持久生效）；`net/mod.rs` 与 `shell.rs` 全面接入动态 `prefs.hostname`（`hostname [name]`/`uname`/`neofetch`/`backup`）；Browser `Linux` 工具栏新增 `Stop MicroVM`、可点击循环 `RAM 256M/512M/1024M` 与实时 `NAT 10.0.20.2` 流量徽章；`microvm status` 输出实时 `nat_tx`/`nat_rx`/`nat_dns`/`nat_tcp`。
  - **Signed `.wapp` 全桌面联动、Finder 键盘/过滤、Settings 控台与媒体拖拽（`shortcuts.rs`、`apps.rs`、`player.rs`、`desktop.rs`）**：Finder 双击/回车 `.wapp` 直连签名安装并新增方向键/回车/退格导航与 `/` 实时搜索；App Store 与桌面快捷方式支持 6 款 `.wapp` 一键 `[+DT]`/`[ON DT]` 钉选与 Launchpad/Spotlight 搜索启动；Settings 新增 `Auto-DHCP`、`MicroVM RAM` 与 `Update` 标签页可点击 `Confirm Slot`/`Rollback`；Media Player 与 Control Center 音量双向持久化且支持时间轴/音量条连续拖拽。
  - **全格式抗锯齿盒式降采样与 OOBE 同步（`wallpaper.rs`、`png.rs`、`gif.rs`、`oobe.rs`）**：新增共享纯整数 `BoxRowAccum` 将 `PNG`/`GIF`/`BMP`/`PPM`/`TGA` 全线升级为抗锯齿区域平均降采样；OOBE 向导与 `prefs.rs` 双向同步 `locale`/`hostname`/`oobe_done`。
  - **ARM64 全形态实景桌面与实时内核遥测（`kernel-aarch64/src/{ui,apps_ui,vfs,main}.rs`）**：新增 `.bss` 单次解码壁纸缓存与 `blit_studio_wallpaper()` 覆盖 Desktop / Tablet / Phone 全部形态；Activity Monitor 与状态栏接入真实 `MIDR_EL1` CPU 型号解码、真实堆/VFS/运行时间与硬件 MMU 状态；Files 面板接入实时 `vfs::list_entries_copy()` 消除假占位文件。
  - **集成自检与 CI 覆盖（`main.rs`、`verify-qemu.sh`）**：新增 `h16_v66` 聚合自检（`microvm_v66` + `net_prefs_v66` + `image_box_v66` + `desktop_v66`），覆盖 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]` 实时 `nat_tx=`/`nat_dns=` 校验。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`218` 个 Rust 文件 / `222270` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51502211449](https://github.com/wmsir/wmos/actions/runs/51502211449)）：**`success`**（`17m28s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v66.0.0`（`versionCode=6600`）、`10/10 CERTIFIED` 开源软件认证（`0` 回归、`dist/wmos.iso = 23.53 MiB`、`dist/wmos-aarch64.bin = 0.32 MiB`）；全线通过 `[wmos] microvm_v66 selftest ok nat_stats=ok ram_pref=ok`、`[wmos] net_prefs_v66 selftest ok hostname_dns=ok auto_dhcp_flag=ok`、`[wmos] image_box_v66 selftest ok png=ok gif=ok bmp=ok`、`[wmos] desktop_v66 selftest ok finder_wapp=ok finder_nav=ok wapp_pin=ok` 与 `[wmos] h16_v66 selftest ok microvm_v66=ok net_prefs=ok img_box=ok desktop_v66=ok`（含 UEFI Boot #1、冷重启 Boot #2 与 Stage `[6e/6]`）；Stage `[6e/6]` 实测输出实时 NAT 遥测 `microvm session state=running exits=911651 frame_seq=58 ram=512MiB nat_tx=13 nat_rx=6 nat_dns=1 nat_tcp=0`；ARM64 实测全形态（`desktop`/`tablet`/`phone`）统一渲染实景壁纸与真实 `MIDR_EL1`（`0x410fd083` `Cortex-A72`）/`MMU ON`/`Heap 1/4096K`/`VFS Files 8` 实时遥测。
  - 5 屏 `v65` vs `v66` 高分辨率并排视觉审查（`boot-preview-v66.png` / `ipados-preview-v66.png` / `ios-preview-v66.png` / `kiosk-preview-v66.png` / `arm64-preview-v66.png`）：**`VERDICT: SHIP`**（`5/5 PASS`，`Defects: None`）。

---

## [v65.0.0] - 2026-12-23 (Studio-Grade 4K/FHD CC0 Optical Photography Wallpapers & Photos, Anti-Aliased JPEG Box-Filter & Bilinear Chroma Decoder, Sub-LSB Sky Dithering, Real Gallery Thumbnails & ARM64 Photorealistic Desktop)

- **变更类型**：`feat` / `gfx` / `arm64` / `assets` / `build` / `docs`
- **改动文件**：
  - 原生高码率光学摄影资产（100% CC0 / NASA Public Domain，总计 `2.74 MiB`）：`kernel/assets/{sequoia_4k,sonoma_horizon,aurora_borealis,ocean_pacific,cupertino_alpine,ios18_silk,album_sequoia_nocturne,arm64_sequoia_640x480}.jpg`、`kernel/assets/{cupertino_photo.png,ocean_wave.gif}`
  - 图形管线与双架构桌面：`kernel/src/gfx/{jpeg,fb,wallpaper,apps}.rs`、`kernel/src/main.rs`、`kernel-aarch64/src/ui.rs`
  - 构建、验证与文档：`scripts/{build-images,verify-qemu}.sh`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG,THIRD_PARTY_NOTICES}.md`、`README.md` 及全栈版本常量同步至 `65.0.0` / `26M6500`
- **变更摘要**：
  - **全量替换低质壁纸与测试彩条相片（`kernel/assets/*`、`wallpaper.rs`、`build-images.sh`）**：彻底移除 `1344×756` 放大壁纸、全部 `320×200` 程序化卡通壁纸生成函数、`120×75` 玩具 GIF 与 `/disk/Media/` `320×180` FFmpeg `testsrc2`/`smptebars` 彩条相片；全线采用 9MP–36MP 真实单反与 NASA JWST 原片 Lanczos 超采样压制的 `3840×2160` 4K UHD（3× 码率）及 5 幅 `1920×1080`/`1920×1200` `4:4:4` 光学摄影、`640×640` 双 MP3 高清专辑封面、真实 `640×360` PNG/GIF 摄影与 `1280×720` 实景 WebP/Progressive JPEG 媒体样本。
  - **内核 JPEG 解码器与缩放器画质跃升（`jpeg.rs`、`fb.rs`、`wallpaper.rs`、`apps.rs`）**：`decode_jpeg()` 升级为流式 MCU 区域盒式平均降采样 + Q8 双线性 `4:2:0`/`4:2:2` 色度升采样（消除 4K 降采样走样与 2×2 色块阶梯）；`fb.rs` `pack_bilinear_rgb_image()` 加入 4×4 子 LSB `BAYER4_Q16` 有序抖动消除天空色带；`target_dims_for()` 提高竖屏分辨率保底消除 `640×960` iOS 纵向拉伸；Settings 壁纸图库 `render_preset_swatch()` 升级为惰性缓存 `96×54` 真实摄影缩略图；新增 `visual_v65` 质量自检。
  - **ARM64 实景摄影桌面（`kernel-aarch64/src/ui.rs`）**：内嵌 `arm64_sequoia_640x480.jpg` 并新增零堆分配 `#![no_std]` Baseline SOF0 JPEG 解码器直接渲染至 `640×480` 帧缓冲，彻底替代原锯齿程序化山脉背景。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`218` 个 Rust 文件 / `220063` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51376440533](https://github.com/wmsir/wmos/actions/runs/51376440533)）：**`success`**（`17m05s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v65.0.0`（`versionCode=6500`）、`0` 回归（`dist/wmos.iso = 23.47 MiB`、`dist/wmos-aarch64.bin = 0.32 MiB`）；全线通过 `[wmos] visual_v61 selftest ok art_4k=ok squircle=ok`、`[wmos] visual_v65 selftest ok studio_hd=ok jpeg_box_chroma=ok gallery_thumb=ok png_gif=ok`、全部 `1920×1080`/`3840×2160` 光学摄影壁纸切换、`640×960` 竖屏零拉伸（`1920x1080 src=3840x2160`）、双 MP3 高清封面（`Sequoia Nocturne cover=true` 与 `Aurora Pulse cover=true`）、`1280×720` 实景 WebP/Progressive JPEG 解码以及 ARM64 原生实景桌面渲染（`arm64-preview.png` 由 `109 KiB` 跃升至 `223 KiB`）。
  - 5 屏 `v64` vs `v65` 高分辨率并排视觉审查（`boot-preview-v65.png` / `ipados-preview-v65.png` / `ios-preview-v65.png` / `kiosk-preview-v65.png` / `arm64-preview-v65.png`）：**`VERDICT: SHIP`**（`5/5 PASS`，`Defects: None`，零天空色带、零 JPEG 块效应、ARM64 零阶梯锯齿）。

---

## [v64.0.0] - 2026-12-23 (Foundational Commercial Release Polish: MicroVM VirtIO-Net NAT Gateway, Persistent System Prefs & Liquid Glass Context Menus, Live Ed25519 `.wapp` App Store & Settings Update/Crash UX)

- **变更类型**：`feat` / `arch` / `net` / `gfx` / `pkg` / `shell` / `tools` / `ci` / `docs`
- **改动文件**：
  - `T1-MicroVM-NAT`：新增 `kernel/src/arch/microvm_nat.rs`；修改 `kernel/src/arch/{mod,microvm_dev,chrome_microvm}.rs`、`kernel/src/net/tcp.rs`、`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`
  - `T2-Prefs-RightClick-Desktop`：新增 `kernel/src/prefs.rs`；修改 `kernel/src/gfx/{desktop,browser}.rs`
  - `T3-AppStore-OTA-CrashUX`：新增 `kernel/src/pkg/store_live.rs`；修改 `kernel/src/pkg/mod.rs`、`kernel/src/arch/crash.rs`、`kernel/src/gfx/apps.rs`
  - 集成、校验与文档：`kernel/src/{main,shell}.rs`、`scripts/verify-qemu.sh`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG,LINUX_CHROME_MICROVM}.md`、`README.md` 及全栈版本常量同步至 `64.0.0` / `26M6400`
- **变更摘要**：
  - **MicroVM VirtIO-Net 虚拟 NAT 网关与实时会话遥测（`microvm_nat.rs`、`tcp.rs`、`microvm_dev.rs`、`chrome_microvm.rs`、`wmos_chrome_microvm_guest.c`、`wmos_build_linux_chrome_disk.sh`）**：实现纯整数 `MicroVmNat`（`10.0.20.1/24` <-> `10.0.20.2/24`，ARP/DHCP/ICMP/UDP DNS/TCP NAT `MAX_NAT_TCP=16` + 本地 `10.0.20.1:80` HTTP 200 与外部 `NatTcpSocket` 宿主代理）、分页 RX 注入 `inject_net_rx_mem()` 与实时 `exits`/`frame_seq` 遥测；Stage-1 模块闭包加入 `virtio_net` 并由 `/sbin/wmos-chrome-init` 自动配置 `eth0` 与 `/tmp/resolv.conf`；`--rootfs-probe` 新增 UDP DNS + TCP HTTP 端到端 NAT 探针（输出 `[wmos-guest-rootfs] net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok`）。
  - **持久化系统偏好、液态玻璃右键菜单与全能文件关联（`prefs.rs`、`desktop.rs`、`browser.rs`）**：新增 `/disk/wmos-prefs.cfg` 跨冷重启偏好引擎与启动自动恢复（`F2` 热键仅作实时预览，不覆写持久化 `ui_plugin`）；桌面 tick 接入 `browser.take_linux_frame_dirty()` 实时重绘 MicroVM 新帧；新增桌面 5 项与应用 4 项液态玻璃右键菜单（Chrome Linux 模式直通 `browser.handle_mouse_right()`）以及 Finder 通用文档/图片/音视频/HTML 打开关联。
  - **Ed25519 签名实时 `.wapp` 应用商店、崩溃可读摘要与设置更新页（`pkg/store_live.rs`、`arch/crash.rs`、`gfx/apps.rs`）**：内置 6 款 Ed25519 签名 `.wapp` 应用与 `/disk/apps/registry.cfg` 持久化注册表（fail-closed 拦截篡改与吊销密钥）；新增 `crash::human_summary()`；`AppStoreApp` 接入实时安装/启动/卸载，`SettingsApp` 新增第 5 个 **`Update`** 标签页（A/B OTA 预检 + 崩溃恢复摘要与一键清理）。
  - **集成命令与冷重启/NAT 验收（`main.rs`、`shell.rs`、`verify-qemu.sh`）**：新增 `h15_v64` 聚合自检、Shell `prefs` 命令（总计 `286` 条）及扩展 `appstore`/`crash` 子命令；`verify-qemu.sh` 在 UEFI Boot #1 -> Boot #2 冷重启端到端验证 `prefs`、`appstore`、`crash summary` 持久化，并在 Stage `[6e/6]` 端到端验证 `virtio_net.ko` + `net_nat ok`。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；C99 Guest `gcc -std=c99 -O2 -Wall -Wextra -Werror -march=x86-64 -mno-avx -mno-avx2`：**`GCC_RC=0`**（`WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB in_ver=2 seq=2 crc32=0x72ba73f3 events=11 url=https://qq.com/`）；`SH_CR_TOTAL=0`、`BASH_N=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`218` 个 Rust 文件 / `219718` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#51359114194](https://github.com/wmsir/wmos/actions/runs/51359114194)）：**`success`**（`18m31s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、`WMOS-Launcher.apk v64.0.0`（`versionCode=6400`）、`10/10 CERTIFIED` 第三方开源软件认证（`0` 回归、`dist/wmos.iso = 21.16 MiB`、`dist/wmos-aarch64.bin = 0.26 MiB`）；UEFI Boot #1 通过 `microvm_nat` / `microvm_v64_nat` / `prefs` / `desktop_v64` / `store_live` / `crash_ux` / `h15_v64` 自检与 `prefs saved key=hostname val=wmos-v64-ci`、`appstore install ok id=wmos-calc-pro ver=1.4.0 sig=ed25519 sha256=63b40ab329ec1e49`、`appstore launch ok id=wmos-calc-pro`；UEFI Boot #2 冷重启实测恢复 `prefs`（`host=wmos-v64-ci`、`ui plugin=macos`）、`appstore installed`（`wmos-calc-pro`）与 `crash summary`；Stage `[6d/6]` 通过 `pid=1 linux_ring3_ok=true`、`wmfb_live seq=2 crc32=0x72ba73f3`、`crc_match=true`（`exits=93451`）；Stage `[6e/6]` 通过 `session start ram=512MiB rootfs=50331648B extents=1 initrd=860381B shm_zc=true`、`modules loaded=10`（含 `virtio_net.ko`）、`rootfs mounted dev=/dev/vda fstype=ext4 ro=1`、`probe ok root=/dev/vda alpine=3.21.3 mem_mib=469`、**`net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok`**、`frames=50`、`nav_ack url=https://example.org/`、`session state=running exits=616658 frame_seq=58 ram=512MiB` 与 `session stopped reason=user-stop exits=639149 frame_seq=61 uptime_ticks=2530`；ARM64 通过 `[wmos-arm64] boot ok (v64.0.0)`、`mmulive ok`、`el0live ok`。
  - 5 屏 `v63` vs `v64` 并排视觉审查（`boot-preview-v64.png` / `ipados-preview-v64.png` / `ios-preview-v64.png` / `kiosk-preview-v64.png` / `arm64-preview-v64.png`）：**`VERDICT: SHIP`**（`5/5 PASS`，零残影、零裁切、零回归）。

---

## [v63.0.0] - 2026-12-21 (Persistent Linux MicroVM Session, FAT32-Streamed Read-Only ext4 Rootfs, Stage-1 `finit_module` & Stage `[6e/6]` Probe CI)

- **变更类型**：`feat` / `arch` / `fs` / `gfx` / `shell` / `tools` / `ci` / `docs`
- **改动文件**：
  - 宿主会话：`kernel/src/fs/{fat32,mod}.rs`、`kernel/src/arch/{linux_boot,microvm_dev,chrome_microvm}.rs`、`kernel/src/{main,shell}.rs`、`kernel/src/gfx/browser.rs`
  - Guest、构建与 CI：`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`
  - 版本与文档：`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`docs/{DESIGN,CHANGELOG,LINUX_CHROME_MICROVM}.md`、`README.md` 及全栈版本常量同步至 `63.0.0` / `26M6300`
- **变更摘要**：
  - **FAT32 流式 Extent 与只读 `VirtIO-Blk`（`fat32.rs`、`fs/mod.rs`、`microvm_dev.rs`）**：新增 `cluster_chain_extents()` / `file_extents_with_bus()`；`BlkBackend::HostExtents` 按 `<= 128` 扇区流式读盘（含 64 扇区缓存）并通告 `VIRTIO_BLK_F_RO`；`ChromeMicroVmSurface::new_pmm_backed_with_cap()` 支持 `1024×768` 容量与动态分辨率缩放。
  - **持续时间片会话与命令（`linux_boot.rs`、`chrome_microvm.rs`、`main.rs`、`shell.rs`、`browser.rs`）**：`build_session_cmdline()` 统一 `rdinit=/init` 并按需追加 `wmos_root=/dev/vda`；`LinuxVmSession` 支持无总退出/时间上限时间片调度（`RT_CHECKED_OUT` 保持宿主 `IF=1`、按 PIC 屏蔽位注入 IRQ 5/6/0），默认 rootfs 客户机内存最高 `1024 MiB`（宿主保留 `256 MiB`）；新增 `microvm start [ram_mib]`、`microvm stop`、`microvm nav <url>`、`microvm status` 会话行、`microvm_v63_selftest()` 与 `h14_v63`。
  - **Stage-1 模块加载、`--rootfs-probe` 与构建器（`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`）**：PID 1 根据 `wmos_root=` 分发 Stage-1（`SYS_finit_module` 加载 `/lib/modules/wmos.order`、`15 s` 轮询 `/dev/vda`、`MS_RDONLY` 挂载 ext4、`MS_MOVE` + `chroot` + `execv("/sbin/wmos-chrome-init")`）；无 Chromium 时运行 `--rootfs-probe` 持续每 ~100 ms 渲染 `640×400` 帧并响应 `NAVIGATE_URL`（CRC32 改用 256 项查表）；Chromium 启动新增 `--kiosk`；Builder 新增 `--build-probe-bundle` 与 `extract_modules_closure()` 并同步升级 `--mode alpine-chromium`。
  - **Stage `[6e/6]` CI（`scripts/verify-qemu.sh`、`.github/workflows/build.yml`）**：增装 `cpio zstd xz-utils squashfs-tools`，下载同版本 `modloop-virt` 提取 `ext4` 依赖闭包，修复 `VirtualChipset` 8259A ICW2 向量基址（`0x30`/`0x38`），上传 `dist/qemu-microvm-rootfs.log`，以 `-m 1536M` 端到端验证 `microvm start 512` → `modules loaded=` → `rootfs mounted dev=/dev/vda fstype=ext4 ro=1` → `probe ok` → `frames=` → `nav_ack` → `session state=running` → `session stopped`。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；C99 Guest `gcc -std=c99 -O2 -Wall -Wextra -Werror -march=x86-64 -mno-avx -mno-avx2`：**`GCC_RC=0`**（`WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB in_ver=2 seq=2 crc32=0x72ba73f3 events=11 url=https://qq.com/`）；`SH_CR_TOTAL=0`、`BASH_N_VERIFY=0`、`BASH_N_BUILDER=0`、`EMBEDDED_PY_OK`（`7/7` + `1/1`）、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`215` 个 Rust 文件 / `215355` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#50816964096](https://github.com/wmsir/wmos/actions/runs/50816964096)）：**`success`**（`17m01s`）！Stage `[6d/6]`（`128 MiB` initramfs-only）通过 `pid=1 linux_ring3_ok=true`、`wmfb_live seq=2 crc32=0x72ba73f3 wmin_acked=3`、`crc_match=true`（`exits=93307`，`uptime_ticks=200`）；新增 Stage `[6e/6]`（`512 MiB` 持续会话 + 流式只读 `ext4` rootfs）零 `No irq handler for 0.32`、内核时间戳正常推进至 `6.53s`，通过 `microvm_v63`/`h14_v63`、`session start ram=512MiB rootfs=50331648B extents=1 initrd=769399B shm_zc=true`、`[vda] 98304 512-byte logical blocks`、`modules loaded=7`、`EXT4-fs (vda): mounted ... ro`、`rootfs mounted dev=/dev/vda fstype=ext4 ro=1`、`probe ok root=/dev/vda alpine=3.21.3 mem_mib=469`、`frames=50`、`nav_ack url=https://example.org/`、`session state=running` 与 `session stopped reason=user-stop exits=812852 frame_seq=61 uptime_ticks=2071`。
  - 5 屏 `v62` vs `v63` 并排视觉审查（`boot-preview-v63.png` / `ipados-preview-v63.png` / `ios-preview-v63.png` / `kiosk-preview-v63.png` / `arm64-preview-v63.png`）：**`VERDICT: SHIP`**（`5/5 PASS`，零 `GlassCache` 残影、零裁切、零回归）。

---

## [v62.0.0] - 2026-12-21 (Bidirectional `WMIN v2` + Live PID 1 Chrome MicroVM, 0-Disk ISO TrueType + `GlassCache`, 2.5GbE NIC Matrix, GUI Installer Wizard & Android APK v62)

- **变更类型**：`feat` / `arch` / `gfx` / `drivers` / `tools` / `android` / `ci` / `docs`
- **改动文件**：
  - `P1-MicroVM`：`kernel/src/arch/{microvm_dev,linux_boot,chrome_microvm}.rs`、`kernel/src/gfx/browser.rs`、`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`
  - `P2-FontGlass`：`boot/limine.conf`、`kernel/src/gfx/{wallpaper,ttf,fb}.rs`
  - `P3-HardwareGUI`：`kernel/src/drivers/{e1000,rtl8169}.rs`、`kernel/src/installer.rs`、`tools/wmos_installer_gui.py`、新增 `tools/wmos_install_wizard.ps1`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`
  - 集成、校验与文档：`kernel/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG,LINUX_CHROME_MICROVM,PC_INSTALL_GUIDE,ANDROID_GUIDE}.md`、`README.md` 及全栈版本常量同步至 `62.0.0` / `26M6200`
- **变更摘要**：
  - **双向 `WMIN v2`、`WMFB` IEEE CRC32 与 Linux PID 1 实时渲染**：`microvm_dev.rs` 升级 `WMIN v2`（`4096 B` 兼容 `v1`/`v2`），新增 `IME_UTF8=8`、`CLIPBOARD_SYNC=9`、`MOUSE_RIGHT=10`、`AUDIO_CTL=11` 与 IEEE CRC32 校验；`linux_boot.rs` 与 `wmos_build_linux_chrome_disk.sh` 启用 `iomem=relaxed` 与 `-march=x86-64 -mno-avx -mno-avx2` 静态 `/init`；`wmos_chrome_microvm_guest.c` 修复 `SharedFbHeader::stride` 单位一致并新增 `#ifdef __linux__` PID 1 实时 `/dev/mem` `mmap` 双帧 Chrome 视口渲染 + `WMIN` 回环确认；`browser.rs` 新增 `IME+Clip` 与 `Seq#N` 胶囊。
  - **0-盘 Live ISO TrueType 引导与液态玻璃模糊缓存**：`boot/limine.conf` 挂载 `boot():/fonts/system.ttf` 引导模块，`main.rs` 通过 `ModuleRequest` 写入 RAMFS 并无条件调用 `gfx::ttf::init_from_disk()`；`wallpaper.rs` 增 `WALL_GEN` 代次，`fb.rs` 实现持久化模糊缓冲与 12 槽有界 `GlassCache`（`< 4 MiB`，16 点 FNV-1a 背景采样键，命中零分配）。
  - **Intel/Realtek 2.5GbE 网卡矩阵、GUI 安装向导与 Android APK v62**：`e1000.rs` 扩展 I219 Gen 10–14 / I225 / I226 及 `EXTCNF_CTRL.SWFLAG` 信号量；`rtl8169.rs` 扩展 RTL8125/8126/Killer E2600 及 `REG_PHYSTAT`；`installer.rs` 自动回填 `fonts/system.ttf` 并丰富 `hwcheck` PCI ID；升级 4 标签 `tools/wmos_installer_gui.py`、新增 Windows 一键启动器 `tools/wmos_install_wizard.ps1` 并打包进 `wmos-pc-installer-kit.tar.gz`；升级 `WMOS-Launcher.apk` `v62.0.0`（`versionCode=6200`）含硬件兼容与 AVF 就绪卡片。
  - **自检与校验**：`main.rs` 新增 `[wmos] h13_v62 selftest ok microvm_v2=ok glass_cache=ok ttf_iso=ok nic_hw=ok`；`verify-qemu.sh` 断言 Legacy BIOS 0-盘 TTF、Stage `[6d/6]` PID 1 `linux_ring3_ok=true`/`wmfb_live`/`crc_match=true` 与 `h13_v62`；全栈版本升至 `62.0.0` / `26M6200`。
- **验证结果**：
  - 本地构建与自检：`kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0 X64_ERR=0`**；C99 Guest `gcc -std=c99 -O2 -Wall -Wextra -Werror -march=x86-64 -mno-avx -mno-avx2`：**`GCC_RC=0`**（`WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB in_ver=2 seq=2 crc32=0x72ba73f3 events=11 url=https://qq.com/`）；`SH_CR_TOTAL=0`、`LIMINE_CR=0`、`EMBEDDED_PY_OK=6/6`、`STALE_COUNT=0`、`WMOS_INSTALLER_GUI_SELFTEST_PASS`；`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`215` 个 Rust 文件 / `214348` 行，`f32/f64=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（Run [#50773550318](https://github.com/wmsir/wmos/actions/runs/50773550318)）：**`success`**（`16m51s`）！通过 `wmos-core`、`x86_64`/`aarch64` 双架构编译、签名版 `WMOS-Launcher.apk v62.0.0`、纯 `x86-64-v1` `musl-gcc -static` + `objdump` 零 AVX/SSE4 校验、0-盘 Legacy BIOS ISO TrueType（`[wmos] ttf ok file=/fonts/system.ttf glyphs=6253 upem=2048 bytes=759720`）、`[wmos] h13_v62 selftest ok microvm_v2=ok glass_cache=ok ttf_iso=ok nic_hw=ok`、Stage `[6d/6]` 上游 Alpine Linux `6.12.115-0-virt` PID 1 实机执行（`[wmos-guest-init] pid=1 linux_ring3_ok=true`、`wmfb_live seq=2 crc32=0x72ba73f3 wmin_acked=3 url=https://qq.com/`、`linux_microvm guest_live ok seq=2 crc_match=true wmin_acked=3 clip=WMOS_GUEST_CLIP_ACK:https://qq.com/`、`exits=93864`）与 `[wmos-arm64] boot ok (v62.0.0)`。
  - 5 屏 `v61` vs `v62` 并排视觉审查（`boot-preview-v62.png` / `ipados-preview-v62.png` / `ios-preview-v62.png` / `kiosk-preview-v62.png` / `arm64-preview-v62.png`）：**`VERDICT: SHIP`**（`5/5 PASS`，零 `GlassCache` 残影、零裁切、零回归）。

---

## [v61.0.0] - 2026-12-21 (Commercial-Grade Visual Polish: Studio 4K Wallpapers, True `n=4` Squircles, Liquid Glass Vibrancy, AA Icons, TTF Chrome & ARM64 Parity)

- **变更类型**：`feat` / `gfx` / `ui` / `arm64` / `ci` / `docs`
- **改动文件**：
  - 新增工作室美术资产（Baseline SOF0 JPEG，总计 `573.2 KiB`，`0`-盘 Live ISO 可直接显示）：`kernel/assets/{sequoia_4k,ios18_silk,sonoma_horizon,aurora_borealis,album_sequoia_nocturne}.jpg`
  - 核心图形与外壳：`kernel/src/gfx/{jpeg,wallpaper,fb,ttf,icons,ui,plugin,desktop,player}.rs`、`kernel/src/main.rs`、`kernel-aarch64/src/{ui,apps_ui}.rs`
  - 构建/验证与文档：`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md` 及版本常量同步至 `61.0.0` / `26M6100`
- **变更摘要**：
  - **4K 工作室摄影壁纸与专辑封面内嵌（`kernel/assets/*.jpg`、`wallpaper.rs`、`build-images.sh`）**：彻底替换原有的 `480×270` `triangle_wave` 程序化宏块壁纸与 `ffmpeg testsrc2` 彩虹条封面，内嵌 5 张无水印原创工作室 Baseline SOF0 (`FF C0`, 零 `FF C2`) JPEG（`sequoia_4k.jpg` `3840×2160`、`ios18_silk.jpg`/`sonoma_horizon.jpg`/`aurora_borealis.jpg` `1280×800`、`album_sequoia_nocturne.jpg` `320×320`）；兼容 0-盘 `wmos.iso` VMware Live 启动；`jpeg.rs` 跳过不可见 MCU 行的 `idct_8x8` 提升 4K 解码效率；旧 BMP/PNG 生成器升级为纯整数三次 Hermite 噪声 + 4×4 Bayer 抖动（`320×200`）；`music.mp3` APIC 封面切换为 `album_sequoia_nocturne.jpg` 与 `"WMOS Studio Originals"` 元数据。
  - **真 `n=4` 超椭圆 Squircle、两遍液态玻璃与 4×4 AA 基元（`fb.rs`、`ttf.rs`）**：`draw_rounded_rect_outline_alpha` 改为 4×4 超采样 AA 圆环（消除 `corner_inset` 锯齿）；新增 `i128` `squircle_corner_cov_4x4`、`fill_squircle_alpha`、`fill_squircle_gradient_v`、`draw_squircle_rim_aa`、`draw_capsule_aa`、`draw_circle_radial_aa`、`draw_ring_aa` 与 `draw_str_shadowed_soft`；`draw_glass_panel` 升级为两遍可分离模糊（`br=5` → `br=3`）+ `+12%` 整数色彩饱和度提升（Vibrancy）+ 柔和高光；`draw_soft_shadow` 扩至 6 层阴影；`ttf.rs` 新增 `text_width_px` 与 `draw_str_shadowed` 并对齐中英文回退基线。
  - **商用图标、窗口边框、高精度光标与去黑框浮字（`icons.rs`、`ui.rs`、`plugin.rs`、`desktop.rs`、`player.rs`、`kernel-aarch64`）**：全面升级 `draw_squircle_base` 与 13 枚 Dock/桌面图标（Finder S 型曲线与 AA 微笑、Terminal/Monitor AA 描绘、Notes 缝线与铅笔、Calculator 渐变键帽、Paint 3D 颜料滴、App Store 叠层 AA `A`、Settings 12 齿 AA 齿轮、IoT 暖光窗、Media AA 镜头环、Calendar TTF 日期、Photos 八瓣风车花）与菜单栏 AA 微图标；窗口升级 `radius=12`、更深柔和阴影、径向渐变红黄绿灯、TTF 居中标题与 `16×22` 带阴影抗锯齿指针；macOS/iPadOS/iOS 菜单栏/Dock/组件/搜索栏大幅减弱生硬白框，移除 iOS SpringBoard 图标文字黑底胶囊与压角绿点，改为双层柔阴影浮字；ARM64 桌面同步升级 4×4 Bayer 抖动天空、平滑山脊与柔和 Dock 玻璃边框。
  - **自检、首轮截图精修与版本**：新增 `[wmos] visual_v61 selftest ok art_4k=ok squircle=ok` 并在 `scripts/verify-qemu.sh` 断言；基于首轮 CI 截图审查升级 `draw_wifi_icon` 为 `4×4` 同心圆弧 AA 图标、将 iPadOS 台前调度分屏按钮改为磨砂强调玻璃胶囊、增大 Dock 与底部 Home 条呼吸间距（`IPADOS_DOCK_AREA_H=82`）、优化 Media 侧栏格式徽章垂直居中与 `投送` 右边距、柔和接力通知玻璃，并在 `browser.rs` `load_http_url()` 增加单次自动 TCP 重试以消除偶发网络抖动；全栈版本升至 `61.0.0` / `26M6100`。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`SH_CR_TOTAL=0`、`STALE_COUNT=0`、`EMBEDDED_PY_OK=6`、`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`215` 个 Rust 文件 / `212839` 行，`f32/f64=0`）。
  - GitHub Actions 8 阶段双架构 CI（Run [#50713797550](https://github.com/wmsir/wmos/actions/runs/50713797550)）：**`success`**（`14m02s`）！全部阶段通过 `[wmos] visual_v61 selftest ok art_4k=ok squircle=ok`、`sequoia_4k.jpg (1920x1080 src=3840x2160 JPEG)`、`music.mp3 ... cover=true`、`[wmos] chrome canvas ok w=200 h=100 ops=2`、Stage `[6d/6]` 上游 Alpine Linux `6.12` MicroVM 冷启动（`exits=94577`、`linux_banner=true`、`shm_zc=true`）与 `[wmos-arm64] boot ok (v61.0.0)`。
  - 5 屏 `v60` vs `v61` 并排视觉审查（`boot-preview-v61.png` / `ipados-preview-v61.png` / `ios-preview-v61.png` / `kiosk-preview-v61.png` / `arm64-preview-v61.png`）：**`VERDICT: SHIP`**（`5/5 PASS`）。

---

## [v60.0.0] - 2026-12-20 (Real Upstream Linux `bzImage` Live Boot + Zero-Copy PMM `WMFB`/`WMIN` + Live Linux Console)

- **变更类型**：`feat` / `arch` / `gfx` / `shell` / `ci` / `docs`
- **改动文件**：
  - 新增：`kernel/src/arch/microvm_io.rs`
  - 核心修改：`kernel/src/arch/{mod,vmx_hw,linux_boot,microvm_dev,chrome_microvm}.rs`、`kernel/src/gfx/browser.rs`、`kernel/src/{main,shell}.rs`、`scripts/verify-qemu.sh`
  - 版本与文档同步：`kernel/src/{arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,installer,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{apps_ui,main,vfs}.rs`、`scripts/build-images.sh`、`docs/{DESIGN,CHANGELOG,LINUX_CHROME_MICROVM}.md`、`README.md`
- **变更摘要**：
  - **MicroVM 芯片组、MSR、CPUID、LAPIC 与 MMIO 指令解码（`microvm_io.rs`）**：实现 `GuestMsrBank`（隐藏 `SVME` 位）、`sanitize_cpuid()`、`VirtualChipset`（PIC/PIT/Port `0x61`/CMOS RTC/PCI stub/复位）、`VirtualLapic`（`0xFEE0_0000`）与纯整数 x86-64 `MOV`/`MOVZX` 解码器 `decode_mmio_insn()`，输出 `[wmos] microvm_io selftest ok msr=ok cpuid=ok chipset=ok lapic=ok mmio_dec=ok`。
  - **零拷贝 EPT/NPT 外部帧映射与单步 VM-Exit 引擎（`vmx_hw.rs`）**：升级 `HwMicroVm::{new_with_config, step_once, guest_cr3, sync_guest_msr, inject_external_irq}`、`HwGuestMemory::{map_external_frames, walk_guest_pt, read_guest_va, write_guest_va}` 与 `HwVmExit::{IoString, Rdmsr, Wrmsr, NpfOrEpt}`；自检直写 `0xE000_0000` 校验 `shm_zc=true`；公开 `cpuid_raw()` 供编排器复用。
  - **PMM 零拷贝 `WMFB`/`WMIN` 与分页 VirtIO 队列（`microvm_dev.rs`、`linux_boot.rs`）**：`ChromeMicroVmSurface::new_pmm_backed()`、`VirtualUart16550::flush_pending()` 与 `GuestMemoryAccess` + `VirtioMmioDevice::{process_blk_queue_mem, process_net_tx_mem}`；`linux_boot.rs` 扩展 `BzImageInfo::{pref_address, init_size, xloadflags}`、`GUEST_TSS_GPA` 与零冲突 `compute_initrd_gpa()`。
  - **真实上游 Linux `bzImage` 直启与宿主中断抢占（`chrome_microvm.rs`、`vmx_hw.rs`、`microvm_io.rs`、`linux_boot.rs`、`browser.rs`、`shell.rs`）**：`ChromeMicroVmRuntime` 优先分配 PMM 零拷贝表面，`boot_linux_bzimage()` 在移出 IRQ 禁断自旋锁（保持宿主 `IF=1`）后运行 `run_linux_vm_loop()`；开启 AMD `SVM_INT3_INTR` / Intel `PIN_EXT_INTR_EXITING` 硬件外部中断抢占（`HwVmExit::ExternalInterrupt`），结合 8259A PIC ICW1–ICW4 状态机（`is_irq_unmasked(0)`）实现零 spurious IRQ 的实时 100 Hz 时钟中断注入，并加入 `lpj=1000000 reboot=k` 命令行参数（上限 `250_000` exits / `2000` PIT ticks ≈ 20 s / `2500` ext IRQs），输出 `[wmos] linux_microvm boot start/done`；Browser `Linux` 模式新增 **`ZC-SHM`** 徽章与 `frame_seq == 0` 时的实时深色 Linux 启动控制台视图；`microvm status/test` 同步显示 `io` 与 `shm_zc`。
  - **自检、版本与 Stage `[6d/6]` 上游 Alpine `vmlinuz-virt` 实机验收**：保留 `h11_v59` 并新增 `[wmos] h12_v60 selftest ok microvm_io=ok shm_zc=ok linux_boot=ok`；全栈版本升至 `60.0.0` / `26M6000`；`scripts/verify-qemu.sh` Stage `[6d/6]` 下载真实 Alpine Linux `v3.21` `vmlinuz-virt` + 构建迷你 `initramfs.cpio.gz` 装入 48 MiB FAT32 磁盘，以 `-m 512M` 引导并自动发送 `microvm boot`，强制断言 `shm_zc=true`、`linux_microvm boot start/done` 与真实 **`Linux version `** 输出。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`SH_CR_TOTAL=0`、`EMBEDDED_PY_OK=6`、`STALE_COUNT=0`、`wmos_redteam_audit.py` **`OVERALL VERDICT: PASS`**（`215` 个 Rust 文件 / `211823` 行，`f32/f64=0`）。
  - GitHub Actions 8 阶段双架构 CI（Run [#50612670399](https://github.com/wmsir/wmos/actions/runs/50612670399)）：**`success`**！Stage `[6d/6]` 在 WMOS 自身硬件 AMD-V SVM 超管内实机完整冷启动 `11.7 MB` 真实上游 **Alpine Linux `6.12.115-0-virt`** 内核（`exits=94617`、`uart_bytes=14223`、`shm_zc=true`、注册两台 VirtIO-MMIO `0xd0000000`/`0xd0001000`、完成 `rodata_test` 与 `Freeing unused kernel image` 并抵达 `Run /init as init process`，以 `reason=guest-reboot` 干净退出，零 PANIC / 零 EXCEPTION）。
  - 5 屏 CI 截图视觉审查（`boot-preview-v60.png` / `ipados-preview-v60.png` / `ios-preview-v60.png` / `kiosk-preview-v60.png` / `arm64-preview-v60.png`）：**`VERDICT: SHIP`**。

---

## [v59.0.0] - 2026-12-20 (Real Hardware VT-x / AMD-V Linux Chrome MicroVM + VirtIO-MMIO + Offline Guest Bridge)

- **变更类型**：`feat` / `arch` / `gfx` / `shell` / `tools` / `ci` / `docs`
- **改动文件**：
  - 新增：`kernel/src/arch/{vmx_hw,linux_boot,microvm_dev,chrome_microvm}.rs`、`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`、`docs/LINUX_CHROME_MICROVM.md`
  - 核心修改：`kernel/src/arch/mod.rs`、`kernel/src/gfx/{browser,desktop,winsrv}.rs`、`kernel/src/user/elf.rs`、`kernel/src/{main,shell}.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`
  - 版本与文档同步：`kernel/src/{arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/codec,gfx/kiosk,gfx/plugin,installer,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{apps_ui,main,vfs}.rs`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **WindowServer 焦点释放根治修复（`winsrv.rs`、`elf.rs`、`desktop.rs`）**：新增 `winsrv::unfocus_by_pid(pid)` 与 `winsrv::unfocus_all()`，在 Ring-3 GUI 进程退出后立即释放窗口键盘焦点并在 `Desktop::focus_window()` 切换原生窗口时同步取消 Ring-3 窗口聚焦，彻底消除 `gui_demo` 退出后在 Toast 过期时劫持全部键盘输入的偶发死锁。
  - **真实硬件 VT-x / AMD-V 超管引擎（`vmx_hw.rs`）**：安全探测 Intel VT-x/EPT 与 AMD-V SVM/NPT（`probe_hw_virt()`），基于 PMM 分配隔离客户机内存并按需构建 4 级 EPT/NPT；通过 `global_asm!` 跳板 `wmos_vmx_run`/`wmos_svm_run` 执行真实 `VMLAUNCH`/`VMRESUME` 与 `VMRUN`（`EFER.SVME`、`VM_HSAVE_PA`、`IOPM_BASE_PA`、`NRIP` 回退长度、`Drop` 完整恢复），输出 `[wmos] hw_microvm ok backend=... hw_exec=... exits=... guest_out=...`。
  - **Linux `bzImage` 启动器与 VirtIO MicroVM 设备（`linux_boot.rs`、`microvm_dev.rs`）**：解析真实 `bzImage`（`0xAA55` / `"HdrS"` / 协议 `>= 0x0206`）、构造 E820 `boot_params`（`0x7000`）、GDT（`0x6000`）与 4 GiB 2 MiB 大页恒等页表（`0x9000`）；实现 `VirtualUart16550`（`0x3F8`）、VirtIO-MMIO v2 Blk/Net（`0xD000_0000`/`0xD000_1000`）与共享内存 Chrome 帧缓冲/SPSC 输入环协议（`WMFB` @ `0xE000_0000`、`WMIN` @ `0xE100_0000`）。
  - **端到端编排器、Browser `Linux` 模式与 `microvm` 命令（`chrome_microvm.rs`、`browser.rs`、`desktop.rs`、`shell.rs`）**：`ChromeMicroVmRuntime` 自动探测 `/disk/linux/` 与 `/usb/linux/` 离线资产，提供 `boot_linux_bzimage_from_vfs()` 与 `run_hw_microvm_chrome_demo(url)`（`320×200` `WMFB` 演示帧 + `WMIN` URL 邮箱回环）；Browser 工具栏 `Aa` 旁新增 **`Linux`** 切换按钮与 **`Start MicroVM`/`Demo Frame`** 按钮，直通地址栏/鼠标/滚轮/键盘事件；Shell 新增 `microvm` 命令（`status`/`test`/`chrome [url]`/`boot`，总命令数 `284 -> 285`）与 `chrome linux [url]` 别名。
  - **离线 Guest 守护进程、构建器与指南（`tools/wmos_chrome_microvm_guest.c`、`tools/wmos_build_linux_chrome_disk.sh`、`docs/LINUX_CHROME_MICROVM.md`）**：纯整数 C99 守护进程与离线磁盘构建脚本接入 `scripts/build-images.sh` 校验及 `dist/wmos-pc-installer-kit.tar.gz`。
  - **启动自检与 Stage `[6d/6]` 实机硬件虚拟化验收**：`main.rs` 输出 `[wmos] chrome_microvm selftest ok ...` 与 `[wmos] h11_v59 selftest ok vmx_hw=ok linux_boot=ok microvm_dev=ok chrome_shm=ok`；`scripts/verify-qemu.sh` 在 UEFI Boot #1 执行 `microvm status`/`test`/`chrome https://qq.com/` 并新增阶段 **`[6d/6]` Real Hardware VT-x / AMD-V MicroVM Live Execution Boot**（`-enable-kvm -cpu host` 或 TCG `-cpu max,+svm`），强制断言 `hw_exec=true` 与 `HELLO_FROM_HW_MICROVM`；全栈版本升至 `59.0.0` / `26M5900`。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`（`CARGO_TARGET_DIR=C:\Temp\wmos_v59_int`）：**`X64_RC=0 X64_WARN=0`**。
  - Guest 守护进程编译与自检（`gcc -std=c99 -O2 -Wall -Wextra -Werror tools/wmos_chrome_microvm_guest.c`）：**`WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB seq=2 events=7 url=https://qq.com/`**（`GUEST_RC=0`）。
  - 脚本与静态检查：`SH_CR_TOTAL=0`（`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`tools/wmos_build_linux_chrome_disk.sh` 均纯 LF）、`EMBEDDED_PY_OK=5`、`STALE_COUNT=0`（活跃代码与脚本无残留 `58.0.0`/`26M5800`）。
  - `python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**（`214` 个 Rust 文件 / `208864` 行，`f32/f64=0`，`Forbidden markers=0`，`Production leaks=0`，`15/15` 协议解析器 PASS）。
  - GitHub Actions 8 阶段双架构 CI（含 Stage `[6d/6]` 实机 AMD-V SVM `VMRUN` + 4 级 NPT 执行，Run [#50604177823](https://github.com/wmsir/wmos/actions/runs/50604177823)）：**`success`**（`[wmos] hw_microvm ok backend=amd-svm hw_exec=true exits=25 guest_out=HELLO_FROM_HW_MICROVM`、`h11_v59 selftest ok`）。
  - 5 屏 CI 截图视觉审查（`boot-preview-v59.png` / `ipados-preview-v59.png` / `ios-preview-v59.png` / `kiosk-preview-v59.png` / `arm64-preview-v59.png`）：**`VERDICT: SHIP`**。

---

## [v58.0.0] - 2026-12-20 (Out-of-the-Box VMware & Bare-Metal Auto-Networking + Full RFC 5246/5288 TLS 1.2 Fallback)

- **变更类型**：`feat` / `fix` / `drivers` / `net` / `crypto` / `shell` / `ci` / `docs`
- **改动文件**：
  - 新增：`kernel/src/drivers/pcnet.rs`
  - 核心修改：`kernel/src/drivers/{pci,e1000,mod,nic}.rs`、`kernel/src/crypto/p256.rs`、`kernel/src/net/{mod,tls}.rs`、`kernel/src/{main,shell,installer}.rs`、`scripts/verify-qemu.sh`
  - 版本与文档同步：`kernel/src/{arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{apps_ui,main,vfs}.rs`、`scripts/build-images.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **PCI I/O + Bus Master 与 Intel `e1000`/`e1000e` 硬件加固**：新增 `pci::enable_io_and_bus_master`（`0x0005`）；修复 `e1000::read_eeprom_word`（经典 `8254x` `addr << 8`/bit 4 vs `e1000e` `addr << 2`/bit 1）；新增 `is_e1000e_device`、`encode_ral_rah`（置位 `RAH0.AV = 1 << 31`）与 `e1000_hw_selftest()`，并在 `e1000::init()` 显式回写 `RAL0`/`RAH0`。
  - **AMD PCnet-PCI II (`vlance`, `0x1022:0x2000`/`0x2001`) 真驱动**：新增 32-bit DWIO (`SWSTYLE = 2`, `BCR20 = 0x0102`) 轮询驱动 `kernel/src/drivers/pcnet.rs`（16 项 RX/TX 描述符、`< 4 GiB` DMA 页校验、FCS 剥离、最小 `60` B 补齐、`pcnet_layout_selftest()`），接入 `NicKind::Pcnet` 并输出 `[wmos] pcnet ok mac=...`。
  - **开机自动 DHCP、部分 `DHCPACK` 合并与自愈 DNS**：`parse_dhcp_reply` 去除硬编码 `10.0.2.2`/`10.0.2.3`；新增 `merge_dhcp_lease` 与 `dhcp_parse_and_merge_selftest()`；`dhcp_acquire_ex` 在 `DISCOVER`/`REQUEST` 均携带 Option 55（`1,3,6,15`），支持重试、`DHCPNAK` 拦截、Gratuitous ARP 与 `IF=0` 有界自旋保护；`main.rs` 在 `pit::init()` 与 `smp::init()` 后的 `sti()` 窗口（抢占关闭）运行 `dhcp_acquire_boot()`（`2 × 80` ticks = 最长 `1.6s`），输出 `[wmos] auto_dhcp ok ip=...`（或 `fallback`）与 `[wmos] net ok ip=...`；`dns_resolve()` 新增 `223.5.5.5` 备选并支持未绑定时自动补做一次 `dhcp_acquire_boot()` 重试。
  - **完整 RFC 5246/5288/7905/8422 TLS 1.2 握手回退与 P-256 ECDHE**：`p256.rs` 新增纯整数 `ecdh_public_key`/`ecdh_shared_secret`；`tls.rs` 扩展 TLS 1.3 + TLS 1.2 双协议协商（`0xC02F`/`0xC02B`/`0xCCA8`/`0xCCA9`、X25519+P-256、Extended Master Secret、`P_SHA256` PRF、AES-128-GCM 显式 nonce 与 ChaCha20-Poly1305 XOR nonce、Alert 70 自动纯 TLS 1.2 重连），全面支持 `https://qq.com/`、`https://www.baidu.com/` 等仅支持 TLS 1.2 的公网站点；在 `verify-qemu.sh` 新增真实 OpenSSL 纯 TLS 1.2 服务端（`:18446`）实机握手与 HTTPS GET 验收。
  - **自检、命令与 QEMU 真机 PCnet32 + TLS 1.2 验证**：`main.rs` 新增 `[wmos] h10_v58 selftest ok auto_dhcp=ok e1000_hw=ok pcnet=ok tls12=ok`；`shell.rs` 新增 `netauto` 命令与 `man netauto`（总命令数 `283 -> 284`）；`scripts/verify-qemu.sh` 在 UEFI Boot #1 断言 `h10_v58`/`auto_dhcp`/`tls12 handshake ok`/`curl https://wmos.test:18446/tls12`/`netauto`，并新增阶段 **`[6c/6]` VMware PCnet32 + Boot Auto-DHCP + live `ping -c 1 10.0.2.2`** 实机测试；全栈版本升至 `58.0.0` / `26M5800`。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`SH_CR_TOTAL=0`；`python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**（210 个 Rust 文件 / 203,492 行）。
  - GitHub Actions 8 阶段双架构 CI Run [#50596900533](https://github.com/wmsir/wmos/actions/runs/50596900533)：**首推一次全绿通过（`success`）**（`[wmos] auto_dhcp ok ip=10.0.2.15`、阶段 `[6c/6]` 真实 `-device pcnet` 自动 DHCP + `ping 10.0.2.2 ok`、真实 OpenSSL 纯 TLS 1.2 服务器 `:18446` 实机握手 `TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 ems=true proto=TLS 1.2` -> `status=200`、`netauto ok ... tls12=ok selftest=true`）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v57.0.0] - 2026-12-20 (Image Open & Edit Studio across Paint, Media Player, Finder, and Shell)

- **变更类型**：`feat` / `gfx` / `shell` / `ci` / `docs`
- **改动文件**：
  - 新增：`kernel/src/gfx/image_editor.rs`
  - 集成与版本同步：`kernel/src/gfx/{mod,apps,desktop,player,browser,codec,kiosk,plugin}.rs`、`kernel/src/{main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{apps_ui,main,vfs}.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **纯整数图片打开与编辑工作室（`kernel/src/gfx/image_editor.rs`）**：支持打开 `.jpg/.jpeg/.png/.gif/.bmp/.tga/.ppm`（经 `wallpaper::decode_image`）及 `.webp`/渐进 JPEG（经 `media::decode_path(path, 1)` 回退），超 `640×480` 纯整数双线性等比降采样；内置 `Open` 图片选择器（`Ctrl+O`）、12 色调色板与实时色块、`1px/3px/6px` 画笔、8 种工具（`Brush`/`Eraser`/`Line`/`Rect`/`Circle`/`Fill`/`Crop`/`Eyedropper`，拖拽实时预览、释放提交、非递归 BFS 填充、最小 `8×8` 裁剪）、几何变换与滤镜（`Rot90`/`FlipH`/`FlipV`/`Br+`/`Br-`/`Con+`/`Gray`/`Sepia`/`Inv`/`Blur`/`Sharp`）、`Fit`/`100%`/`200%` 缩放平移、12 步撤销/重做（`Ctrl+Z`/`Ctrl+Y`）、底部状态栏以及 PNG/BMP 导出与 `SetBG` 壁纸设置。
  - **四大入口打通**：升级 Dock `Paint`（`wins[5]` 默认 `620×460`，接入键盘/鼠标释放/滚轮与 `PaintAction`）、`Media Player` 图片顶栏 `Edit`/`编辑` 按钮与 `E` 键（`PlayerAction::EditImage`）、`Finder` 图片预览栏 `Edit`/`编辑` 按钮（`FilesAction::EditImage`），以及 Shell `imgedit`（别名 `paint`，支持 `imgedit selftest`、`imgedit <path>` 与无参启动，`ShellAction::EditImage`，总计 `283` 条命令）。
  - **启动自检、版本号与串口校验**：`kernel/src/main.rs` 断言并打印 `[wmos] h9_v57 selftest ok imgedit=ok`；`scripts/verify-qemu.sh` 在 UEFI Boot #1 增发 `imgedit selftest`、`imgedit /home/wmos/Pictures/sequoia_4k.jpg` 与 `focus_terminal()` 并校验全部 4 个 `imgedit`/`h9_v57` 标记；全栈版本升至 `57.0.0` / `26M5700`。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`SH_CR_TOTAL=0`；`STALE_COUNT=0`；`python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**（209 个 Rust 文件 / 201,185 行）。
  - GitHub Actions 8 阶段双架构 CI Run [#50558318082](https://github.com/wmsir/wmos/actions/runs/50558318082)：**首推一次全绿通过（`success`）**（`[wmos] h9_v57 selftest ok imgedit=ok`、`[wmos] imgedit selftest ok open=ok tools=ok filters=ok transform=ok crop=ok undo=ok save_png=ok`、`[wmos] imgedit open path=/home/wmos/Pictures/sequoia_4k.jpg w=640 h=360`）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v56.0.0] - 2026-12-20 (Finale: ELF64 Dyn TLS/RELRO, Git VCS CLI, HW v2, launchd, eBPF, Compositor v2/VNC, Multimodal AI & Enterprise Ops)

- **变更类型**：`feat` / `arch` / `drivers` / `task` / `gfx` / `net` / `user` / `tools` / `ci` / `docs`
- **改动文件**：
  - Wave-4 交付（H8-1 ~ H8-6，均新增）：`kernel/src/user/elf_dyn_tls.rs`、`user/oss_vcs_git.c`、`kernel/src/drivers/hw_peripherals_v2.rs`、`kernel/src/task/launchd.rs`、`kernel/src/arch/ebpf.rs`、`kernel/src/gfx/compositor_v2.rs`、`kernel/src/net/vnc_rfb.rs`、`kernel/src/user/ai_multimodal.rs`、`tools/wmos_enterprise_ops.py`、`docs/BEYOND_V56_PHYSICAL_FRONTIER.md`
  - 模块注册、开机自检、Ring-3 POSIX 目录系统调用、8 条新 x86_64 Shell 命令（`dyntls`/`hwv2`/`launchd`/`ebpf`/`compv2`/`vnc`/`multimodal`/`gittest`，总计 `282` 条命令，`sw_vers` `56.0.0` / `26M5600`）、CI 工作流与全栈版本号同步：`kernel/src/{main,shell,installer,arch/mod,arch/crash,arch/syscall,drivers/mod,drivers/virtio_gpu,fs/procfs,gfx/mod,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/mod,net/httpd,net/superdev,ota/ab,pkg/mod,task/mod,user/mod}.rs`、`kernel-aarch64/src/{apps_ui,main,vfs}.rs`、`.github/workflows/build.yml`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **ELF64 动态 TLS/RELRO 与 Git 兼容 SHA-256 VCS CLI（`kernel/src/user/elf_dyn_tls.rs`、`user/oss_vcs_git.c`、`dyntls`/`gittest`）**：纯整数实现 Variant-II TLS（`PT_TLS`）、Full RELRO（`PT_GNU_RELRO`）、`DT_INIT_ARRAY`/`DT_FINI_ARRAY` 与 Lazy PLT 符号解析；`user/oss_vcs_git.c`（ISO C99、零浮点）实现 SHA-256 对象库（`zlib` stored block + Adler-32、`init`/`hash-object`/`write-tree`/`commit-tree`/`log`/`diff`/`branch`/`checkout`），交叉编译为 `dist/wmos_git.elf` 并打入 `iso_root/bin/wmos_git.elf` 与 `wmos.img` `::/bin/wmos_git.elf`（输出 `WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok`）。
  - **Ring-3 POSIX 目录系统调用审计与修复（`kernel/src/arch/syscall.rs`）**：审计发现 `oss_vcs_git.c` 调用 `mkdir`/`rmdir`/`opendir`/`readdir`/`closedir`，此前 `syscall.rs` 缺失 `SYS_MKDIR`/`SYS_MKDIRAT`/`SYS_RMDIR`/`SYS_GETDENTS64` 且 `open` 无法打开目录 FD；现补齐 `SYS_MKDIR`（`83`）、`SYS_RMDIR`（`84`）、`SYS_GETDENTS64`（`217`）、`SYS_MKDIRAT`（`258`）、`SYS_UNLINKAT` 的 `AT_REMOVEDIR`（`0x200`）分支、`O_DIRECTORY`（`0x10000`）、`OpenFileKind::Dir`（支持 `open`/`fstat`/`getdents64`/`read->EISDIR`/`poll`）及 `EEXIST`/`ENOTDIR`/`EISDIR`/`ENOTEMPTY`，确保 `oss_vcs_git.c` 在宿主 Linux 与 WMOS Ring-3 QEMU 双端原样运行。
  - **硬件外设 v2、`launchd` 服务守护与 64 位 eBPF（`kernel/src/drivers/hw_peripherals_v2.rs`、`kernel/src/task/launchd.rs`、`kernel/src/arch/ebpf.rs`、`hwv2`/`launchd`/`ebpf`）**：纯整数集成 UAC2 异步音频、PCIe SR-IOV、BLE GATT 服务端与 NVMe SMART 健康监测；`launchd` 依赖 DAG、socket 激活、看门狗与退避重启；8 字节 eBPF 静态验证器、11 寄存器纯整数 VM 与 Kprobe 火焰图分析器。
  - **合成器 v2、VNC RFB 3.8 服务端与端侧多模态 AI（`kernel/src/gfx/compositor_v2.rs`、`kernel/src/net/vnc_rfb.rs`、`kernel/src/user/ai_multimodal.rs`、`compv2`/`vnc`/`multimodal`）**：纯整数 Display-P3 ↔ sRGB、次像素 FIR 抗锯齿、三次 Bézier 2D 路径引擎与 BSP 平铺窗口管理；RFC 6143 `RFB 003.008`（DES-ECB 认证与 RRE/CopyRect 编码）；`VisionEncoderInt8`、本地 RAG top-k 检索与确定性 JSON 文法受限解码。
  - **企业灰度运维、合规证据包与超越 `v56` 物理边界（`tools/wmos_enterprise_ops.py`、`docs/BEYOND_V56_PHYSICAL_FRONTIER.md`）**：新增确定性 `CANARY_1 -> EARLY_10 -> BROAD_50 -> GA_100` 灰度编排与 Ed25519 + HMAC-SHA256 可复现 SOC2/ISO27001 证据包工具（`scripts/build-images.sh` 执行 `--self-test`，`.github/workflows/build.yml` 纳入 `py_compile`/`--self-test`/`bundle-compliance`/`verify-bundle` 并上传 `dist/wmos-compliance-bundle.tar.gz`），同步发布超越 `v56.0.0` 的 5 项非软件物理世界边界文档。
  - **开机自检与串口校验契约联动**：`kernel/src/main.rs` 在 `h7_v55` 后断言并打印 `[wmos] h8_v56 selftest ok dyntls=ok hwv2=ok launchd=ok ebpf=ok compv2=ok vnc=ok multimodal=ok`；`scripts/verify-qemu.sh` 在 UEFI Boot #1 增发 `dyntls`/`hwv2`/`launchd`/`ebpf`/`compv2`/`vnc`/`multimodal`/`gittest`（`timeout=30.0`）并断言全部串口标记与 `WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok`；全栈版本升至 `56.0.0` / `26M5600`。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok`；`WMOS_ENTERPRISE_OPS_SELFTEST_PASS`；`SH_CR_TOTAL=0`；`python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**（208 个 Rust 文件 / 198,876 行）。
  - GitHub Actions 8 阶段双架构 CI Run [#50553330206](https://github.com/wmsir/wmos/actions/runs/50553330206)：**全绿通过（`success`）**（`h8_v56 selftest ok dyntls=ok hwv2=ok launchd=ok ebpf=ok compv2=ok vnc=ok multimodal=ok`、`WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok`、`gittest ok exit=0 pid=223`、`wmos-compliance-bundle.tar.gz` 22,035 B 验签通过）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v55.0.0] - 2026-12-20 (ARM64 EL0 Live Runtime, Productivity Suite, OCI v1.1 Containers, WebRTC Stack & LTP Stress/Bench Suite)

- **变更类型**：`feat` / `aarch64` / `gfx` / `user` / `net` / `tools` / `ci` / `docs`
- **改动文件**：
  - H7-1 / H7-2 / H7-3 / H7-4 交付（均新增）：`kernel-aarch64/src/el0_live.rs`、`kernel/src/gfx/productivity.rs`、`kernel/src/user/oci_runtime.rs`、`kernel/src/net/webrtc.rs`、`user/oss_ltp_stress.c`、`tools/wmos_bench_suite.py`
  - 模块注册、开机自检、4 条新 x86_64 Shell 命令（`productivity`/`oci`/`webrtc`/`ltpstress`，总计 `274` 条命令，`sw_vers` `55.0.0` / `26M5500`）、1 条新 ARM64 Shell 命令（`el0live`）、CI 工作流与全栈版本号同步：`kernel/src/{main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/mod,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/mod,net/httpd,net/superdev,ota/ab,pkg/mod,user/mod}.rs`、`kernel-aarch64/src/{apps_ui,main,vfs}.rs`、`.github/workflows/build.yml`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **ARM64 EL0 实时执行运行时与 `wmos-core` 统一服务（`kernel-aarch64/src/el0_live.rs`、`kernel-aarch64/src/main.rs`、`el0live`）**：串联 `wmos_core::tar_vfs`（USTAR 解包）、`wmos_core::elf_header::parse_elf64_with_policy` 与原生 `el0_user::parse_aarch64_elf`（严格 W^X 与 `EM_AARCH64` 双重校验）、4 级 `Arm64AddressSpace` RX/RW 页映射与解码执行的 `MOVZ`/`MOVK`/`NOP`/`SVC #0` 系统调用循环（`SYS_GETPID`/`SYS_UNAME`/`SYS_BRK`/`SYS_WRITE`/`SYS_EXIT`），并校验 `wmos_core::net_proto` ARP/IPv4/ICMP/UDP 往返与篡改拒绝；ARM64 开机输出 `[wmos-arm64] el0_live selftest ok elf=ok svc=ok net=ok`，新增命令 `el0live` 输出 `[wmos-arm64] el0live ok selftest=true`。
  - **纯整数桌面生产力套件（`kernel/src/gfx/productivity.rs`、`productivity`）**：零浮点实现 PDF 1.4 写入与严格 `xref`/`startxref` 解析器、11 格式 Quick Look 通用预览探测器、无损 24-bit BMP 与帧间 XOR+RLE 录屏引擎（压缩节省 >70%）以及离线 16 kHz PCM MFCC/DTW 语音命令识别器（静音拒绝与变速/增益不变性）。
  - **OCI v1.1 容器引擎与 WebRTC 协议栈（`kernel/src/user/oci_runtime.rs`、`kernel/src/net/webrtc.rs`、`oci`/`webrtc`）**：实现 OCI v1.1 JSON 解析、基于 `wmos_core::tar_vfs` 的多层 overlayfs（copy-up、`.wh.` / `.wh..wh..opq` 白化、只读 rootfs 返回 `EACCES=-13` 与路径穿越拦截）与严格状态机；实现 STUN（RFC 5389/8489 `XOR-MAPPED-ADDRESS` 与 HMAC-SHA256 `MESSAGE-INTEGRITY-SHA256`）、ICE（RFC 8445 优先级排序与连通性状态机）、RFC 8832 DCEP `OPEN`/`ACK` 及 SRTP（ChaCha20-Poly1305 AEAD + 64 包防重放窗与 ROC 卷绕）。
  - **LTP 级 Ring-3 并发压测与 CI 基准回归追踪器（`user/oss_ltp_stress.c`、`tools/wmos_bench_suite.py`、`ltpstress`）**：纯 ISO C99 零浮点压测二进制经 baseline `x86-64-v1` `musl-gcc -static -no-pie` 交叉编译、ISA 校验、`strip` 后打包至 `iso_root/bin/oss_ltp_stress.elf` 与 `wmos.img` `::/bin/oss_ltp_stress.elf`（涵盖 4 进程 `fork()`+`pipe()` CoW 隔离、32 页 `mmap`/`mprotect`/`munmap` 零泄漏、16 次 `sigaction(SIGUSR1, SA_NODEFER)` 嵌套重入与 200 次 `CLOCK_MONOTONIC` 单调校验，核验与 `syscall.rs`/`signal.rs`/`vmm.rs` 兼容）；`tools/wmos_bench_suite.py` 基于真实 QEMU 串口日志与镜像体积生成 `dist/bench-report.{json,md}` 并支持基线回归阻断。
  - **开机自检、CI 与校验契约联动**：`kernel/src/main.rs` 在 `h6_v53` 后断言并打印 `[wmos] h7_v55 selftest ok productivity=ok oci=ok webrtc=ok`；`.github/workflows/build.yml` 将 `tools/wmos_bench_suite.py` 纳入 `py_compile`、`--self-test`（断言 `WMOS_BENCH_SUITE_SELFTEST_PASS`）与 `dist/bench-report.{json,md}` 工件上传；`scripts/verify-qemu.sh` 在 UEFI Boot #1 增发 `productivity`/`oci`/`webrtc`/`ltpstress`（`timeout=30.0`），在 ARM64 Boot #7 增发 `el0live`，Stage 8 追加 `wmos_bench_suite.py measure`；全栈版本升至 `55.0.0` / `26M5500`。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`WMOS_BENCH_SUITE_SELFTEST_PASS`；`SH_CR_TOTAL=0`；`python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**。
  - GitHub Actions 8 阶段双架构 CI Run [#50549793567](https://github.com/wmsir/wmos/actions/runs/50549793567)：**首推一次全绿通过（`success`）**（`h7_v55 selftest ok productivity=ok oci=ok webrtc=ok`、`WMOS_LTP_STRESS_PASS workers=4 vm_pages=32 sigs=16 iters=200 leaks=0`、`ltpstress ok exit=0 pid=241`、`[wmos-arm64] el0_live selftest ok elf=ok svc=ok net=ok`、`[wmos-arm64] el0live ok selftest=true`）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v54.0.0] - 2026-12-20 (Real Upstream SQLite3 Ring-3 Certification, Signed Online Package Repo & Safe Dual-Boot Resizer)

- **变更类型**：`feat` / `user` / `tools` / `ci` / `docs`
- **改动文件**：
  - H6-9 / H6-10 交付（均新增）：`user/oss_sqlite3_test.c`、`tools/wmos_pkg_repo.py`、`tools/wmos_dualboot_assistant.py`、`docs/COMMERCIAL_READINESS_V54.md`
  - SQLite3 交叉编译/打包、Shell 命令（`sqlite3test`，总计 `270` 条命令，`sw_vers` `54.0.0` / `26M5400`）、CI 工作流与全栈版本号同步：`kernel/src/{main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{apps_ui,main,vfs}.rs`、`.github/workflows/build.yml`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **真实上游 SQLite3 静态 Ring-3 认证（`user/oss_sqlite3_test.c`、`scripts/build-images.sh`、`sqlite3test`）**：纯 ISO C99（零浮点）直接链接官方上游 SQLite3 amalgamation（主源 `3470200` / 备源 `3490100`；`-DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_OMIT_SHARED_CACHE -DSQLITE_OMIT_WAL -DSQLITE_TEMP_STORE=3 -DSQLITE_DQS=0`），经 baseline `x86-64-v1` `musl-gcc -static -no-pie` 交叉编译、ISA 校验、`strip` 与宿主冒烟后打入 `iso_root/bin/sqlite3_cert.elf` 与 `wmos.img` `::/bin/sqlite3_cert.elf`（同步打印 FAT32 剩余空间）；测试覆盖 `:memory:` 与 `/tmp/wmos_sqlite3_cert.db`（只读/不可用自动回退 `:memory:`）、外键/唯一索引/CHECK 约束、`BEGIN`/`SAVEPOINT`/`ROLLBACK TO SAVEPOINT`/`RELEASE`/`COMMIT`/完整 `ROLLBACK`、参数化 `INNER JOIN`/`GROUP BY`/`SUM`/`COUNT` 及 `AFTER INSERT` 触发器审计日志。
  - **Ed25519 签名在线软件仓库与依赖解析器（`tools/wmos_pkg_repo.py`）**：纯 Python 3 标准库实现统一 `wapp`/`brew`/`apt` 签名仓库格式（RFC 8032 Ed25519、`WMOSWAPP` `.wapp` 打包与 SHA-256 校验、SemVer 区间、回溯依赖/冲突/环检测拓扑排序、增量 delta 同步及 HTTP 服务端点），提供 `init`/`publish`/`resolve`/`serve`/`--self-test`。
  - **安全无损双系统分区重调与商业化就绪度审计（`tools/wmos_dualboot_assistant.py`、`docs/COMMERCIAL_READINESS_V54.md`）**：校验 Protective MBR 与主/备 GPT CRC32，探测 NTFS/ext4/FAT16/FAT32 ESP，1 MiB 对齐规划且保留 `>= 20%` 宿主机余量（否则抛出 `UnsafeShrinkError`），修改前生成 SHA-256 封存回滚包并支持无损写入 Limine/UEFI 与一键字节级还原；同步合入中英双语七维度商业化就绪度审计报告（基线注明为 `v50.0.0` `9a50d81` / CI `#50523870066`）。
  - **CI 与校验契约联动**：`.github/workflows/build.yml` 增装 `unzip`，将 `tools/wmos_pkg_repo.py` 与 `tools/wmos_dualboot_assistant.py` 纳入 `py_compile` 并断言 `WMOS_PKG_REPO_SELFTEST_PASS` / `WMOS_DUALBOOT_ASSISTANT_SELFTEST_PASS`；`scripts/verify-qemu.sh` 在 UEFI Boot #1 增发 `sqlite3test`（`timeout=30.0`）并断言 `SQLITE3_OSS_PASS`、`rows=3 total=900 acid=ok trigger=ok` 与 `[wmos] sqlite3test ok exit=0`；全栈版本升至 `54.0.0` / `26M5400`。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`WMOS_PKG_REPO_SELFTEST_PASS` / `WMOS_DUALBOOT_ASSISTANT_SELFTEST_PASS`；`SH_CR_TOTAL=0`；`python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**。
  - GitHub Actions 8 阶段双架构 CI Run [#50547711754](https://github.com/wmsir/wmos/actions/runs/50547711754)：**首推一次全绿通过（`success`）**（`[wmos] user: SQLITE3_OSS_PASS version=3.47.2 rows=3 total=900 acid=ok trigger=ok`、`[wmos] sqlite3test ok exit=0 pid=181`）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v53.0.0] - 2026-12-20 (On-Device Q8_0 GGUF v3 LLM Engine, Compliant Agentic A11y OS & Bare-Metal Silicon/Power HAL)

- **变更类型**：`feat` / `user` / `sandbox` / `drivers` / `ci` / `docs`
- **改动文件**：
  - H6-7 / H6-8 交付（均新增）：`kernel/src/user/llm.rs`、`kernel/src/sandbox/agent_a11y.rs`、`kernel/src/drivers/silicon_hal.rs`
  - 模块注册、开机自检、3 条新 Shell 命令（`llm`/`agenta11y`/`siliconhal`，总计 `269` 条命令，`sw_vers` `53.0.0` / `26M5300`）与全栈版本号同步：`kernel/src/{user/mod,sandbox/mod,drivers/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{main,vfs,apps_ui}.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **端侧纯整数 Q8_0 GGUF v3 LLM 引擎（`user/llm.rs`、`llm`）**：零浮点实现 `parse_gguf_v3`/`build_gguf_v3` 容器解析与边界防御、34 字节 Q8_0 块量化与 `dot_q8_i16`、整数平方根与 `rmsnorm_q15`、256 项 Q15 `apply_rope_q15`、持久化 `KvCache` 的 `GroupedQueryAttention`、`SwiGluFfn`、字节回退 + BPE 分词器、`sample_greedy`/`sample_top_k` 与 `cosine_sim_q15` 语义排序；`llm_selftest()` 校验畸形 GGUF 拒绝与 6 步 KV 缓存逐位一致。
  - **透明可审计 Agentic 无障碍协议（`sandbox/agent_a11y.rs`、`agenta11y`）**：强制 `IS_AUTOMATED_INVARIANT = true`（拒绝伪造 `is_automated = false`）、显式 TCC 授权 `ConsentGrant`（缺权/撤销/过期均 fail-closed 返回 `TCC_CONSENT_DENIED`）、变更前 SHA-256 校验快照与一键回滚（覆盖 `A11yTree` 与文件映射）及防篡改 SHA-256 哈希链审计。
  - **裸机硅片驱动与移动电源 HAL（`drivers/silicon_hal.rs`、`siliconhal`）**：交付 4 KiB 粒度 `GttVramAllocator`（Intel/AMD/VirtIO fence 延迟回收）、SHA-256 校验 `S3SleepManager`（ACPI S3 挂起/恢复上下文）、深度 `0..=6` / `40_000 Mbps` `Usb4Topology` 路由与最深优先热拔出回收、`TouchGestureTracker`（Q8 捏合缩放/惯性阻尼）及 `AppNapManager`（墓碑冻结与 IPC 唤醒解冻）。
  - **开机自检与校验契约**：`kmain()` 在 `h6_v52` 之后执行三项自检并输出 `[wmos] h6_v53 selftest ok llm_q8=ok agent_a11y=ok silicon_hal=ok`；`scripts/verify-qemu.sh` 在 UEFI Boot #1 增发 `llm`/`agenta11y`/`siliconhal` 并断言全部 4 条 `v53.0.0` 标记。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**；`SH_CR_TOTAL=0`；`python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**。
  - GitHub Actions 8 阶段双架构 CI Run [#50545663673](https://github.com/wmsir/wmos/actions/runs/50545663673)：**首推一次全绿通过（`success`）**（`h6_v53 selftest ok llm_q8=ok agent_a11y=ok silicon_hal=ok`、`llm ok gguf_v3=ok q8_0_kv=ok bpe=ok selftest=true`、`agenta11y ok transparent=true tcc=ok rollback=ok selftest=true`、`siliconhal ok gtt_vram=ok acpi_s3=ok usb4=ok appnap=ok selftest=true`）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v52.0.0] - 2026-12-20 (Daily-Driver 4-App GUI Upgrade, Active-Window Keyboard/Wheel Routing Fixes, Linux ABI v2, Security Hardening, CoW FS & 10-Tool POSIX Suite)

- **变更类型**：`feat` / `fix` / `user` / `sandbox` / `fs` / `gfx` / `ci` / `docs`
- **改动文件**：
  - 5 路 Swarm 交付：`kernel/src/user/linux_abi_v2.rs`、`user/oss_unix_utils.c`、`kernel/src/sandbox/hardening.rs`、`kernel/src/fs/cowfs.rs`（均新增）、`kernel/src/gfx/{apps,player,browser}.rs`（升级）
  - 模块注册、桌面路由修复、开机自检与 5 条新 Shell 命令（`abiv2`/`hardening`/`cowfs`/`unixutils`/`dailyapps`，总计 `266` 条命令，`sw_vers` `52.0.0` / `26M5200`）：`kernel/src/{user/mod,sandbox/mod,fs/mod,main,shell,gfx/desktop,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/codec,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{main,vfs,apps_ui}.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG}.md`、`README.md`
- **变更摘要**：
  - **Linux ABI v2 & Ring-3 POSIX 核心工具集**：接入 `io_uring`、Netlink、作业控制、`xattr` 与 `dlopen`/Variant-II TLS（`abiv2`），交叉编译静态 x86-64-v1 `/disk/bin/oss_unix_utils.elf`（`unixutils` -> `WMOS_UNIX_UTILS_PASS tools=10 failed=0`）。
  - **安全加固与 CoW 文件系统**：接入强制安全门控、zRAM 压缩交换池、TPM 2.0 FDE、`dm-verity` Merkle 树与多核 RCU（`hardening`），以及 O(1) 克隆、快照回滚、双槽原子超级块与静默位翻转检测 CoW FS（`cowfs`）。
  - **日常主力桌面应用升级与焦点/滚轮修复**：合入 Browser（Omnibox/查找/书签/下载）、Media Player（倍速/SRT/模式/音量静音/导航）与 Document Editor（光标编辑/Markdown/查找/撤销重做/剪贴板/PDF 导出，`dailyapps`）；移除 `desktop.rs` 对激活 Browser (`vis[9]`) 与 Media Player (`vis[11]`) 的 `wants_keyboard()` 门控（并清理 `player.rs` 冗余 `kbd_focused`/`set_kbd_focused`/`wants_keyboard`），杜绝快捷键误抢焦点到终端；为 Document Editor (`idx 3`) 接入鼠标滚轮 `notepad.scroll_by(wheel)`；`scripts/verify-qemu.sh` 新增 `focus_terminal`（`Alt+Tab`）并在 UEFI Boot #1 校验全部 `v52.0.0` 标记。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**`X64_RC=0 X64_WARN=0`**（0 errors, 0 warnings）；`user/oss_unix_utils.c` 经 `gcc -std=c99 -O2 -Wall -Wextra -Werror` 编译运行输出 `WMOS_UNIX_UTILS_PASS tools=10 failed=0`；`SH_CR_TOTAL=0`；`python tools/wmos_redteam_audit.py audit --repo .`：**`OVERALL VERDICT: PASS`**。
  - GitHub Actions 8 阶段双架构 CI Run [#50543059888](https://github.com/wmsir/wmos/actions/runs/50543059888)：**全绿通过（`success`）**（`notepad_v56 pdf_bytes=1281`、`player_v56 speed/srt/modes/vol=ok`、`browser_v56 omnibox/find/bookmarks/downloads=ok`、`h6_v52 selftest ok abi_v2=ok hardening=ok cowfs=ok daily_apps=ok`、`WMOS_UNIX_UTILS_PASS tools=10 failed=0`、`dailyapps ok`）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v51.0.0] - 2026-12-20 (Phase VI Wave 1: Deep Kernel Hot-Path Integration & Live ARM64 Hardware MMU `SCTLR_EL1.M=1` + Real QEMU DTB)

- **变更类型**：`feat` / `fs` / `drivers` / `net` / `gfx` / `arm64` / `ci` / `docs`
- **改动文件**：
  - 4 路全链路深度热路径模块（`H6-1` .. `H6-4`）：`kernel/src/fs/hotpath.rs`、`kernel/src/drivers/irq_hotpath.rs`、`kernel/src/net/net_hotpath.rs`、`kernel/src/gfx/desktop_hotpath.rs`、`kernel-aarch64/src/mmu_live.rs`（均新增）
  - 模块注册、开机活接线与 4 条新 x86_64 Shell 命令（`hotstorage`/`hotirq`/`hotnet`/`hotdesk`，总计 `261` 条命令，`sw_vers` `51.0.0` / `26M5100`）+ ARM64 `mmulive` 命令与硬件 MMU 启动激活：`kernel/src/{fs/mod,drivers/mod,net/mod,gfx/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{main,vfs,apps_ui}.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/{DESIGN,CHANGELOG,COMMERCIAL_RELEASE_GA}.md`、`README.md`
- **变更摘要**：
  - **全链路深度热路径活接线 + ARM64 硬件 MMU 实机启用**：将 `PageCache`/`fsck`/`exFAT`/VFS 快照、MSI-X/多队列异步 I/O/EEVDF、DoH/`wg0`/Alt-Svc HTTP/3/IPv6 Happy Eyeballs、32×32 脏矩形瓦片合成器 + 6 款交互应用窗口 + 48 kHz HDA TTS 音频管线全部接入内核运行热路径；ARM64 内核在 `qemu-system-aarch64` 开机真实激活 Stage-1 硬件 MMU（`SCTLR_EL1.M=1|C=1|I=1`）并实时解析物理设备树（优先探测 `0x4000_0000`，次选 QEMU 裸机 ELF loader 注入地址 `0x4400_0000`）。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**0 errors, 0 warnings**；`SH_CR_TOTAL=0`。
  - GitHub Actions 8 阶段双架构 CI Run [#50536671888](https://github.com/wmsir/wmos/actions/runs/50536671888)：**全绿通过（`success`）**（`[wmos-arm64] live_mmu ok enabled=true sctlr=0xc5183d dtb_found=true dtb_size=1048576 dtb_nodes=57 selftest=true`、`[wmos] h6 hotpath selftest ok storage=ok irq_eevdf=ok net_router=ok desktop_dirty_audio=ok`、`[wmos] hotdesk ok dirty_rect=ok apps=6 hda_samples=170496 peak=5811 selftest=true`、Stage 8 真实日志 **10/10 开源软件 + ARM64 7/7 `CERTIFIED`**）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v50.0.0] - 2026-12-20 (Phase V Crowning Release: 24-App Commercial Suite, 10/10 Real-Log OSS Certification, Red-Team Audit/SBOM/Prod Cloud Deploy, 72h PDU Burn-in Lab, One-Click GUI USB Flasher & OEM Factory Provisioner)

- **变更类型**：`feat` / `gfx` / `user` / `security` / `deploy` / `tools` / `ci` / `docs`
- **改动文件**：
  - Phase V 6 大收官工程（`L5-1` .. `L5-6`）：`kernel/src/gfx/office_suite.rs`、`user/oss_posix_cert.c`、`tools/{wmos_pdu_burnin,wmos_oss_certify,wmos_redteam_audit,wmos_installer_gui,wmos_factory_provision}.py`、`deploy/{Dockerfile.cloud-ops,docker-compose.prod.yml,nginx-cdn.conf}`、`docs/{SILICON_BRINGUP_LAB,SECURITY_AUDIT_AND_CVE_SLA,USER_MANUAL_ZH_EN}.md`（均新增）
  - 内核接入与 2 条新 Shell 命令（`office`/`posixcert`，总计 `257` 条命令，`sw_vers` `50.0.0` / `26M5000`）、CI Stage 8 真实日志 10/10 开源软件认证 + 红队自审 + CycloneDX 1.5 SBOM 导出与文档：`kernel/src/{gfx/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{main,vfs,apps_ui}.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG,COMMERCIAL_RELEASE_GA}.md`、`README.md`
- **变更摘要**：
  - **Phase V 商业化交付全栈收官（6 路 Swarm 一次性零冲突集成）**：交付 24 款原生商业应用套件核心（Docs/Sheets/Mail/Photo Studio/Code IDE）；交叉编译 `/disk/bin/oss_posix_cert.elf` 并在 CI Stage 8 对真实 `qemu-uefi.log` + `qemu-aarch64.log` 执行 `10/10` 开源软件与双架构认证；接入 `wmos_redteam_audit.py` 红队安全自审（15 协议解析器加固 + 零密钥泄漏）与 CycloneDX 1.5 SBOM 导出及非 root TLS 1.3 云部署栈；交付 72 小时 PDU 抗掉电老化架、一键安全制盘与 GPT 备份还原图形助手、OEM 产线量产烧录器以及完整中英双语手册与商业 SLA。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**0 errors, 0 warnings**；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、5 个 Phase V Python 工具 `--self-test` 与 `wmos_redteam_audit.py audit --repo .`（`OVERALL VERDICT: PASS`）全部通过。
  - GitHub Actions 8 阶段双架构 CI Run [#50523870066](https://github.com/wmsir/wmos/actions/runs/50523870066)：**首推一次全绿通过（`success`）**（`l5 selftest ok office_suite_24=ok`、`office ok apps=24`、`OSS_POSIX_CERT_PASS checks=5 failed=0`、Stage 8 真实日志 **10/10 开源软件 + ARM64 7/7 `CERTIFIED`**、CycloneDX 1.5 SBOM `17` 项组件）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v49.0.0] - 2026-12-20 (Phase IV: All 6 Long-Term Pillars — ACPI AML + GPU 3D/VA-API, VT-x/EPT + ext4 JBD2/fsck, ARM64 DTB/SoC, Cloud Ops/UEFI EV, SDK/DAP/UI Designer & RichText/TTS→CoreAudio)

- **变更类型**：`feat` / `arch` / `drivers` / `fs` / `gfx` / `arm64` / `tools` / `ci` / `docs`
- **改动文件**：
  - Phase IV 6 大支柱模块（`L4-1` .. `L4-6`）：`kernel/src/arch/{aml,vmx}.rs`、`kernel/src/drivers/{gpu_3d,tts}.rs`、`kernel/src/fs/fsck.rs`、`kernel/src/gfx/richtext.rs`、`kernel-aarch64/src/{dtb,soc}.rs`、`tools/{wmos_cloud_ops,wmos_uefi_submission,wmos_dap_bridge,wmos_ui_designer}.py`、`tools/sdk/{x86_64,aarch64}-unknown-wmos.json`（均新增）
  - 内核接入、实时 `TTS -> CoreAudioGraph` 音频混音热路径桥接、6 条新 x86_64 Shell 命令（`aml`/`gpu3d`/`vmx`/`fsck`/`richtext`/`tts`，总计 `255` 条命令，`sw_vers` `49.0.0` / `26M4900`）+ 2 条 ARM64 Shell 命令（`dtb`/`soc`）、CI 与文档：`kernel/src/{arch/mod,drivers/mod,fs/mod,gfx/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{main,vfs,apps_ui}.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG,COMMERCIAL_RELEASE_GA}.md`、`README.md`
- **变更摘要**：
  - **Phase IV 全部 6 大长期支柱一次性零冲突落地**：交付 ACPI 6.4 AML 字节码解释器与 GPU 3D/Shader IR/VA-API/多屏热插拔；交付 Intel VT-x/EPT 4 级虚拟化与 `ext4` JBD2 崩溃重放/`fsck` 修复；交付 ARM64 IEEE 1275 FDT/DTB 解析与移动 SoC HAL（PMIC/DVFS/MIPI-DSI/触控手势/RIL AT）；交付商业云遥测/CDN/MDM 运维、UEFI EV 提交包与跨平台 SDK/VS Code DAP 桥/UI 设计器；交付 RichText/BiDi/彩色 Emoji/DnD/剪贴板历史，并将离线共振峰 TTS 实时推流至 `CoreAudioGraph` 完成开机与交互热路径闭环校验。
- **验证结果**：
  - 本地 `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**0 errors, 0 warnings**；`SH_CR_TOTAL=0`、4 个 Phase IV Python 工具 `py_compile` 与 `--self-test` 全通。
  - GitHub Actions 7 阶段双架构 CI Run [#50521302965](https://github.com/wmsir/wmos/actions/runs/50521302965)：**首推一次全绿通过（`success`）**（`l4 selftest ok aml=ok gpu3d=ok vmx=ok fsck=ok richtext=ok tts_audio_bridge=ok`、`tts ok samples=8672 mixed_peak=2627`、ARM64 `l4 selftest ok dtb=ok soc=ok` 及全部 4 个 Phase IV Python 工具 `--self-test` 全通）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v48.0.0] - 2026-12-20 (Phase III: Unified Page Cache, IRQ Async Multi-Queue I/O + EEVDF, Extended Linux ABI, Web Engine v6, Cross-Arch `wmos-core` & ARM64 4-Level MMU/EL0)

- **变更类型**：`feat` / `mem` / `drivers` / `user` / `gfx` / `arm64` / `ci` / `docs`
- **改动文件**：
  - Phase III 6 大长期架构模块（`L3-1` .. `L3-6`）：`kernel/src/mem/pagecache.rs`、`kernel/src/drivers/async_io.rs`、`kernel/src/user/linux_abi_ext.rs`、`kernel/src/gfx/web_engine.rs`、`wmos-core/{Cargo.toml,src/{lib,hal,ringbuf,net_proto,elf_header,tar_vfs}.rs}`、`kernel-aarch64/src/{mmu,el0_user}.rs`（均新增）
  - 双架构共享依赖接入与 5 条新 x86_64 Shell 命令（`pagecache`/`asyncio`/`abiext`/`webv6`/`coretest`，总计 `249` 条命令，`sw_vers` `48.0.0` / `26M4800`）+ 3 条 ARM64 Shell 命令（`mmu`/`el0`/`coretest`）：`kernel/Cargo.toml`、`kernel-aarch64/Cargo.toml`、`kernel/src/{mem/mod,drivers/mod,user/mod,gfx/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/{main,vfs,apps_ui}.rs`、`.gitignore`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG,COMMERCIAL_RELEASE_GA}.md`、`README.md`
- **变更摘要**：
  - **Phase III 长期通用 OS 核心架构（6 路 Swarm 一次性零冲突集成）**：交付统一 4 KiB 页缓存 + 脏页写回 + 2 MiB 大页池；交付 IRQ 驱动多队列异步 I/O 与 EEVDF 大小核调度器；交付 `AF_UNIX SCM_RIGHTS` FD 传递、`memfd_create`、`inotify` 与 `seccomp-bpf` VM；交付 HTML5 DOM/CSS3 级联/盒布局/DisplayList/JS-DOM 现代 Web 引擎 v6；正式抽取 `#![forbid(unsafe_code)]` 跨架构共享 crate `wmos-core` 并由 `kernel/` 与 `kernel-aarch64/` 共同依赖；为原生 ARM64 内核交付 VMSAv8-64 4 级 MMU 页表（硬件 W^X）与 `EM_AARCH64` ELF64 / `SVC #0` EL0 用户态 ABI。
- **验证结果**：
  - 本地 `wmos-core` `cargo test` 8/8 全通 + `kernel/` `cargo +stable-x86_64-pc-windows-gnu build --release`：**0 errors, 0 warnings**；`SH_CR_TOTAL=0`。
  - GitHub Actions 7 阶段双架构 CI Run [#50519112861](https://github.com/wmsir/wmos/actions/runs/50519112861)：**首推一次全绿通过（`success`）**（`wmos-core` 8/8 单测、`l3 selftest ok pagecache=ok asyncio_eevdf=ok abi_ext=ok webv6=ok wmos_core=ok`、`coretest ok arch=x86_64`、ARM64 `l3 selftest ok wmos_core=ok mmu=ok el0=ok` 与 `mmu`/`el0`/`coretest` 交互全通）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v47.0.0] - 2026-12-20 (Phase II: Bare-Metal Bring-up + Real OSS Lua 5.4.7/SQL + Unified ARM64 Kernel + 3 Commercial Product SKUs)

- **变更类型**：`feat` / `drivers` / `user` / `arm64` / `sandbox` / `iot` / `tools` / `ci` / `docs`
- **改动文件**：
  - 真机硬件体检与固件打包（`P2-1`）：`kernel/src/drivers/bringup.rs`（新增）、`tools/wmos_fw_pack.py`（新增）
  - 真实开源软件生态与扩展 Linux ABI（`P2-2`）：`kernel/src/user/linux_ext.rs`（新增）、`user/oss_lua_test.lua`（新增）、`user/oss_busybox_sql.c`（新增）
  - 全功能原生 ARM64 内核与三形态 UI（`P2-3`、`P2-4`）：`kernel-aarch64/src/{exc,gic,alloc_heap,vfs,virtio_blk,virtio_net,apps_ui}.rs`（均新增）、`kernel-aarch64/src/main.rs`、`kernel-aarch64/linker.ld`
  - 3 大垂直商用产品 SKU 与蓝图（`P2-5` .. `P2-7`）：`kernel/src/sandbox/agent_os.rs`（新增）、`kernel/src/iot/{edge_kiosk,devkit}.rs`（均新增）、`tools/{wmos_agent_appliance,wmos_signage_fleet,wmos_devkit_sim}.py`（均新增）、`docs/COMMERCIAL_PRODUCTS.md`（新增）
  - 内核接入与 7 条新 Shell 命令（`bringup`/`linuxext`/`agentos`/`edgekiosk`/`devkit`/`sqltest`/`luatest`，总计 `244` 条命令，`sw_vers` `47.0.0` / `26M4700`）、Lua 5.4.7 + SQL 编译打包、CI 阶段 7 ARM64 VirtIO-Blk/Net 真机测试与文档：`kernel/src/{drivers/mod,user/mod,sandbox/mod,iot/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/{DESIGN,CHANGELOG,COMMERCIAL_RELEASE_GA}.md`、`README.md`
- **变更摘要**：
  - **Phase II + 3 大垂直商用产品 SKU（7 路 Swarm 一次性零冲突集成）**：交付裸机 10 项体检与 `WMOSFW01` 固件打包；交叉编译真实上游 **Lua 5.4.7**（`/disk/bin/lua.elf`）与纯整数关系型 SQL 引擎（`/disk/bin/wmos_sql.elf`）并扩展 `getdents64`/`epoll`/`statx`/`eventfd2`/`getrandom`；将原生 ARM64 内核升级至具备 `VBAR_EL1` 异常向量、GICv2+CNTV 定时中断、4 MiB 全局堆、`BTreeMap` VFS + `/proc/*`、VirtIO-Blk/Net 真驱动与 Desktop/Tablet/Phone 三形态 UI；同步落地 AI Agent 安全沙箱 OS、工业边缘/数字标牌 Kiosk OS 与商业化软硬一体 DevKit 3 大垂直商用 SKU。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**0 errors, 0 warnings**；`SH_CR_TOTAL=0`、`PY_COMPILE_RC=0`、4 个新 Python 伴侣工具 `--self-test` 全部通过。
  - GitHub Actions 7 阶段双架构 CI Run [#50516708022](https://github.com/wmsir/wmos/actions/runs/50516708022)：**首推一次全绿通过（`success`）**（`p2 selftest ok`、`LUA54_OSS_PASS fib20=6765 coro=3 meta=42`、`WMOS_SQL_PASS rows=4 sum=1050 query=ok`、`bringup ok checks=17 ready=12`、ARM64 真机 `irq ok vbar=true gic=true irqs=250 ticks=250 faults=0`、`virtio-blk ok sectors=2048 read0=true`、`virtio-net ok`、`ui ok form=desktop/tablet/phone` 全通）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v46.0.0] - 2026-12-19 (Commercial 2.0 + Universal Consumer OS 1.0)

- **变更类型**：`feat` / `gfx` / `auth` / `sandbox` / `net` / `user` / `ota` / `fs` / `drivers` / `ci` / `docs`
- **改动文件**：
  - 商业 2.0 8 大子系统（`C2-1` .. `C2-4`）：`kernel/src/gfx/{svg,blur}.rs`、`kernel/src/auth/passkey.rs`、`kernel/src/sandbox/cgroup.rs`、`kernel/src/net/{quic,doh}.rs`、`kernel/src/user/ml.rs`、`kernel/src/ota/delta.rs`（均新增）
  - 通用商用 OS 1.0 8 大子系统（`OS1-1` .. `OS1-5`）：`kernel/src/fs/{snapshot,exfat,spotlight}.rs`、`kernel/src/drivers/{coreaudio,location}.rs`、`kernel/src/gfx/a11y.rs`、`kernel/src/net/softbus.rs`、`kernel/src/user/compat_win.rs`（均新增）
  - 模块注册、启动自检与 16 条新 Shell 命令（`svgtest`/`blurtest`/`passkey`/`cgroup`/`quic`/`doh`/`ml`/`deltaota`/`timemachine`/`exfat`/`coreaudio`/`a11y`/`softbus`/`winpe`/`mdfind`/`location`，总计 `237` 条命令，`sw_vers` `46.0.0` / `26M4600`）、全仓 `v46.0.0` 同步、CI 与文档：`kernel/src/{auth/mod,drivers/mod,fs/mod,gfx/mod,net/mod,ota/mod,sandbox/mod,user/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,fs/procfs,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,gfx/winsrv,net/httpd,net/superdev,ota/ab,pkg/mod,pkg/wapp}.rs`、`kernel-aarch64/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业 2.0 + 大众通用商用 OS 1.0（9 路 Swarm 16 个全新内核子系统一次性零冲突集成）**：交付 Liquid Glass 3-pass 高斯毛玻璃与矢量 SVG、FIDO2/WebAuthn Passkeys 与 Cgroup v2 容器、RFC 9000/9001 QUIC v1/HTTP3 与 DoH、纯整数 INT8 神经网络推理与 97% 省流量 Delta OTA；同步交付 Time Machine 去重备份、exFAT 跨系统文件系统、CoreAudio 空间音频/EQ、VoiceOver 无障碍与色盲滤镜、HarmonyOS 软总线 + AirPlay 增量 RLE 投屏、Windows PE32+/Win32 兼容层、Spotlight 倒排搜索与 CoreLocation 透明开发者模拟位置/地理围栏服务。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**一次编过（0 errors, 0 warnings）**；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`。
  - GitHub Actions 7 阶段双架构 CI Run [#50511661397](https://github.com/wmsir/wmos/actions/runs/50511661397)：**首推一次全绿通过（`success`）**（`c2 selftest ok`、`os1 selftest ok`、`mdfind ok docs=197 tokens=3078`、`location mock ok ... is_mock=true`、`location clear ok`、`location selftest ok is_mock_invariant=ok` 全通）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v45.0.0] - 2026-12-19 (Commercial GA 1.0)

- **变更类型**：`feat` / `installer` / `gfx` / `iot` / `security` / `tools` / `ci` / `docs`
- **改动文件**：
  - 无损 GPT 双系统安装规划器与 6 步图形 OOBE 开机向导：`kernel/src/installer.rs`、`kernel/src/gfx/oobe.rs`（新增）、`kernel/src/gfx/mod.rs`
  - 企业级 Ed25519 MDM 策略下发/金丝雀灰度/吊销与配套服务端：`kernel/src/iot/mdm.rs`（新增）、`kernel/src/iot/mod.rs`、`tools/wmos_mdm_server.py`（新增）
  - 内核与宿主机确定性 Fuzz 模糊测试/零泄漏压测：`kernel/src/user/fuzz.rs`（新增）、`kernel/src/user/mod.rs`、`tools/wmos_fuzz_suite.py`（新增）
  - Commercial GA 1.0 硬件兼容与合规文档：`docs/HCL.md`（新增）、`docs/THIRD_PARTY_NOTICES.md`（新增）、`docs/COMMERCIAL_RELEASE_GA.md`（新增）
  - 内核接入与 4 条新 Shell 命令（`dualboot`/`oobe`/`mdm`/`fuzz`，总计 `221` 条命令，`sw_vers` `45.0.0` / `26M4500`）、全仓 `v45.0.0` 同步、CI 与文档：`kernel/src/{main,shell,arch/crash,arch/syscall,drivers/virtio_gpu,gfx/apps,gfx/browser,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,gfx/winsrv,net/httpd,net/superdev,ota/ab,pkg/mod,pkg/wapp,fs/procfs}.rs`、`kernel-aarch64/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业化路线 Milestone 6 — Commercial GA 1.0（`M6-1` .. `M6-4` 全部落地，4 路 Swarm 并行开发集成）**：交付无损 GPT 双系统共存安装规划器与 6 步苹果风格图形 OOBE 开机向导；交付 Ed25519 签名企业级 MDM 集群管控、金丝雀灰度与吊销服务端；交付内核/宿主机多解析器 Fuzz 模糊测试与 PMM/Heap 零泄漏压测套件；正式发布 `docs/HCL.md`、`docs/THIRD_PARTY_NOTICES.md` 与 `docs/COMMERCIAL_RELEASE_GA.md` 商业发布文档；同步刷新 Kiosk 顶部与标牌文案为 `Commercial GA 1.0`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_COMPILE_RC=0`、`tools/wmos_mdm_server.py --self-test` 与 `tools/wmos_fuzz_suite.py --rounds 100 --self-test`（755 项用例 0 崩溃）均通过。
  - GitHub Actions 7 阶段双架构 CI Run [#50508436172](https://github.com/wmsir/wmos/actions/runs/50508436172)：**首推一次全绿通过（`success`）**（`m6 ga selftest ok`、开机 512 用例 + 交互 384 用例内核 Fuzz 压测 `crashes=0 pmm_leak=0 passed=true`、`dualboot`/`oobe`/`mdm` 全通）；独立 5 屏真机视觉 QA（确认 Kiosk `COMMERCIAL GA 1.0` & `Browser v5` 文案刷新）：**`VERDICT: SHIP`**。

---

## [v44.0.0] - 2026-12-19

- **变更类型**：`feat` / `gfx` / `fs` / `net` / `arch` / `pkg` / `sdk` / `tools` / `ci` / `docs`
- **改动文件**：
  - 现代浏览器引擎 v5（RFC 6455 WebSocket + CSS Flexbox/Grid + 16.16 定点 WebGL 3D）：`kernel/src/net/ws.rs`（新增）、`kernel/src/gfx/browser.rs`
  - 动态 `/proc` `/sys` `/dev` 虚拟文件系统与 Wayland 1.x 二进制协议桥接：`kernel/src/fs/procfs.rs`（新增）、`kernel/src/fs/mod.rs`、`kernel/src/gfx/wayland.rs`（新增）、`user/wl_demo.c`（新增）
  - 开发者 SDK、GDB RSP 远程调试桩与扩展 UI 工具包：`kernel/src/arch/gdbstub.rs`（新增）、`tools/wmos_sdk.py`（新增）、`user/sdk/include/wmos_ui.h`
  - 两级 Ed25519 应用商店 PKI / 吊销、崩溃恢复与 34-Syscall Linux ABI + GUI 压力套件：`kernel/src/pkg/wapp.rs`、`kernel/src/gfx/winsrv.rs`、`tools/wmos_appstore.py`（新增）、`user/linux_abi_suite.c`（新增）、`user/sdk_gui_stress.c`（新增）
  - 内核接入与 8 条新 Shell 命令（`wstest`/`webv5`/`wltest`/`gdbtest`/`appstore`/`crashrec`/`abitest`/`guistress`，总计 `217` 条命令，`sw_vers` `44.0.0` / `26M4400`）、镜像编译打包、CI 与文档：`kernel/src/{arch/mod,gfx/mod,net/mod,main,shell,installer,arch/crash,arch/syscall,drivers/virtio_gpu,gfx/apps,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业化 Milestone 5（`M5-1` .. `M5-5` + `Deep-M5` 全部落地，5 路 Swarm 并行开发集成）**：交付 RFC 6455 WebSocket 与浏览器 v5（CSS Flexbox/Grid + 16.16 定点 Z-Buffer WebGL 3D）；交付实时 `/proc` `/sys` `/dev` 虚拟文件系统与 Wayland 1.x 合成器桥接（内置 `/disk/bin/wl_demo.elf`）；交付 GDB RSP 远程调试桩、`tools/wmos_sdk.py` 与扩展 `wmos_ui.h`；交付两级 Ed25519 应用商店证书链/吊销校验（`tools/wmos_appstore.py`）、应用崩溃窗口回收恢复横幅，以及 34 项 Linux x86_64 系统调用合规测试（`/disk/bin/linux_abi_suite.elf`）与 GUI 帧压测（`/disk/bin/sdk_gui_stress.elf`）。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_COMPILE_RC=0`、`wmos_sdk.py --self-test` 与 `wmos_appstore.py --self-test` 均通过；启动自检后重置 `winsrv::NEXT_WIN_ID` 为 `1` 保证首个用户窗口编号一致。
  - GitHub Actions 7 阶段双架构 CI Run [#50506036487](https://github.com/wmsir/wmos/actions/runs/50506036487)：**全部通过（`success`）**（`m5 selftest ok`、`/proc/version`+`/proc/meminfo`+`/sys/kernel/osrelease`、`wstest`/`webv5`/`wltest`/`gdbstub`/`appstore pki`/`crashrec`、`WL_DEMO_PASS globals=3 surface=4 commits=1 wire_bytes=360`、`LINUX_ABI_PASS checks=22 failed=0`、`GUI_STRESS_PASS frames=16 crc32=04328696` 与 `GUI_DEMO_PASS win_id=1` 全通）；独立 5 屏真机视觉 QA：**`VERDICT: SHIP`**。

---

## [v43.0.0] - 2026-12-19

- **变更类型**：`feat` / `drivers` / `gfx` / `net` / `arm64` / `ci` / `docs`
- **改动文件**：
  - DRM/KMS 统一显示抽象（Intel Gen9-Xe / AMD GCN4-RDNA3 / VirtIO-GPU Virgl 3D）：`kernel/src/drivers/gpu/{mod,intel_kms,amd_kms}.rs`（新增）、`kernel/src/drivers/virtio_gpu.rs`
  - 消费级 Wi-Fi 硬件驱动矩阵、WPA3-SAE Dragonfly 与蓝牙 L2CAP/HID/A2DP SBC：`kernel/src/drivers/wifi_hw.rs`（新增）、`kernel/src/drivers/{wifi,bt}.rs`
  - 笔记本 ACPI EC 电源/S3、I2C-HID 多指触控板、USB UVC 摄像头/录音、A/V PTS 同步、mDNS/IPP AirPrint、VESA E-EDID 1.4 与 PCIe MSI/MSI-X：`kernel/src/drivers/{acpi_ec,i2c_hid,uvc_cam,edid,msix}.rs`（新增）、`kernel/src/net/ipp.rs`（新增）、`kernel/src/gfx/player.rs`
  - 原生 ARM64 VirtIO-GPU-MMIO 驱动与 Sequoia/iPadOS `640×480` 图形桌面：`kernel-aarch64/src/{gpu,ui}.rs`（新增）、`kernel-aarch64/src/main.rs`、`kernel-aarch64/linker.ld`
  - 内核接入与 11 条新 Shell 命令（`drm`/`wifihw`/`wpa3`/`btprof`/`ec`/`touchpad`/`cam`/`avsync`/`ipp`/`edid`/`msix`，总计 `209` 条命令，`sw_vers` `43.0.0` / `26M4300`）、全仓 `v43.0.0` 同步、CI 阶段 7 ARM64 图形截屏 `dist/arm64-preview.png` 与文档：`kernel/src/{drivers/mod,net/mod,main,shell,installer,arch/crash,arch/syscall,gfx/apps,gfx/codec,gfx/desktop,gfx/kiosk,gfx/plugin,net/httpd,net/superdev,ota/ab,pkg/mod}.rs`、`scripts/{build-images,verify-qemu}.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业化 Milestone 4（`M4-1` .. `M4-6` + `Deep-M4` 全部落地，5 路 Swarm 并行开发集成）**：交付 DRM/KMS 统一显示层 + Intel/AMD KMS + VirtIO Virgl 3D 编码器；交付 12 款 Intel/Realtek Wi-Fi PCIe 芯片表与 TLV 固件加载器、IEEE 802.11-2020 WPA3-SAE P-256 握手与蓝牙 L2CAP/HID/A2DP SBC；交付 ACPI EC 电池/背光/S3、I2C-HID 多指手势、UVC YUY2/WAV 采集、A/V PTS 主时钟同步、mDNS/IPP/2.0 AirPrint、VESA E-EDID 1.4 Retina 2x 识别与 PCIe MSI-X 144 向量矩阵；交付原生 ARM64 VirtIO-GPU-MMIO `640×480` 图形桌面并在 CI 抓取第 5 张实机截图 `dist/arm64-preview.png`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`。
  - GitHub Actions 7 阶段双架构 CI Run [#50499799196](https://github.com/wmsir/wmos/actions/runs/50499799196)：**首推一次全绿通过（`success`）**（`m4 selftest ok drm=ok virgl3d=ok wifi_hw=12 wpa3_sae=ok bt_prof=ok ec=ok hid=ok uvc=ok ipp=ok avsync=ok edid=ok msix=ok`、实机 PCIe 探测 `msix_devs=3 msi_devs=2`、11 条 M4 交互命令全通；Stage 7 原生 ARM64 实测 `virtio-gpu ok 640x480 ver=1 res_id=1 flush=ok`、`desktop rendered` 并抓取第 5 张实机截屏 `dist/arm64-preview.png`）；独立 5 屏真机视觉 QA（含 `arm64-preview-v43.png`）：**`VERDICT: SHIP`**。

---

## [v42.0.0] - 2026-12-19

- **变更类型**：`feat` / `gfx` / `net` / `security` / `drivers` / `tools` / `ci` / `docs`
- **改动文件**：
  - CJK TrueType 双字体回退/复合仿射字形与词库级双拼/模糊音/自学习 IME：`kernel/src/gfx/{ttf,ime}.rs`
  - 异步非阻塞 `AF_INET` Socket 表与 TCP RFC 7323/2018 Window Scale/SACK/OOO 乱序重组：`kernel/src/net/sock.rs`（新增）、`kernel/src/net/tcp.rs`
  - IPv6 SLAAC/NDP + HTTP/2 帧/HPACK/系统代理 + 内核 WireGuard VPN (`wg0`)：`kernel/src/net/{ipv6,http2,wireguard}.rs`（新增）、`kernel/src/net/mod.rs`
  - TPM 2.0 TIS/CRB & vTPM 24-PCR Ed25519 证明 + UEFI Secure Boot Authenticode MOK 签名工具 + `CR4.SMAP`/KASLR + POSIX `rwx` 权限审计：`kernel/src/drivers/tpm2.rs`（新增）、`kernel/src/drivers/mod.rs`、`tools/wmos_secureboot_sign.py`（新增）、`kernel/src/arch/cpu.rs`、`kernel/src/auth/mod.rs`
  - 新增 `socktest`/`ipv6`/`h2test`/`wg`/`tpm`/`chmod`/`chown` 与扩展 `font cjk`/`ime selftest` 命令（总计 `198` 条命令，`sw_vers` `42.0.0` / `26M4200`）与全仓库 `v42.0.0` 同步、CI 与文档：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/{arch/syscall,arch/crash,installer,drivers/virtio_gpu,gfx/*,net/*,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业化 Milestone 3（`M3-1` .. `M3-6` 全部落地，4 路 Swarm 并行开发集成）**：交付 CJK TrueType 双字体槽 + 64 位整数仿射复合字形与词库级自然码双拼/模糊音/自学习输入法（内置 `/disk/ime/pinyin.dict`）；交付异步非阻塞 Socket/epoll 就绪表与 TCP OOO/SACK 重组；交付 IPv6 EUI-64 SLAAC/NDP、HTTP/2 HPACK/代理与纯 Rust BLAKE2s-256 `Noise_IKpsk2` WireGuard `wg0`；交付 TPM 2.0 TIS/CRB + Ed25519 Quote、UEFI Secure Boot `BOOTX64.EFI` 签名验签、`CR4.SMAP` 守卫 + 28-bit KASLR 及多用户 POSIX `chmod`/`chown` 持久化权限审计；同步将示例 MP3 ID3 专辑标签更新为 `WMOS v42 Originals`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST_OK=5`、`wmos_secureboot_sign.py --self-test` 通过。
  - GitHub Actions 7 阶段双架构 CI Run [#50497166066](https://github.com/wmsir/wmos/actions/runs/50497166066)：**全部通过（`success`）**（`m3 selftest ok ttf_cjk=ok ime=ok sock_ooo=ok ipv6=ok h2=ok wg=ok tpm=vtpm-sha256 pcrs=24`、`ime dict ok entries=258`、`socktest ok ooo=true nb=true reassembled=2`、`ipv6 ok ll=fe80::5054:ff:fe12:3456`、`http2 ok hpack=true streams=ok`、`wg0 ok blake2s=ok noise_ik=ok replay_guard=ok`、`tpm2 ok backend=vtpm-sha256 pcrs=24 quote_verified=true`、`chown`/`chmod 0600/0644` 持久化权限审计、`BOOTX64.EFI` MOK 签名验签与原生 ARM64 验证全部通过）；4 屏真机视觉 QA（`boot/ipados/ios/kiosk-preview-v42.png`）：**`VERDICT: SHIP`**。

---

## [v41.0.0] - 2026-12-19

- **变更类型**：`feat` / `arch` / `mem` / `user` / `sdk` / `ci` / `docs`
- **改动文件**：
  - FAT32 多簇目录扩容 `0x00` 终止符修复：`kernel/src/fs/fat32.rs`（目录跨簇分配新簇前将旧簇末尾剩余空闲槽位写入 `0xE5`，避免新簇中 LFN 目录项被提前截断）
  - SMP 细粒度锁（`TicketSpinLock` / `RwSpinLock` / 锁层级死锁检测）、Per-CPU 数据与 IPI `0xF1` 工作窃取：`kernel/src/arch/sync.rs`（新增）、`kernel/src/arch/{mod,apic,idt,smp}.rs`
  - 物理页帧引用计数与真 Copy-on-Write `fork()`：`kernel/src/mem/{pmm,vmm}.rs`、`kernel/src/arch/syscall.rs`、`user/fork_test.c`（新增）
  - 内核 Futex 等待队列、`<pthread.h>`、POSIX `rt_sigaction`/`kill`/`rt_sigreturn` 信号投递与 `PtyPair`：`kernel/src/user/{futex,signal}.rs`（新增）、`kernel/src/user/mod.rs`、`user/sdk/include/pthread.h`（新增）、`user/{thread_test,sig_test}.c`（新增）
  - 磁盘 Swap 交换引擎、LRU 回收与 OOM 评分器：`kernel/src/mem/swap.rs`（新增）、`kernel/src/mem/mod.rs`
  - 新增 `lockstats`/`stresstest`/`forktest`/`threadtest`/`sigtest`/`swap` 命令（总计 `191` 条命令，`sw_vers` `41.0.0` / `26M4100`）与全仓库 `v41.0.0` 同步、7 阶段 CI 与文档：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/{installer,arch/crash,drivers/virtio_gpu,gfx/*,net/*,ota/ab,pkg/mod}.rs`、`kernel-aarch64/src/main.rs`、`scripts/{build-images,verify-qemu}.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业化 Milestone 2（`M2-1` .. `M2-6` 全部落地，4 路 Swarm 并行开发集成）**：交付 SMP Per-CPU 调度 + IPI `0xF1` 工作窃取 + `TicketSpinLock`/`RwSpinLock` 死锁检测器；PMM 物理帧引用计数 + 硬件 `#PF` 真 CoW `SYS_FORK (57)` / `SYS_WAIT4 (61)`；内核 64 桶 `(cr3, uaddr)` Futex 等待表 + `CLONE_SETTLS` + freestanding `<pthread.h>`；POSIX `rt_sigaction`/`rt_sigprocmask`/`kill`/`rt_sigreturn` 用户栈帧投递与 `PtyPair` 双向伪终端；磁盘 `/disk/swapfile.bin`（RAMFS 自动兜底）4 KiB SHA-256 校验 Swap 引擎、LRU 淘汰与 OOM 评分器。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；静态卫生检查 `SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST_OK=4`。
  - GitHub Actions 7 阶段双架构 CI Run [`#50491107278`](https://github.com/wmsir/wmos/actions/runs/50491107278)：**全绿通过**（实测 4 核 `smp stresstest ok cpus=4 completed=256 steals=5 resched_ipis=3 viol=0`、`FORK_COW_PASS parent=11223344 child_status=42` + `cow_faults=5`、`THREAD_TEST_PASS threads=2 counter=1000 futex=ok`、`SIG_TEST_PASS caught=1 sig=10` + `pty=ok`、`swap selftest ok slots=4 verified=true oom_victim=102`，且 FAT32 多簇目录扩容修复后 Stage 6b 裸机 NVMe 冷启动通过）。
  - 独立 4 屏视觉审计（macOS Sequoia / iPadOS 18 / iOS 18 竖屏 / Smart Kiosk）：**`VERDICT: SHIP`**（零严重缺陷）。

---

## [v40.0.0] - 2026-12-19

- **变更类型**：`feat` / `fs` / `ota` / `security` / `drivers` / `ci` / `docs`
- **改动文件**：
  - A/B OTA 真实 `limine.conf` 引导切槽与失败自动回滚：`kernel/src/ota/ab.rs`、`kernel/src/fs/mod.rs`
  - 生产级 `ext4` 多级目录、512 KiB 多 Extent 大文件、删除/重命名与 JBD2 事务提交：`kernel/src/fs/ext4.rs`、`kernel/src/fs/mod.rs`
  - 内置权威 Mozilla NSS Root CA 库（`/disk/certs/roots.idx` + `roots.pem`）与 CRL 吊销/有效期强校验：`kernel/src/crypto/ca.rs`、`scripts/build-images.sh`
  - Kernel Panic `WMOSDUMP1` 崩溃转储 + 16 KiB 黑匣子串口缓冲：`kernel/src/arch/serial.rs`、`kernel/src/arch/crash.rs`（新增）、`kernel/src/arch/mod.rs`、`kernel/src/main.rs`
  - 扇区级 ChaCha20-Poly1305 透明块加密卷 FDE：`kernel/src/drivers/fde.rs`（新增）、`kernel/src/drivers/mod.rs`
  - 新增 `crash`/`fde` 与扩展 `ext4`/`sysota`/`ca` 命令（总计 `185` 条命令，`sw_vers` `40.0.0` / `26M4000`）与全仓库 `v40.0.0` 同步、CI 与文档：`kernel/src/shell.rs`、`kernel/src/{installer,drivers/virtio_gpu,gfx/*,net/*,pkg/mod,arch/syscall}.rs`、`kernel-aarch64/src/main.rs`、`android/wmos-launcher/*`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业化 Milestone 1（`M1-1` .. `M1-5` 全部落地）**：实现 A/B 双槽位 `limine.conf` 自动同步与 3 次失败自动回滚看门狗；`ext4` 升级支持多级目录、96 KiB+ 多 Extent 大文件、真实 `unlink`/`rename` 与 JBD2 事务写入且 `e2fsck -fn` 零错误；镜像预置全部 Mozilla NSS 权威 Root CA 并启用 CRL 吊销与有效期强校验；内核接入零堆黑匣子串口缓冲与 `WMOSDUMP1` 崩溃转储落盘；新增 `WMOSFDE1` 扇区级认证加密数据卷。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；静态卫生检查 `SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST_OK=14`。
  - GitHub Actions 7 阶段双架构 CI Run [`#50485397370`](https://github.com/wmsir/wmos/actions/runs/50485397370)：**一次全绿通过**（实测加载 `112` 张 Mozilla NSS Root CA + CRL 强制吊销、`ext4` 嵌套目录/96 KiB 大文件/rename/unlink/JBD2 事务 + `e2fsck -fn` 零错误、A/B `limine.conf` 自动切槽与 3 次失败自动回滚、`WMOSDUMP1` 崩溃转储跨重启检出、`WMOSFDE1` 扇区级加密零明文泄露）。
  - 独立 4 屏视觉审计（macOS Sequoia / iPadOS 18 / iOS 18 竖屏 / Smart Kiosk）：**`VERDICT: SHIP`**（零严重缺陷）。

---

## [v39.0.0] - 2026-12-19

- **变更类型**：`feat` / `drivers` / `net` / `fs` / `ota` / `ci` / `docs`
- **改动文件**：
  - `VirtIO-GPU` 320×200 连续 DMA 硬件 Blit + Queue 1 硬件光标 + Virgl 3D 探测：`kernel/src/drivers/virtio_gpu.rs`
  - Wi-Fi `/disk/firmware/` SHA-256 固件加载器 + 6 状态 IEEE 802.11 MAC 关联状态机：`kernel/src/drivers/wifi.rs`
  - TCP RFC 5681 慢启动/拥塞避免/快速重传/SRTT：`kernel/src/net/tcp.rs`
  - `ext4` JBD2 日志超级块审计 + `e2fsck -fn` 一致性：`kernel/src/fs/ext4.rs`、`kernel/src/fs/mod.rs`
  - 系统级 A/B 双槽位原子 OTA 升级引擎：`kernel/src/ota/ab.rs`（新增）、`kernel/src/ota/mod.rs`
  - 新增 `sysota`/`tcpstats` 与扩展 `gpu`/`wifi`/`ext4` 命令（总计 `183` 条命令，`sw_vers` `39.0.0` / `26M3900`）与全仓库 `v39.0.0` 同步、7 阶段 CI 与文档：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/{installer,gfx/*,net/*,pkg/mod}.rs`、`kernel-aarch64/src/main.rs`、`android/wmos-launcher/*`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **`VirtIO-GPU` 硬件 Blit & 硬件光标（`virtio_gpu.rs`）**：升级至 320×200 连续 DMA 表面与脏矩形 `blit_rect()`、Queue 1 64×64 BGRA 硬件光标（`UPDATE_CURSOR`/`MOVE_CURSOR`）与 `VIRTIO_GPU_F_VIRGL` 探测，并在 Stage 4 QEMU 实测 `gpu blit` 与 `gpu cursor 420 280`。
  - **Wi-Fi 固件加载器 & 802.11 MAC 状态机（`wifi.rs`）**：新增 `/disk/firmware/` `WMOSFW1` SHA-256 校验固件加载器（预置 `wmos-wifi-ref.fw`）及 6 状态 802.11 Beacon RSN / Auth / Assoc / EAPOL 状态机自检。
  - **TCP RFC 5681 拥塞控制（`net/tcp.rs`）**：实现 Slow Start / Congestion Avoidance / 3-Dup-ACK Fast Retransmit 与整数 Jacobson/Karels SRTT/RTO 动态估算（`tcpstats`）。
  - **`ext4` JBD2 日志审计 + A/B 原子系统 OTA（`fs/ext4.rs`、`ota/ab.rs`）**：解析 Inode 8 JBD2 超级块（`0xC03B3998`）、同步 `bg_itable_unused` / CRC-16 `GDT_CSUM` / `i_extra_isize` 且写入后通过宿主机 `e2fsck -fn` 零错误体检；实现 `sysota status|stage|switch|confirm|rollback` 全闭环（槽位载荷写入 `/disk/ota/wmos-slot-{a,b}.bin`，保持 `/disk/boot/` 引导区只读保护）并持久化 `/disk/boot_ab.cfg`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；静态卫生检查 `SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST_OK=14`。
  - GitHub Actions 7 阶段双架构 CI Run [`#50472126608`](https://github.com/wmsir/wmos/actions/runs/50472126608)：**全绿通过**（实测 `virtio-gpu ok scanout=1280x800 surf=320x200 res_id=1 cursor=ok`、`virtio-gpu blit ok w=320 h=200 blits=3`、`virtio-gpu cursor ok x=420 y=280 ok=true`、`wifi mac+fw ok states=6 state=CONNECTED rsn=ccmp-psk fw_verified=1`、`tcp cc ok tx=67 cwnd=5915 srtt=10ms`、`ext4 journal ok magic=0xc03b3998 ino=8 seq=1 blocks=1024 clean=true` + 宿主机 `e2fsck -fn` 零错误、`sysota stage/switch/confirm/rollback` 全闭环 + 宿主机 `mtype ::/boot_ab.cfg` 校验通过）。
  - 独立 4 屏视觉审计（macOS Sequoia / iPadOS 18 / iOS 18 竖屏 / Smart Kiosk）：**`VERDICT: SHIP`**（零严重缺陷）。

---

## [v38.0.0] - 2026-12-19

- **变更类型**：`feat` / `gfx` / `sdk` / `pkg` / `security` / `ci` / `docs`
- **改动文件**：
  - 纯 Rust 零浮点 TrueType (`.ttf`) 矢量字体抗锯齿光栅化引擎：`kernel/src/gfx/ttf.rs`（新增）、`kernel/src/gfx/mod.rs`、`kernel/src/gfx/winsrv.rs`、`kernel/src/main.rs`
  - 商用 Ring-3 GUI 组件库 SDK 与系统剪贴板/IME IPC：`user/sdk/include/wmos_ui.h`（新增）、`user/demos/ui_kit_demo.c`（新增）、`kernel/src/fs/mod.rs`、`kernel/src/arch/syscall.rs`
  - Ed25519 签名 `.wapp` 商业应用包与内核级 TCC `syscall` 强制权限拦截：`kernel/src/pkg/wapp.rs`（新增）、`kernel/src/pkg/mod.rs`、`kernel/src/auth/keychain.rs`、`kernel/src/user/elf.rs`、`user/tcc_test.c`（新增）
  - 新增 `font`/`wapp` 命令（总计 `181` 条命令，`sw_vers` `38.0.0` / `26M3800`）与全仓库 `v38.0.0` 同步、CI 与文档：`kernel/src/shell.rs`、`kernel/src/{installer,gfx/*,net/*}.rs`、`kernel-aarch64/src/main.rs`、`android/wmos-launcher/*`、`.github/workflows/build.yml`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **纯 Rust 零浮点 TrueType (`.ttf`) 矢量字体引擎（`gfx/ttf.rs`）**：完整解析开源 `.ttf` 字体 `/disk/fonts/system.ttf`，采用 64 位整数二次 Bézier 曲线细分 + 4×4 超采样非零环绕抗锯齿扫描线光栅化，支持 `12px..=64px` 任意字号与 Ring-3 窗口标题矢量渲染（`font info`、`font render 32 WMOS`）。
  - **商用 Ring-3 GUI 组件库 SDK（`wmos_ui.h`、`ui_kit_demo.c`、`syscall.rs`）**：新增 `SYS_WMOS_CLIPBOARD (514)` 与 `SYS_WMOS_WIN_IME (515)`，交付圆角卡片/按钮/滑块/进度条/标签栏/文本框/列表完整 C99 组件库，本机 TinyCC 一键编译运行通过。
  - **Ed25519 签名 `.wapp` 应用包 + 内核 TCC 强制 `-EACCES` 拦截（`pkg/wapp.rs`、`keychain.rs`、`syscall.rs`、`tcc_test.c`）**：实现 `.wapp` 签名打包/验签/安装/沙箱运行全闭环，并在内核 `open`/`unlink`/`rename`/`win_open`/`clipboard` 热路径强制拦截未授权应用返回 `-EACCES (-13)`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；静态卫生检查 `SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、Python AST 全通过。
  - GitHub Actions 7 阶段双架构 CI（[Run #50464999731](https://github.com/wmsir/wmos/actions/runs/50464999731)）：**全绿通过（`13m8s`）**——实测 `ttf ok file=/disk/fonts/system.ttf glyphs=6253 upem=2048 aa_edges=645`、`font render ok px=32 lit=1084 aa=499`、`UI_KIT_PASS win_id=2 widgets=6 clip=ok`、`tcc enforce DENY app=user_elf cap=files`（`errno=13`）→ 放行 `TCC_TEST_ALLOWED bytes=64`、`wapp pack/verify/install/run fibapp`（`res=89`）及 `secapp` 自动权限拦截；独立 4 屏视觉审计签发 **`VERDICT: SHIP`**。

---

## [v37.0.0] - 2026-12-19

- **变更类型**：`feat` / `arch` / `mem` / `user` / `sched` / `security` / `ci` / `docs`
- **改动文件**：
  - 硬件定时器硬抢占 Ring-3 多进程调度器：`kernel/src/user/r3sched.rs`（新增）、`kernel/src/arch/idt.rs`、`kernel/src/arch/syscall.rs`、`kernel/src/user/mod.rs`、`user/preempt_worker.c`（新增）
  - 原生 ELF64 动态链接器与 `.so` 共享库加载 + CSPRNG ASLR：`kernel/src/user/elf.rs`、`user/libwmos_math.c`（新增）、`user/dyn_demo.c`（新增）
  - 硬件 `#PF` 按需分页（Demand Paging）、文件 `mmap(fd)`、`mprotect`/`munmap` 与 CPU `NX`/`SMEP`/`W^X` 防提权：`kernel/src/arch/cpu.rs`、`kernel/src/arch/smp.rs`、`kernel/src/mem/vmm.rs`、`kernel/src/arch/syscall.rs`、`user/vm_test.c`（新增）
  - 新增 `ldd`/`dyntest`/`vmtest`/`preempttest` 命令（总计 `179` 条命令，`sw_vers` `37.0.0` / `26M3700`）与全仓库 `v37.0.0` 同步、CI 与文档：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/{installer,gfx/*,net/*,pkg/mod}.rs`、`kernel-aarch64/src/main.rs`、`android/wmos-launcher/*`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **硬件定时器硬抢占 Ring-3 并发调度（`r3sched.rs`、`idt.rs`、`syscall.rs`）**：实现 PIT IRQ0 20 ms 时间片非自愿 Ring-3 抢占调度（完整保存/恢复 15 GPR、`CR3`、`IA32_FS_BASE` 与 512 字节 `FXSAVE`/`FXRSTOR` SSE 状态），新增 `preempttest` 并发运行双 CPU 密集型 SSE2 进程验证真实硬抢占交错执行与浮点上下文零污染。
  - **原生 ELF64 动态链接器与 `.so` 加载（`elf.rs`、`libwmos_math.so`、`dyn_demo.elf`）**：支持 `ET_DYN` PIE + `PT_DYNAMIC` + `DT_NEEDED` + `DT_HASH`/`DT_GNU_HASH` + `R_X86_64_RELATIVE`/`GLOB_DAT`/`JUMP_SLOT`/`64`/`COPY` 动态重定位；新增 `ldd` 与 `dyntest`。
  - **真 `#PF` 按需分页、文件 `mmap(fd)` 与 `NX`/`SMEP`/`W^X`/`ASLR`（`cpu.rs`、`vmm.rs`、`syscall.rs`、`vm_test.elf`）**：BSP 与全 AP 核启用 `EFER.NXE` 与 `CR4.SMEP`（CPUID 探测），Ring-3 全量执行 W^X + CSPRNG ASLR；`SYS_MMAP` 支持文件映射与 16 KiB+ 懒分配 VMA（CPU Vector 14 `#PF` 按需补页）；新增 `vmtest`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；静态卫生检查 `SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、Python AST 全通过。
  - GitHub Actions 7 阶段双架构 CI（[Run #50461193332](https://github.com/wmsir/wmos/actions/runs/50461193332)）：**首跑全绿通过（`11m53s`）**——实测 `cpu harden nx=true wx=true aslr=true`、`ld.so loaded libwmos_math.so` + `DYN_SO_PASS lib=libwmos_math.so.1 add=42 mul=144 fib10=55`、`vmtest ok exit=0 demand_faults=4 file_mmaps=1`、`r3 preempt batch ok tasks=2 preemptions=8 quantum_ms=20`（双 SSE2 进程 `A`/`B` 真实交错硬抢占且 `sse=27.50 ok=1`）；独立 4 屏视觉审计签发 **`VERDICT: SHIP`**。

---

## [v36.0.0] - 2026-12-19

- **变更类型**：`feat` / `drivers` / `net` / `security` / `wasm` / `mobile` / `ci` / `docs`
- **改动文件**：
  - 802.11 Wi-Fi WPA2-PSK 4 次握手加密引擎与 USB Bluetooth HCI/BLE 邻近协议：`kernel/src/drivers/wifi.rs`（新增）、`kernel/src/drivers/bt.rs`（新增）、`kernel/src/drivers/mod.rs`
  - 端到端零知识加密云同步（客户端 + 自托管 Python 服务端）：`kernel/src/net/cloud.rs`（新增）、`kernel/src/net/mod.rs`、`tools/wmos_cloud_sync.py`（新增）
  - 苹果式 TCC 隐私权限框架与 ChaCha20-Poly1305 系统钥匙串：`kernel/src/auth/keychain.rs`（新增）、`kernel/src/auth/mod.rs`
  - 纯 Rust WebAssembly 1.0 MVP 解释器与 Chrome `<canvas>` 2D 绘图：`kernel/src/user/wasm.rs`（新增）、`kernel/src/user/mod.rs`、`kernel/src/gfx/browser.rs`、`kernel/src/fs/mod.rs`
  - 安卓 `WMOS-Launcher.apk v36.0.0` 双架构（`x86_64` / 原生 `ARM64`）启动切换：`android/wmos-launcher/src/com/wmos/launcher/MainActivity.java`、`android/wmos-launcher/AndroidManifest.xml`
  - 新增 `wifi`/`bt`/`cloud`/`keychain`/`privacy`(`tccdb`)/`wasm` 命令（总计 `175` 条命令，`sw_vers` `36.0.0` / `26M3600`）与全仓库 `v36.0.0` 双架构同步、7 阶段 CI 实测与文档同步：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/{arch/syscall,installer,gfx/{apps,calendar,codec,desktop,kiosk,plugin},net/{httpd,superdev,tls},pkg/mod}.rs`、`kernel-aarch64/src/main.rs`、`.github/workflows/build.yml`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **802.11 WPA2-PSK 4 次握手 & USB 蓝牙 HCI/BLE（`wifi.rs`、`bt.rs`）**：实现纯 Rust SHA-1 / HMAC-SHA1 / PBKDF2-HMAC-SHA1 (4096 轮 IEEE 802.11i 官方向量通过) / PRF-384 PTK / EAPOL-Key MIC 验签自检与 USB 蓝牙 HCI v5.x 封包 / BLE 广告解码自检。
  - **零知识 E2EE 云同步（`cloud.rs`、`wmos_cloud_sync.py`）**：基于 PBKDF2-HMAC-SHA256 + ChaCha20-Poly1305 实现客户端零知识密文同步（`cloud login|push|pull|status`），配套发布零依赖 Python 3 服务端。
  - **TCC 应用隐私权限与 ChaCha20-Poly1305 系统钥匙串（`keychain.rs`）**：持久化静态加密 `/disk/keychain.enc`（`WMOS-KC1:`）与 `/disk/tcc.cfg` 权限策略（`keychain`/`privacy`）。
  - **纯 Rust WebAssembly 1.0 MVP 解释器 + Chrome `<canvas>` 2D + 安卓双架构 APK（`wasm.rs`、`browser.rs`、`MainActivity.java`）**：支持解码运行标准 `.wasm` 模块（预置 `/home/wmos/Code/fib.wasm`）与网页 `<canvas>` 2D 光栅化；安卓启动器新增 `x86_64` 与原生 `ARM64` 架构切换。
  - **7 阶段双架构 QEMU CI 实测（`verify-qemu.sh`）**：实测 Wi-Fi WPA2 自检与配置、蓝牙 HCI/BLE 自检、`keychain set/get`（断言 `::/keychain.enc` 仅存密文）、`privacy revoke/check/grant`（断言 `::/tcc.cfg`）、`wasm run /home/wmos/Code/fib.wasm fib 12`（`res=144`）、Chrome `/canvas.html`（`ops=2`）、零知识云同步全闭环（推送→本地删文件→拉取还原且服务端零明文泄漏），以及全部 7 阶段 `x86_64` + `aarch64` 校验。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：**通过（0 errors, 0 warnings）**；静态卫生检查 `SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、Python AST 全通过（含 `tools/wmos_cloud_sync.py` 与 `verify-qemu.sh` 内嵌脚本）。
  - GitHub Actions 7 阶段双架构 CI（[Run #50455141891](https://github.com/wmsir/wmos/actions/runs/50455141891)）：**全绿通过（`12m3s`）**——实测 `wifi wpa2 selftest ok pmk=f42c6fc52df0ebef`、`bt hci ok`、`keychain set/get`（`::/keychain.enc` 仅存密文）、`privacy revoke/check/grant`（`::/tcc.cfg`）、`wasm run fib 12 -> 144`、`chrome canvas ok w=200 h=100 ops=2`、`cloud push/pull` 零明文云同步闭环、签名版双架构 `WMOS-Launcher.apk v36.0.0` 及 Stage 7 `qemu-system-aarch64` 原生 ARM64 微内核全流程；独立 4 屏视觉审计签发 **`VERDICT: SHIP`**。

---

## [v35.0.0] - 2026-12-19

- **变更类型**：`feat` / `fs` / `drivers` / `arch` / `arm64` / `ci` / `docs`
- **改动文件**：
  - 原生纯 Rust Linux `ext4` 读写文件系统（`/ext4/`）：`kernel/src/fs/ext4.rs`（新增）、`kernel/src/fs/mod.rs`
  - `VirtIO-GPU` (`0x1AF4:0x1050`) 2D 硬件显示驱动与 CPUID/ACPI 电源管理：`kernel/src/drivers/virtio_gpu.rs`（新增）、`kernel/src/drivers/mod.rs`、`kernel/src/arch/power.rs`（新增）、`kernel/src/arch/mod.rs`、`kernel/src/main.rs`
  - 原生 `aarch64-unknown-none` ARM64 微内核 crate：`kernel-aarch64/{Cargo.toml,.cargo/config.toml,linker.ld,src/main.rs,src/sha256.rs}`（新增）
  - 新增 `ext4`、`power`、`gpu` 命令（总计 `169` 条命令，`sw_vers` `35.0.0` / `26M3500`）与全仓库 `v35.0.0` 同步、7 阶段 CI 实测与文档同步：`kernel/src/shell.rs`、`kernel/src/{arch/syscall,installer,gfx/{apps,browser,calendar,codec,desktop,kiosk,plugin},net/{httpd,superdev,tls},pkg/mod}.rs`、`.github/workflows/build.yml`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`android/wmos-launcher/AndroidManifest.xml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **纯 Rust `#![no_std]` Linux `ext4` 读写文件系统（`fs/ext4.rs`、`fs/mod.rs`）**：完整支持 `ext4` Superblock (`0xEF53`)、BGDT、Extent Tree (`0xF30A`)、Inode/Block 位图分配、目录项拆分追加与 `/ext4/` 自动挂载及 `ext4 [info|ls|cat]` 命令。
  - **`VirtIO-GPU` 2D 硬件显示驱动与 CPUID/ACPI 电源管理（`virtio_gpu.rs`、`power.rs`）**：实现 `GET_DISPLAY_INFO` → `RESOURCE_CREATE_2D` → `RESOURCE_ATTACH_BACKING` → `SET_SCANOUT` → `TRANSFER_TO_HOST_2D` → `RESOURCE_FLUSH` 硬件链路及 `gpu [info|flush]`、`power [status|perf|balanced|eco]` 命令。
  - **原生 `aarch64-unknown-none` ARM64 微内核（`kernel-aarch64/`）**：交付支持 PL011 UART、ARM Generic Timer、VirtIO-MMIO 探测、纯 Rust SHA-256、交互式 `wsh-arm64` Shell 与 ARM PSCI `SYSTEM_OFF` 关机的真实 ARM64 内核，CI 自动打包发布 `wmos-aarch64.bin` 与 `wmos-aarch64-avf.tar.gz`（Release 资产增至 `16` 项）。
  - **7 阶段 QEMU CI 实测（`verify-qemu.sh`、`.github/workflows/build.yml`）**：UEFI Boot #1 挂载真实 `mkfs.ext4` 镜像校验读写并由宿主机 `debugfs` 回读 `/from_wmos.txt`；Stage 4 挂载 `-device virtio-gpu-pci` 校验 2D 硬件 Flush；新增 Stage 7 使用 `qemu-system-aarch64 -M virt -cpu cortex-a72` 真机引导 `dist/wmos-aarch64.elf` 并交互校验至 PSCI 关机。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST=OK`（`VERIFY_PY_BLOCKS_OK=9`）。
  - GitHub Actions `main` 分支 7 阶段双架构 CI：[Run #50452454162](https://github.com/wmsir/wmos/actions/runs/50452454162) 全绿通过（实测 Linux `ext4` 读写 + Ubuntu `debugfs` 回读 `/from_wmos.txt`、`VirtIO-GPU` 2D 硬件 `scanout=1280x800 flush=ok` + `gpu flush`、CPUID/ACPI 电源配置管理、Stage 7 `qemu-system-aarch64 -M virt -cpu cortex-a72` 真机引导原生 ARM64 内核 `wmos-aarch64.elf` 执行 `uname`/`cpuinfo`/`timer`/`virtio`/`sha256`/`poweroff` PSCI 关机，并打包发布 `wmos-aarch64.bin` + `wmos-aarch64-avf.tar.gz`）。
  - 独立只读视觉 QA 终审 4 张 UEFI 实机截图（`boot-preview-v35.png`、`ipados-preview-v35.png`、`ios-preview-v35.png`、`kiosk-preview-v35.png`）：全部零缺字、零错位、零旧版本残留，签发 `VERDICT: SHIP`。

---

## [v34.0.0] - 2026-12-19

- **变更类型**：`feat` / `kernel` / `ipc` / `gfx` / `sdk` / `ci` / `docs`
- **改动文件**：
  - 原生 Ring-3 WindowServer 图形合成 IPC、C99 GUI SDK 与示例程序：`kernel/src/gfx/winsrv.rs`（新增）、`kernel/src/gfx/mod.rs`、`kernel/src/gfx/desktop.rs`、`user/sdk/include/wmos_gui.h`（新增）、`user/demos/gui_demo.c`（新增）、`kernel/src/fs/mod.rs`
  - POSIX `AF_UNIX` 套接字 / `poll` / `epoll` / 共享 `CR3` `SYS_clone` 线程 / `futex` / `SYS_WMOS_WIN_*` 与异步后台进程队列：`kernel/src/arch/syscall.rs`、`kernel/src/user/proc.rs`、`user/ipc_test.c`（新增）
  - 新增 `ipctest`、`winsrv` 与 `spawn <elf> &` 异步后台语法及全仓库 `v34.0.0` 同步：`kernel/src/shell.rs`（`166` 条命令，`sw_vers` `34.0.0` / `26M3400`）、`kernel/src/{main,installer,gfx/{apps,browser,calendar,codec,kiosk,plugin},net/{httpd,superdev,tls},pkg/mod}.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`android/wmos-launcher/AndroidManifest.xml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **完整 POSIX IPC + 共享 `CR3` 多线程 + 异步后台 Ring-3 进程（`syscall.rs`、`proc.rs`、`ipc_test.c`）**：实现 `AF_UNIX`（`socket`/`bind`/`listen`/`connect`/`accept`/`accept4`/`socketpair`/`sendto`/`recvfrom`）、`poll`/`ppoll`、`epoll_create`/`epoll_create1`/`epoll_ctl`/`epoll_wait`/`epoll_pwait`、`futex` 与 `SYS_clone` 真实 Ring-3 共享地址空间线程（`enter_user_thread_trampoline`）；`spawn <elf> &` 将 Ring-3 进程排入异步后台队列并在桌面事件循环中无阻塞执行（`[wmos] proc bg start/done`）。
  - **原生 Ring-3 WindowServer 窗口合成器与 C99 GUI App SDK（`winsrv.rs`、`desktop.rs`、`wmos_gui.h`、`gui_demo.c`）**：实现最多 8 窗口的外部 Ring-3 合成器（macOS Sequoia 抗锯齿标题栏、交通灯关闭、拖拽、RGB32 像素表面提交与键鼠事件投递），新增 `510..=513` 系统调用、`/disk/sdk/include/wmos_gui.h` 与 `/home/wmos/Code/gui_demo.c` 及 `winsrv [list|close <id>|clear]` 命令。
  - **6 阶段 QEMU CI 全链路验证（`verify-qemu.sh`）**：编译纯 `x86-64-v1` `/disk/bin/ipc_test.elf` 并实测 `ipctest`（验证 `AF_UNIX`/`poll`/`epoll`/`clone`/`futex` 输出 `IPC_TEST_PASS`）、实测 `spawn /disk/bin/hello.elf &` 异步后台完成、实测本机 TinyCC 编译 `cc /home/wmos/Code/gui_demo.c -o /disk/bin/gui_demo.elf` 并运行 `gui_demo` 与 `winsrv list`/`winsrv close 1`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST=OK`（`VERIFY_PY_BLOCKS_OK=8`）。
  - GitHub Actions `main` 分支 6 阶段 CI：[Run #50448987924](https://github.com/wmsir/wmos/actions/runs/50448987924) 全绿通过（实测 `ipctest` 输出 `IPC_TEST_PASS unix=ok poll=ok epoll=ok clone_tid=140 magic=42 futex=ok msg=THREAD-UNIX-OK`、`spawn /disk/bin/hello.elf &` 异步后台完成、本机 TinyCC 编译 `gui_demo.c` 并运行验证 `winsrv open/present/list/close` 与 `GUI_DEMO_PASS` 及全部 6 阶段 UEFI/BIOS/VirtIO/Portrait/NVMe 校验）。
  - 独立只读视觉 QA 终审 4 张 UEFI 实机截图（`boot-preview-v34.png`、`ipados-preview-v34.png`、`ios-preview-v34.png`、`kiosk-preview-v34.png`）：全部零缺字、零错位、零旧版本残留、零残留外部窗口，签发 `VERDICT: SHIP`。

---

## [v33.0.0] - 2026-12-19

- **变更类型**：`feat` / `ui` / `net` / `audio` / `media` / `ci` / `docs`
- **改动文件**：
  - 全量 GB2312 一级汉字字库（`3,785` 字模）与多音节连续整句拼音 IME + 自学习词频：`tools/gen_cjk_font.ps1`、`kernel/src/gfx/font_cjk.rs`、`kernel/src/gfx/ime.rs`
  - Chrome v3 持久化 Cookie Jar（`/disk/cookies.cfg`）、RFC 1952 GZIP/Chunked 解码、HTTP 3xx 重定向、TCP 4 段滑动窗口流水线与 RTO 重传、QuickJS `fetch(url)` 实时网络桥接与 CSS Box Model：`kernel/src/net/cookie.rs`（新增）、`kernel/src/net/mod.rs`、`kernel/src/gfx/png.rs`、`kernel/src/net/tcp.rs`、`kernel/src/net/tls.rs`、`kernel/src/gfx/browser.rs`
  - 4 通道 16-bit 饱和软件混音器与双缓冲视频流预取：`kernel/src/drivers/audio.rs`、`kernel/src/gfx/player.rs`
  - CLI 扩展（`chrome cookies [clear]`、`audio mixtest`、`ime test` 输出 `top=`）、`kmain` 开机加载 Cookie Jar 与全仓库 `v33.0.0` 同步：`kernel/src/main.rs`、`kernel/src/shell.rs`（`164` 条命令，`sw_vers` `33.0.0` / `26M3300`）、`kernel/src/{installer,arch/syscall,fs/mod,gfx/{apps,calendar,codec,desktop,kiosk,plugin},net/{httpd,superdev},pkg/mod}.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`android/wmos-launcher/AndroidManifest.xml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **GB2312 一级 `3,785` 字中文全字库 + 连续整句拼音（`gen_cjk_font.ps1`、`font_cjk.rs`、`ime.rs`）**：将点阵中文字库由 `1,272` 字扩至 `3,785` 字（覆盖全部 GB2312 一级汉字与 UI 符号）；`PinyinIme` 词库扩至 140 组高频词、缓冲扩至 32 字符，新增动态规划多音节连续整句切分（如 `woshizhongguoren -> 我是中国人`）与内存自学习词频排序。
  - **Chrome v3 + TCP 滑动窗口 + 持久化 Cookie + GZIP/Chunked + QuickJS `fetch()`（`cookie.rs`、`png.rs`、`tcp.rs`、`tls.rs`、`browser.rs`）**：实现 `/disk/cookies.cfg` 持久化 Cookie Jar（`chrome cookies [clear]`）、RFC 1952 GZIP 与 Chunked 传输自动解码（`[wmos] http gzip ok`）、301/302/303/307/308 自动重定向、4 段滑动窗口流水线 + 60-tick RTO 重传以及 QuickJS 双通道实时 `fetch(url)` HTTP/HTTPS 桥接（`[wmos] chrome fetch ok`、`[wmos] chrome fetch dom ok`）。
  - **4 通道软件混音器与双缓冲视频流预取（`audio.rs`、`player.rs`）**：在 `push_dma_chunk` 集成 4 通道 48 kHz 16-bit 饱和软件混音并新增 `audio mixtest`（`[wmos] audio mixer ok channels=2`）；`MediaPlayerApp` 新增 `prefetched_window` 在当前窗口播放至中点时预解码下一窗口并实现零等待切换。
  - **6 阶段 QEMU CI 实测（`verify-qemu.sh`）**：新增 `/gzip.html`（真 `gzip.compress` + `Transfer-Encoding: chunked`）、`/login` + `/profile`（Cookie 鉴权与 `mtools` 回读 `::/cookies.cfg`）、`/api/hello` + `/fetch.html`（QuickJS `fetch()`）、`ime test woshizhongguoren`（断言 `top=我是中国人`）及 `audio mixtest`。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`3,785` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings（`ELF_BYTES=2784040`）；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST=OK`（`VERIFY_PY_BLOCKS_OK=8`）。
  - GitHub Actions `main` 分支 6 阶段 CI：[Run #50445421072](https://github.com/wmsir/wmos/actions/runs/50445421072) 首次推送全绿通过（实测 `ime test woshizhongguoren` 输出 `top=我是中国人`、`/gzip.html` RFC 1952 GZIP+Chunked 解码、`/login` -> `/profile` Cookie 鉴权与 `mtools` 回读 `::/cookies.cfg`、`/fetch.html` QuickJS 实时 `fetch('/api/hello')`、`audio mixtest` 4 通道饱和混音器及全 6 阶段 UEFI/BIOS/VirtIO/Portrait/NVMe 校验）。
  - 独立只读视觉 QA 终审 4 张 UEFI 实机截图（`boot-preview-v33.png`、`ipados-preview-v33.png`、`ios-preview-v33.png`、`kiosk-preview-v33.png`）：全部零缺字、零错位、零旧版本残留，签发 `VERDICT: SHIP`。

---

## [v32.0.0] - 2026-12-19

- **变更类型**：`feat` / `media` / `toolchain` / `mobile` / `ci` / `docs`
- **改动文件**：
  - 长视频分块连续流式播控与帧级精确时间轴跳转：`user/wmos_ffdec.c`、`kernel/src/gfx/player.rs`、`scripts/build-images.sh`
  - 多文件 C99 工程编译与原生 `make` 构建工具及示例工程：`kernel/src/user/cc.rs`、`kernel/src/fs/mod.rs`、`kernel/src/shell.rs`（`164` 条命令，`sw_vers` `32.0.0` / `26M3200`）
  - 安卓 `WMOS-Launcher.apk v32.0.0` 原生内置超级终端 LAN 伴侣面板（UDP `:19996` 自动发现/剪贴板 + TCP `:19997` SAF 隔空投送）：`android/wmos-launcher/AndroidManifest.xml`、`android/wmos-launcher/src/com/wmos/launcher/MainActivity.java`
  - 全仓库 `v32.0.0` 版本同步、6 阶段 CI 实测与文档同步：`kernel/src/{main,installer,arch/syscall,gfx/{apps,browser,calendar,codec,desktop,kiosk,plugin},net/{httpd,superdev},pkg/mod}.rs`、`scripts/verify-qemu.sh`、`tools/*`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **突破 32 帧窗口上限的连续分块长视频流式播控（`wmos_ffdec.c`、`player.rs`、`shell.rs`）**：在 FFmpeg 解码插件增加帧级精确 `start_ms` PTS 跳过；播放器在播完当前 16 帧窗口后自动无缝解码并衔接下一时间窗，支持任意总时长视频连续播放与全局时间轴任意拖动跳转，新增 `play --stream <path>`（输出 `[wmos] media stream window` 与 `[wmos] media stream ok`）。
  - **多文件 C99 工程编译与原生 `make` 工具（`cc.rs`、`fs/mod.rs`、`shell.rs`）**：升级 `cc`/`gcc`/`tcc` 支持多 `.c` 源文件联合静态编译并自动附加 `-I<dir>`；新增 `make [clean] [dir]` 解析 `Makefile`（`TARGET`/`SRCS`/`CFLAGS`）；预置多文件 C99 工程 `/home/wmos/Code/project/{Makefile,math_util.h,math_util.c,main.c}`，构建产物 `/disk/bin/wmos_calc.elf` 可直接作为系统原生命令运行。
  - **安卓 `WMOS-Launcher.apk` 原生超级终端 LAN 伴侣（`MainActivity.java`、`AndroidManifest.xml`）**：零外部依赖纯 Android SDK 内置局域网超级终端控制卡，支持一键发现电脑端 WMOS（UDP `:19996`）、推送安卓系统剪贴板至 WMOS 及通过 SAF 文件选择器经 TCP `:19997` (`WMOS-DROP1`) 隔空投送任意文件。
  - **6 阶段 QEMU CI 全链路验证（`verify-qemu.sh`）**：将 `high_aac.mp4` 扩为 3.6 秒多窗视频并实测 `play --stream /disk/Media/high_aac.mp4` 跨窗解码（`chunks=2`），实测 `make /home/wmos/Code/project` 构建 2 文件工程并运行 `wmos_calc` 验证输出 `MultiFile C99 OK gcd=21 fact12=479001600`，同时构建签名 `WMOS-Launcher.apk v32.0.0`。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`1,272` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`VERIFY_PY_BLOCKS_OK=8`。
  - GitHub Actions `main` 分支 6 阶段 CI：[Run #50434490816](https://github.com/wmsir/wmos/actions/runs/50434490816) 首次推送全绿通过（实测 `play --stream /disk/Media/high_aac.mp4` 连续多窗流式解码 `chunks=2`、`make /home/wmos/Code/project` 多文件 C99 构建并原生运行 `wmos_calc` 输出 `MultiFile C99 OK gcd=21 fact12=479001600`、构建签名 `WMOS-Launcher.apk v32.0.0` 及全部 6 阶段 UEFI/BIOS/VirtIO/Portrait/Bare-Metal NVMe 校验）。
  - 独立只读视觉 QA 终审 4 张 UEFI 实机截图（`boot-preview-v32.png`、`ipados-preview-v32.png`、`ios-preview-v32.png`、`kiosk-preview-v32.png`）：全部零缺字、零错位、零旧版本残留，签发 `VERDICT: SHIP`。

---

## [v31.0.0] - 2026-12-19

- **变更类型**：`feat` / `crypto` / `ui` / `fs` / `ci` / `docs`
- **改动文件**：
  - 纯 Rust `#![no_std]` 全算法 WebPKI TLS 1.3 验签（RSA-2048/4096 PKCS#1 v1.5 & RSASSA-PSS-SHA256 + NIST P-256 ECDSA-SHA256）：`kernel/src/crypto/rsa.rs`（新增）、`kernel/src/crypto/p256.rs`（新增）、`kernel/src/crypto/mod.rs`、`kernel/src/crypto/x509.rs`、`kernel/src/crypto/ca.rs`、`kernel/src/net/tls.rs`、`kernel/src/main.rs`
  - macOS Sequoia 调度中心（Mission Control 虚拟桌面 Spaces 1..4）与毛玻璃苹果音量 HUD 胶囊：`kernel/src/drivers/keyboard.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/desktop.rs`
  - 影音播放器相册网格视图、一键隔空投送（AirDrop）与 USB 3.0 优盘备份还原/安全弹出重挂：`kernel/src/gfx/player.rs`、`kernel/src/fs/mod.rs`、`kernel/src/shell.rs`（`163` 条命令，`sw_vers` `31.0.0` / `26M3100`）
  - 全仓库 `v31.0.0` 版本同步、6 阶段 CI 三套真实 OpenSSL（Ed25519 / RSA-2048 / NIST P-256）TLS 1.3 对联与文档同步：`kernel/src/{installer,arch/syscall,gfx/{apps,browser,calendar,codec,kiosk},net/{httpd,superdev},pkg/mod}.rs`、`scripts/{build-images,verify-qemu}.sh`、`tools/*`、`android/wmos-launcher/*`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **纯 Rust `#![no_std]` WebPKI RSA-2048/4096 & NIST P-256 ECDSA TLS 1.3 全覆盖（`rsa.rs`、`p256.rs`、`x509.rs`、`ca.rs`、`tls.rs`）**：实现 64-bit limb CIOS 蒙哥马利模幂、RFC 8017 PKCS#1 v1.5 + RSASSA-PSS-SHA256（MGF1-SHA256）以及 NIST P-256 4-limb 蒙哥马利 + Jacobian 射影坐标 ECDSA-SHA256 验签，开机自检输出 `[wmos] crypto rsa selftest ok` 与 `[wmos] crypto p256 selftest ok`；升级 X.509 SPKI 解析、CA 证书链验签与 TLS 1.3 `CertificateVerify` 验签，完整支持全球主流网站使用的 RSA-2048/4096、ECDSA P-256 与 Ed25519 证书链。
  - **macOS 调度中心虚拟桌面（Spaces 1..4）与苹果音量 HUD（`desktop.rs`、`plugin.rs`、`keyboard.rs`）**：支持 `F6`、`Ctrl+1..4`、顶栏 `[桌1..桌4]`/`[S1..S4]` 徽章及 `space <1..4|overview>` 切换 4 套独立虚拟桌面并展示全屏 Mission Control 概览；调整音量/静音时自动弹出 16 格毛玻璃苹果音量 HUD 胶囊。
  - **相册网格、一键隔空投送、优盘系统备份还原与安全弹出（`player.rs`、`fs/mod.rs`、`shell.rs`）**：影音播放器新增 `[相册]` 3 列照片网格与 `[投送]` 一键局域网隔空投送；新增 `usb eject`/`usb mount` 安全弹出与重挂以及 `backup save|restore [/usb/wmos-backup.cfg]` 系统配置/提醒/根 CA 一键备份还原。
  - **6 阶段 QEMU CI 全链路实测（`verify-qemu.sh`）**：新增 OpenSSL RSA-2048 CA+Leaf TLS 1.3 服务端（`:18444`）与 NIST P-256 CA+Leaf TLS 1.3 服务端（`:18445`），真机实测 `ca verify` 与 `curl https://` 均输出 `trust=CA-VERIFIED ca_sig=true cv_sig=true`（`sig_alg=rsa-pss-sha256` / `sig_alg=ecdsa-p256-sha256`），并端到端实测 `space 2`/`space overview`/`space 1`、`play gallery`、`backup save /usb/wmos-backup.cfg`、`usb eject`/`usb mount`、`backup restore` 及宿主机 `mtools` 回读 `::/wmos-backup.cfg`。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`1,268` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`、`HYGIENE_HITS=0`、`PY_AST=OK`。
  - GitHub Actions `main` 分支 6 阶段 CI：[Run #50432022454](https://github.com/wmsir/wmos/actions/runs/50432022454) 首次推送全绿通过（实测 OpenSSL RSA-2048 `:18444` 与 NIST P-256 `:18445` TLS 1.3 `trust=CA-VERIFIED ca_sig=true cv_sig=true`、Mission Control 虚拟桌面 `space 1..2/overview`、相册网格 `play gallery`、`backup save/restore /usb/wmos-backup.cfg`、`usb eject/mount` 及宿主机 `mtools` 回读校验）。
  - 独立只读视觉 QA 终审 4 张 UEFI 实机截图（`boot-preview-v31.png`、`ipados-preview-v31.png`、`ios-preview-v31.png`、`kiosk-preview-v31.png`）：全部零缺字、零错位、零旧版本残留，签发 `VERDICT: SHIP`。

---

## [v30.0.0] - 2026-12-19

- **变更类型**：`feat` / `drivers` / `ui` / `net` / `ci` / `docs`
- **改动文件**：
  - 真实 PCIe xHCI USB 3.0 Mass Storage（BOT/SCSI）驱动与即插即用 `/usb/` FAT32 优盘：`kernel/src/drivers/xhci.rs`、`kernel/src/drivers/block.rs`、`kernel/src/fs/fat32.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`
  - 真实 ACPI FADT（`"FACP"`）+ DSDT `_S5` 硬件电源控制：`kernel/src/arch/acpi.rs`、`kernel/src/arch/cpu.rs`、`kernel/src/main.rs`
  - 原生苹果 `日历与提醒 Calendar`（Dock #13，`Calendar.app`）、`/disk/reminders.cfg` 持久化与灵动岛实时倒计时：`kernel/src/gfx/calendar.rs`（新增）、`kernel/src/gfx/mod.rs`、`kernel/src/gfx/icons.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/shortcuts.rs`、`kernel/src/pkg/mod.rs`、`kernel/src/gfx/font_cjk.rs`（`1,268` 字模）
  - Chrome 浏览器 v2 引擎（CSS 样式卡片 + 远程 `<img>` + 交互式 `<form>`/`<input>`/`<button onclick>` QuickJS DOM 联动 + HTTP/HTTPS `POST` + 网页文件下载）：`kernel/src/gfx/browser.rs`、`kernel/src/net/tcp.rs`、`kernel/src/net/tls.rs`
  - 新增 `usb`/`calendar`/`remind`/`timer`/`acpi` 及 `chrome load|input|click|submit|download` 命令与全仓库 `v30.0.0` 同步：`kernel/src/shell.rs`（`161` 条命令，`sw_vers` `30.0.0` / `26M3000`）、`kernel/src/arch/syscall.rs`、`kernel/src/gfx/{codec,kiosk}.rs`、`kernel/src/net/{httpd,superdev}.rs`、`kernel/src/installer.rs`、`user/wmos_qjs.c`、`tools/*`、`android/wmos-launcher/*`
  - 6 阶段 QEMU CI 真机对联校验与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **PCIe USB 3.0 优盘即插即用（`xhci.rs`、`block.rs`、`fat32.rs`、`fs/mod.rs`）**：完整实现 xHCI Bulk-Only Transport（CBW/Data/CSW）与 SCSI `INQUIRY`/`READ CAPACITY(10)`/`READ(10)`/`WRITE(10)`，补齐 MBR/GPT Basic Data/超级软盘 FAT32 自动挂载至 `/usb/`，Finder 侧栏新增「USB 优盘」，终端新增 `usb`/`blktest usb`/`ls /usb`。
  - **ACPI FADT + DSDT `_S5` 硬件电源管理（`acpi.rs`、`cpu.rs`）**：真实解析 FADT `PM1a_CNT_BLK`、DSDT `_S5` 与 `RESET_REG`，让物理 PC 与 QEMU 均支持硬件级关机/重启及 `acpi` 诊断。
  - **苹果原生 `日历 Calendar`（Dock #13）与灵动岛实时专注计时（`calendar.rs`、`icons.rs`、`plugin.rs`、`desktop.rs`）**：动态日期图标、纯整数月历、支持全局中文拼音与 `/disk/reminders.cfg` 持久化的提醒事项、实时联动 iOS 18 灵动岛的番茄专注倒计时与智能叠放/通知中心待办同步。
  - **Chrome 浏览器 v2 引擎（`browser.rs`、`tcp.rs`、`tls.rs`）**：支持内联 CSS 卡片、远程 HTTP/HTTPS `<img src>` 实时拉取渲染、可编辑 `<input>`（支持全局拼音）、`<button onclick>` Ring-3 QuickJS DOM 回调、真实 HTTP/HTTPS `POST` 表单提交与 `/home/wmos/Downloads/` 网页下载。
  - **6 阶段 CI 实测（`verify-qemu.sh`）**：将 `usb-test.img` 格式化为真实 36 MiB FAT32 优盘并预置 `USB_HELLO.TXT`，在 QEMU 中验证 xHCI 优盘读/写并经宿主机 `mtools` 回读校验 `::/from_wmos.txt`；实测 `/app.html` 远程 `/logo.png` 加载、QuickJS DOM 按钮点击、HTTP `POST /submit`、`/sample.txt` 下载、`/disk/reminders.cfg` 持久化与 ACPI FADT。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`1,268` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`。
  - GitHub Actions `main` 分支 6 阶段 CI：[Run #50428416442](https://github.com/wmsir/wmos/actions/runs/50428416442) 全绿通过（实测 xHCI USB 3.0 36 MiB 优盘读写 + `mtools` 回读 `::/from_wmos.txt`、Chrome v2 远程 `/logo.png` + QuickJS DOM 点击 + HTTP `POST /submit` + `/sample.txt` 下载、ACPI FADT、`/disk/reminders.cfg` 冷重启持久化与 Android Launcher APK）。
  - 独立只读视觉 QA 终审 4 张 UEFI 实机截图（`boot-preview-v30.png`、`ipados-preview-v30.png`、`ios-preview-v30.png`、`kiosk-preview-v30.png`）：全部零缺字、零错位、零旧版本残留，签发 `VERDICT: SHIP`。

---

## [v29.0.0] - 2026-12-18

- **变更类型**：`feat` / `ui` / `net` / `mobile` / `ci` / `docs`
- **改动文件**：
  - 系统级全局中文拼音输入法与软键盘中文候选条：`kernel/src/gfx/ime.rs`、`kernel/src/gfx/vkb.rs`、`kernel/src/gfx/chat.rs`、`kernel/src/gfx/browser.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/font_cjk.rs`（`1,266` 字模）
  - 真实 IPv4 局域网超级终端总线（UDP `:19996` 发现/剪贴板/流转 + TCP `:19997` 双向隔空投送）与跨平台伴侣端：`kernel/src/net/superdev.rs`（新增）、`kernel/src/net/mod.rs`、`kernel/src/main.rs`、`tools/wmos_superdevice.py`（新增）
  - 鸿蒙式超级终端雷达面板、iOS 18 智能叠放 3 卡片小组件、滑动手势与主屏图标编辑重排：`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/color.rs`
  - 新增 `superdev`/`airdrop`/`drop`/`ime` 命令与全仓库 `v29.0.0` 版本同步：`kernel/src/shell.rs`（`156` 条命令，`sw_vers` `29.0.0` / `26M2900`）、`kernel/src/arch/syscall.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/{codec,kiosk}.rs`、`kernel/src/net/httpd.rs`、`kernel/src/installer.rs`、`user/wmos_qjs.c`、`tools/{wmos_agent_sdk.py,wmos_flash_usb.ps1,android/wmos_android_launcher.sh}`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`
  - 6 阶段 CI 实测真实伴侣设备双向互联与文档同步：`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **系统级全局中文拼音输入法 + 触控软键盘中文候选条（`ime.rs`、`vkb.rs`、`desktop.rs`、`chat.rs`、`browser.rs`、`apps.rs`）**：升级 `PinyinIme` 支持 76 组高频多字中文词组 + 350+ 完整 A–Z 音节与前缀联想翻页（字库扩至 `1,266` 字模），`Ctrl+Space` 或软键盘 `[中/EN]` 全局生效于 QQ、Chrome、便签、Finder 重命名与 Spotlight，配备毛玻璃浮动选词条与软键盘顶部 iOS 风格候选栏，macOS 顶栏同步亮起翡翠绿 `[拼]` 状态徽章。
  - **真·局域网超级终端、隔空投送（WMOS Drop）、通用剪贴板与任务流转（`net/superdev.rs`、`tools/wmos_superdevice.py`）**：基于 UDP `:19996` + 双向非阻塞 TCP `:19997` 实现真实跨设备局域网发现、双向通用剪贴板同步、双向二进制文件隔空投送（入站直存 `/home/wmos/Downloads/`）与跨设备任务流转；交付跨平台 Python 伴侣脚本 `tools/wmos_superdevice.py`（并随 PC/安卓套件一并发布）以及鸿蒙式毛玻璃超级终端可视化雷达面板。
  - **iOS 18 智能叠放小组件、触摸滑动手势与图标编辑重排（`plugin.rs`、`desktop.rs`）**：左上角 2×2 小组件支持点按轮换「时钟监控 / 天气日历 22°C / 超级终端在线雷达」；支持主屏左右滑切页、顶边下拉呼出控制中心/通知中心、底边上滑回主屏以及右键/`device edit` 进入主屏图标交换重排模式。
  - **6 阶段 QEMU CI 真机对联验证（`verify-qemu.sh`）**：UEFI Boot #1 启动真实宿主机伴侣节点 `CI-Phone`，端到端实测 UDP 发现、双向通用剪贴板同步、WMOS→宿主机（`/notes.txt`）与宿主机→WMOS（经 `hostfwd :29997 -> :19997`）双向 TCP 隔空投送文件、任务流转、全局拼音 `ime test nihao`、iOS 智能叠放与编辑模式。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`1,266` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`；`wmos_flash_usb.ps1 -ListOnly` 与全部 Python 脚本/内嵌块 `ast.parse` 校验通过。
  - GitHub Actions `main` 分支 6 阶段 CI：[Run #50286520846](https://github.com/wmsir/wmos/actions/runs/50286520846) 全绿通过（含真实宿主机伴侣节点 `CI-Phone` 双向 UDP `:19996` 发现/剪贴板/任务流转、双向 TCP `:19997` 隔空投送 `/notes.txt` 与 `airdrop_in.txt`、全局拼音 `ime test nihao`、iOS 智能叠放与编辑模式、Android Launcher APK 与物理机 NVMe 冷启动）。
  - 独立只读视觉 QA 审查 4 张 UEFI 实机截图（`boot-preview-v29.png`、`ipados-preview-v29.png`、`ios-preview-v29.png`、`kiosk-preview-v29.png`）：全部零缺字、零错位、零旧版本残留，签发 `VERDICT: SHIP`。

---

## [v28.0.0] - 2026-12-18

- **变更类型**：`feat` / `ui` / `mobile` / `ux` / `ci` / `docs`
- **改动文件**：
  - 苹果风格毛玻璃触控虚拟软键盘：`kernel/src/gfx/vkb.rs`（新增）、`kernel/src/gfx/mod.rs`
  - 苹果三形态精修（Dock 悬停气泡、iPadOS 拟真台前调度与 50/50↔65/35 分屏抓手、iOS 18 灵动岛告警、高对比图标衬底与第 2 页 App 资源库）：`kernel/src/gfx/plugin.rs`
  - 自适应苹果 4 分类系统设置、窄屏响应式影音/QQ 排版与终端软换行：`kernel/src/gfx/apps.rs`、`kernel/src/gfx/player.rs`、`kernel/src/gfx/chat.rs`
  - 多端接力 Continuity Handoff、通知中心与小组件抽屉、真实全局屏幕亮度调光、触控可解锁毛玻璃锁屏与控制中心升级：`kernel/src/gfx/desktop.rs`
  - `device` 多端触控 CLI 扩展、版本同步与中文字库刷新：`kernel/src/shell.rs`（`152` 条命令，`sw_vers` `28.0.0` / `26M2800`）、`kernel/src/main.rs`、`kernel/src/arch/syscall.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/{codec,kiosk,font_cjk}.rs`（`975` 字模）、`kernel/src/net/httpd.rs`、`kernel/src/installer.rs`、`user/wmos_qjs.c`、`tools/wmos_agent_sdk.py`、`tools/wmos_flash_usb.ps1`、`tools/android/wmos_android_launcher.sh`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`
  - 打包、6 阶段 QEMU 苹果多端与触控全链路校验及文档同步：`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **苹果触控虚拟软键盘（`gfx/vkb.rs`、`desktop.rs`）**：实现纯整数毛玻璃 QWERTY / `123` 符号双页触控键盘（Shift/Del/Space/Return/Hide），点击直接向任意窗口、Spotlight 与锁屏注入真实 `KeyEvent`（输出 `[wmos] vkb open=true|false`、`[wmos] vkb key ok`），iOS 单应用模式下自动收缩高度避让输入框。
  - **多端无缝接力（Continuity）、通知中心、真实屏幕亮度与触控锁屏（`desktop.rs`、`plugin.rs`）**：`Mac ↔ iPad ↔ iPhone` 热切换时触发 Continuity Handoff（`[wmos] continuity handoff from=<old> to=<new> app=<app>`）并联动 iOS 灵动岛胶囊与通知记录；新增滑出式毛玻璃通知中心与小组件抽屉（时钟日期卡、硬件/接力状态卡、最近通知与 `[清空]`，`[wmos] notif center open=true|false`）；新增全局屏幕亮度调光（`40%..=100%`，`[wmos] display brightness=<pct>`）；锁屏支持触控/鼠标点击解锁、呼出软键盘及手机/平板一键快捷解锁。
  - **macOS / iPadOS 18 / iOS 18 精细视觉打磨与窄屏自适应（`plugin.rs`、`apps.rs`、`player.rs`、`chat.rs`、`desktop.rs`）**：macOS 与 iPadOS Dock 支持悬停图标上浮与毛玻璃名称气泡；iPadOS 台前调度升级为带交通灯的拟真缩略窗、分屏支持 50/50↔65/35 比例切换与垂直毛玻璃分隔抓手、顶栏新增 `[键盘]` 按钮；iOS 18 SpringBoard 图标文字增加高对比深色毛玻璃衬底，新增第 2 页 **App 资源库（App Library）**（3 张 2×2 分类文件夹卡 + Continuity 三端切换卡）与页面指示点（`[wmos] ios page=1|2`）；`SettingsApp` 升级为 4 分类自适应侧栏/顶栏分组卡片；终端新增像素级软换行彻底消除分屏/窄屏裁切；`MediaPlayerApp` 窄窗自动隐藏边栏全幅播放，`ChatApp` 窄窗紧凑化列表宽，`Launchpad` 自适应 3/4/5 列。
  - **`device` CLI 与 6 阶段 CI 扩展（`shell.rs`、`verify-qemu.sh`、`AndroidManifest.xml`）**：`device` 新增 `kb`/`notif`/`page <1|2>`/`brightness <40..100>`/`continuity <on|off>`；Android 启动器 APK 升级至 `28.0.0`（`versionCode 2800`）；UEFI Boot #1 端到端实测 Continuity 三端接力、50/50↔65/35 分屏、虚拟键盘、通知中心、亮度调光与 iOS 第 2 页 App 资源库。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`975` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`；`wmos_flash_usb.ps1 -ListOnly` 与 `verify-qemu.sh` Python `ast.parse` 校验通过。
  - GitHub Actions `main` 分支 6 阶段 CI（初版 [Run #50244311038](https://github.com/wmsir/wmos/actions/runs/50244311038) 与视觉精修版 [Run #50246317177](https://github.com/wmsir/wmos/actions/runs/50246317177)）全部 6 阶段全绿通过，实测 Continuity 三端无缝接力（`macos -> ipados -> ios -> macos`）、iPadOS 50/50↔65/35 分屏、触控虚拟软键盘、通知中心、全局亮度 `85%`/`100%` 与 iOS 第 2 页 App 资源库；全部 4 张实机截图（`boot-preview.png`、`ipados-preview.png`、`ios-preview.png`、`kiosk-preview.png`）均通过独立像素级视觉复审（`VERDICT: SHIP`，零视觉缺陷）。

---

## [v27.0.0] - 2026-12-08

- **变更类型**：`feat` / `drivers` / `installer` / `ci` / `docs`
- **改动文件**：
  - xHCI USB HID Boot Protocol 键鼠实时轮询：`kernel/src/drivers/xhci.rs`、`kernel/src/drivers/keyboard.rs`、`kernel/src/drivers/mouse.rs`、`kernel/src/main.rs`
  - Realtek RTL8168/8111/8169/8136/8125 + RTL8139 与扩展 Intel `e1000e` 主板有线网卡：`kernel/src/mem/pmm.rs`、`kernel/src/drivers/rtl8169.rs`（新增）、`kernel/src/drivers/rtl8139.rs`（新增）、`kernel/src/drivers/e1000.rs`、`kernel/src/drivers/nic.rs`、`kernel/src/drivers/mod.rs`、`kernel/src/drivers/pci.rs`
  - 总线感知高速批处理 FAT32、真实裸机 GPT+FAT32 UEFI 安装器与 `hwcheck` 硬件体检：`kernel/src/fs/fat32.rs`、`kernel/src/drivers/block.rs`、`kernel/src/installer.rs`（新增）、`kernel/src/shell.rs`（`152` 条命令，`sw_vers` `27.0.0` / `26M2700`）、`kernel/src/gfx/font_cjk.rs`（`972` 字模）
  - 版本同步、Windows 安全 U 盘写盘器与物理 PC 指南：`kernel/src/fs/mod.rs`、`kernel/src/arch/syscall.rs`、`kernel/src/gfx/{apps,codec,desktop,kiosk,plugin}.rs`、`kernel/src/net/httpd.rs`、`user/wmos_qjs.c`、`tools/wmos_agent_sdk.py`、`android/wmos-launcher/{AndroidManifest.xml,src/com/wmos/launcher/MainActivity.java}`、`tools/android/wmos_android_launcher.sh`、`tools/wmos_flash_usb.ps1`（新增）、`docs/PC_INSTALL_GUIDE.md`（新增）
  - 打包、6 阶段裸机 PC 自安装 QEMU CI 校验与文档同步：`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **xHCI USB HID Boot 键盘与鼠标实时驱动（`xhci.rs`、`keyboard.rs`、`mouse.rs`、`main.rs`）**：在 `xhci.rs` 中实现配置描述符 HID 解析、`SET_CONFIGURATION`/`SET_PROTOCOL(0)`/`SET_IDLE(0)`、`CONFIGURE_ENDPOINT (TRB_TYPE=12)` 与独立 Interrupt IN Transfer Ring，主循环非阻塞轮询 `xhci::poll_hid()` 解码 Usage Page `0x07` 6 键无冲键盘报告与鼠标相对位移/滚轮，输出 `[wmos] usb hid ok kind=...` 与 `[wmos] usb hid active kind=...`。
  - **Realtek + Intel `e1000e` 实机有线网卡覆盖（`rtl8169.rs`、`rtl8139.rs`、`e1000.rs`、`nic.rs`、`pmm.rs`）**：新增 `pmm::alloc_contiguous_frames` 支撑 32 位连续 DMA 环；新增 Realtek RTL8168/8111/8169/8136/8125 PCIe 千兆网卡驱动（`0xFFFF_B00A_0000_0000`）与 RTL8139 驱动（QEMU `-device rtl8139` 实机 DHCP/Ping 验证），并扩展 Intel `e1000e`（I217/I218/I219/82577/82579/I210/I211 等）PCI ID 与 64 位 BAR0 读取。
  - **真实裸机 GPT+FAT32 UEFI 硬盘安装器与 `hwcheck`（`installer.rs`、`fat32.rs`、`shell.rs`）**：优化 FAT32 批处理写扇区（128x 提速）与 32 KiB 连续簇合并写；实现纯 Rust `#![no_std]` IEEE CRC32 主/备 GPT 分区表、Protective MBR + Limine BIOS Boot 复制、UEFI 合规 FAT32 ESP（`>= 65,525` 簇）格式化、完整 OS 文件复制与安装回执 `/wmos-installed.txt`；新增 `hwcheck`（含 PCI Wi-Fi `0x02:0x80` 诚实提示）与 `install [list | <nvme|ahci|virtio-blk> --yes]`（共 `152` 条命令）。
  - **Windows 安全 U 盘写盘器与 6 阶段 QEMU 裸机自安装 CI（`wmos_flash_usb.ps1`、`PC_INSTALL_GUIDE.md`、`verify-qemu.sh`、`build.yml`）**：新增仅限 `BusType=USB` 非系统盘的 PowerShell 写盘脚本与中文安装指南（Release 资产增至 `14` 项）；CI 新增 `[6/6]` 实测 `usb-kbd`/`usb-mouse` + `rtl8139` DHCP/Ping + `hwcheck 6/6` + `install nvme --yes` 写入空白 64 MiB NVMe 后**彻底拔除源盘仅由目标 NVMe 独立冷启动 OVMF UEFI** 并验证 `/disk/wmos-installed.txt`。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`972` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`；`wmos_flash_usb.ps1 -ListOnly` 与 `verify-qemu.sh` 全量内嵌 Python `ast.parse` 校验通过。
  - GitHub Actions `main` 分支 6 阶段 CI（[Run #48012063223](https://github.com/wmsir/wmos/actions/runs/48012063223)）全绿通过：实测 `usb hid active kind=mouse`、`usb hid active kind=keyboard`、`rtl8139 ok` + `dhcp` + `ping`、`hwcheck ok score=6/6 usb_hid=2 nic=rtl8139 disks=2`、`install ok target=nvme files=46 bytes=9364658 esp_lba=4096 esp_sectors=126943 bios=true` 与独立拔源盘 NVMe UEFI 冷启动（`ahci ok disks=0`、`disk fat32 ok files=46 bus=nvme`、`fs cat disk/wmos-installed.txt ok`）。

---

## [v26.0.0] - 2026-12-08

- **变更类型**：`feat` / `ui` / `mobile` / `ci` / `docs`
- **改动文件**：
  - 苹果三形态统一外壳（macOS Sequoia / iPadOS 18 台前调度 / iOS 18 灵动岛与 SpringBoard）：`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/player.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/font_cjk.rs`（`969` 字模）
  - `device` 多形态 CLI 与版本同步：`kernel/src/shell.rs`（`150` 条命令、`sw_vers` `26.0.0` / `26M2600`）、`kernel/src/main.rs`、`kernel/src/arch/syscall.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/{kiosk,codec}.rs`、`kernel/src/net/httpd.rs`、`user/wmos_qjs.c`、`tools/wmos_agent_sdk.py`
  - 零 Root 安卓启动器 APK 工程与 Termux/QEMU 移动启动套件：`android/wmos-launcher/{AndroidManifest.xml,build.gradle,src/com/wmos/launcher/MainActivity.java,res/**,scripts/build-apk.sh}`、`tools/android/wmos_android_launcher.sh`、`docs/ANDROID_GUIDE.md`
  - CI APK 签名构建、5 阶段 QEMU（含 `640×960` `bochs-display` 原生竖屏移动启动）校验与文档同步：`.github/workflows/build.yml`、`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **苹果三形态自适应外壳与实时多媒体联动（`plugin.rs`、`desktop.rs`、`player.rs`、`apps.rs`）**：将 `UiPluginId` 扩至 `6` 套（新增 `IpadOs` 与 `Ios`）并实现 `detect_for_display(w, h)` 按物理帧缓冲尺寸自动选择形态（竖屏或 `w <= 640` 自动进入 `iOS 18`，输出 `[wmos] device form_factor=... display=... auto_ui=...`）；**iPadOS 18** 提供顶栏 `••• 分屏` 胶囊、电池状态、左侧 `108px` **台前调度（Stage Manager）** 4 槽毛玻璃卡片栏与 50/50 双屏分屏（`split_view_ipados`）、触控悬浮 Dock 与 Home 指示条；**iOS 18** 在竖屏设备全幅原生渲染（横屏 PC 预览时带钛金属 iPhone 16 Pro 边框与顶栏形态切换胶囊），内置交互式 **灵动岛（Dynamic Island）**（实时联动 `MediaPlayerApp::now_playing()` 显示 MP3 曲名/微频谱，点击展开播控卡片）、**SpringBoard 主屏幕**（2×2 时钟/SMP 小组件 + Apple Music 正在播放渐变小组件 + 4×3 应用图标网格 + 搜索胶囊 + 4 槽毛玻璃 Dock）、全屏单应用 `< 主屏幕` 视图与 **多任务卡片切换器**；控制中心新增 `Mac | iPad | iPhone` 形态切换栏与真实 Intel HDA 主音量滑块。
  - **`device` CLI 与系统同步（`shell.rs`）**：新增 `device <info|auto|mac|ipad|iphone|split|island|home>` 命令（共 `150` 条命令），`ui use` 与 `Settings` 同步支持 6 套外壳，`F2` 顺次循环 `macOS -> iPadOS -> iOS -> Classic -> Terminal`。
  - **零 Root 安卓手机启动器 APK 与移动脚本套件（`android/wmos-launcher/`、`tools/android/wmos_android_launcher.sh`、`docs/ANDROID_GUIDE.md`）**：新增零外部依赖原生 Android 应用 `com.wmos.launcher`（`minSdk 26`/`targetSdk 34`），支持选择 `iPhone`/`iPad`/`Mac` 形态与内存/核数、通过 `DownloadManager` 拉取最新 `wmos.img`、调用 Termux `RUN_COMMAND` 一键拉起真实 `wmos.img` 并桥接 VNC/Termux:X11；CI 使用 Android SDK `aapt2`/`javac`/`d8`/`zipalign`/`apksigner` 直接产出签名版 `WMOS-Launcher.apk` 并打包 `wmos-android-kit.tar.gz`。
  - **5 阶段 QEMU CI 校验（`build.yml`、`verify-qemu.sh`）**：UEFI Boot #1 实测 `device ipad`/`device split`（自动最小化其余非分屏窗口并防台前调度重复显示）抓取 `ipados-preview.png` 并实测 `device iphone`/`device island` 展开灵动岛；新增 `[5/5]` `640×960` `bochs-display` 线性 BAR0 原生竖屏移动启动验证，端到端断言 `device form_factor=phone display=640x960 auto_ui=ios` 并抓取原生竖屏 `ios-preview.png`（Release 资产增至 `12` 项）。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`969` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；所有 `.sh` 文件纯 LF（`SH_CR_TOTAL=0`）；`verify-qemu.sh` 全 6 个内嵌 Python 块 `ast.parse` 通过。
  - GitHub Actions `main` 分支 5 阶段 CI（[Run #47958205332](https://github.com/wmsir/wmos/actions/runs/47958205332)）全绿通过（含 `WMOS-Launcher.apk` 签名构建与 `640×960` `bochs-display` 原生竖屏移动引导），全套 4 张真机截图（`boot-preview.png`、`ipados-preview.png`、`ios-preview.png`、`kiosk-preview.png`）均通过独立像素级视觉复审（`VERDICT: SHIP`，零视觉缺陷），并自动发布 `WMOS v26.0.0` GitHub Release（12 项资产）。

---

## [v25.0.0] - 2026-12-07

- **变更类型**：`feat` / `multimedia` / `compiler` / `ci` / `docs`
- **改动文件**：
  - Ring-3 系统调用补齐与 Intel HDA 连续分片音频流引擎：`kernel/src/arch/syscall.rs`（新增 `rename`/`unlink`/`unlinkat`/`chmod`/`fchmod`/`faccessat`/`readlink`/`O_APPEND` 与规范路径解析）、`kernel/src/fs/mod.rs`（新增零磁盘 I/O `fs::file_size` + `/home/wmos/Code/{hello.c,fib_sort.c,math_io.c}`）、`kernel/src/drivers/audio.rs`（新增非阻塞连续分片 DMA 流 `stream_*` 与 48 柱实时窗口频谱）
  - 零插件内置 MP3 解码器（`minimp3`）、纯 Rust ID3v1/v2 & `APIC` 专辑封面与音乐播放器升级：`user/wmos_mp3dec.c`（新增）、`user/wmos_ffdec.c`（跳过 `AV_DISPOSITION_ATTACHED_PIC`）、`kernel/src/gfx/media.rs`、`kernel/src/gfx/player.rs`、`kernel/src/gfx/codec.rs`
  - 真实 TinyCC C99 编译器、轻量 WMOS C99 SDK、`cc`/`gcc`/`tcc`/`run`/`mp3`/`music` 命令与 `/disk/bin/<cmd>.elf` 原生命令执行：`user/sdk/crt0.S`、`user/sdk/libwmos.c`、`user/sdk/include/*.h`（16 份标准 C99 头文件）、`user/demos/{hello,fib_sort,math_io}.c`、`kernel/src/user/cc.rs`（新增）、`kernel/src/user/mod.rs`、`kernel/src/shell.rs`（`149` 条命令）、`kernel/src/gfx/desktop.rs`、`kernel/src/main.rs`、`kernel/src/gfx/{apps,kiosk,plugin}.rs`、`kernel/src/net/httpd.rs`、`kernel/src/pkg/mod.rs`、`user/wmos_qjs.c`、`tools/wmos_agent_sdk.py`、`kernel/src/gfx/font_cjk.rs`
  - 构建打包、4 阶段 QEMU 校验与文档同步：`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **开箱零插件原生 MP3 播放 + ID3/封面 + Intel HDA 连续流式播控（`wmos_mp3dec.c`、`audio.rs`、`media.rs`、`player.rs`）**：集成单头文件 `lieff/minimp3` 编译为内置纯 `x86-64-v1` `/disk/bin/mp3dec.elf`（`WMA1` 整首 PCM 输出，最高 90 秒 / `12 MiB`），任意 CBR/VBR MP3 无需安装插件即可开箱直放；`media.rs` 实现纯 Rust `#![no_std]` ID3v2.3/v2.4（`TIT2`/`TPE1`/`TALB`/`TYER`/`TDRC`/`APIC` 内嵌 JPEG/PNG 封面）与 ID3v1 解析；`audio.rs` 新增非阻塞连续分片 DMA 流引擎，由桌面 100 Hz 定时器持续推送 85 ms PCM 帧至 Intel HDA，`player.rs` 音频舞台升级为专辑封面/黑胶卡片 + ID3 信息 + 48 柱实时跳动频谱 + `MM:SS/MM:SS` 进度条拖动 + 歌单自动切歌；新增 `mp3`/`music` 终端控制命令。
  - **系统内真实 TinyCC C99 本机编译运行与 `/disk/bin/` 原生命令生态（`user/sdk/*`、`user/cc.rs`、`arch/syscall.rs`、`shell.rs`）**：以纯 `x86-64-v1` 交叉编译官方 TinyCC `/disk/bin/tcc.elf` 与 `libtcc1.a`，并用 `tcc.elf` 自举编译零依赖轻量 WMOS C99 运行库（`crt0.o` + `libwmos.a` + 16 份 C99 头文件，完整支持 `printf`/`fopen`/`malloc`/`qsort`/SSE2 `math.h`/POSIX I/O）；新增 `cc`/`gcc`/`tcc` 与 `run` 命令（支持 `cc hello.c -o /disk/bin/myhello.elf`、`run file.c [args]`、`run -c "<snippet>"`），在 `shell.rs` 回退分支支持直接运行 `/disk/bin/<cmd>.elf`（总计 `149` 条命令，`sw_vers` 升至 `25.0.0` / `26M2500`）。
  - **CI 全链路实测（`build-images.sh`、`verify-qemu.sh`）**：宿主机冒烟实测 `mp3dec.elf` 与 `tcc.elf` 编译运行全部 3 个 C99 示例程序并经 `x86-64-v1` ISA 闸门；QEMU UEFI Boot #1 验证零插件 MP3 + ID3 封面（`music.mp3`/`aurora_chill.mp3`）、`tone.ogg` 插件拦截与 FFmpeg 解码、TinyCC 编译运行 `hello.c`/`fib_sort.c`/`math_io.c` 与自编译命令 `myhello` 直接调用，并抓取展示内嵌 MP3 专辑封面与实时频谱的 `boot-preview.png`；Boot #2 冷重启验证 `/disk/bin/myhello.elf` 持久化直接执行。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`959` 字模，`BLANK_GLYPHS=0`）+ `cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`SH_CR_TOTAL=0`；`py_compile` 与 C99 SDK 语法检查通过。
  - GitHub Actions `main` 分支 CI（[Run #47868660267](https://github.com/wmsir/wmos/actions/runs/47868660267)）与 `v25.0.0` 标签 CI（[Run #47871800709](https://github.com/wmsir/wmos/actions/runs/47871800709)）4 阶段实机全绿通过，`WMOS v25.0.0` Release（[v25.0.0](https://github.com/wmsir/wmos/releases/tag/v25.0.0)，`draft=False`，8 项资产）已发布并通过独立真机截图像素级审核（`VERDICT: SHIP`，零视觉缺陷）。

---

## [v24.0.0] - 2026-12-07

- **变更类型**：`feat` / `multimedia` / `plugins` / `ci` / `docs`
- **改动文件**：
  - Ring-3 大内存/大文件底层升级与 FFmpeg 7.1 全能解码插件：`kernel/src/fs/fat32.rs`（`MAX_READ_BYTES = 32 MiB`）、`kernel/src/user/elf.rs`（`512 KiB` 用户栈）、`kernel/src/arch/syscall.rs`（`64 MiB` 动态上限 + `pread64`/`pwrite64`/`sched_getaffinity`/`sysinfo`/`getrlimit`/`statx`）、`user/wmos_ffdec.c`（新增）
  - 可插拔编解码插件管理器与 `WMV2` 音画一体引擎：`kernel/src/gfx/codec.rs`（新增）、`kernel/src/gfx/media.rs`、`kernel/src/gfx/mod.rs`、`kernel/src/main.rs`
  - 播放器一键装插件卡片、`codec` CLI、应用商店 `FFmpegCodec.plugin` 与版本/字库同步：`kernel/src/gfx/player.rs`、`kernel/src/pkg/mod.rs`（`CATALOG = 12`）、`kernel/src/gfx/icons.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/shell.rs`（`143` 条命令）、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/net/httpd.rs`、`user/wmos_qjs.c`、`tools/wmos_agent_sdk.py`、`kernel/src/gfx/font_cjk.rs`（`955` 字模）
  - FFmpeg 7.1 静态 `x86-64-v1` 交叉编译、11 份全格式样本与 QEMU 装插件前后全链路验证：`.github/workflows/build.yml`、`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **Ring-3 基础设施扩容、无锁高速 FAT32 与 FFmpeg 7.1 静态插件（`fat32.rs`、`fs/mod.rs`、`elf.rs`、`syscall.rs`、`user/wmos_ffdec.c`）**：将 FAT32 单文件读取上限提至 `32 MiB`、优化 `read_chain`（FAT 扇区缓存 + 4 KiB 连续簇合并 DMA + 精确预分配）并在 `fs::read` 中先释放 `DISKFS` IRQ 锁再执行块传输，彻底消除读取大插件/影片时的 PS/2 中断丢失；将 Ring-3 用户栈提至 `512 KiB`、动态内存上限提至 `64 MiB`，新增 `pread64`/`pwrite64`/`sched_getaffinity`/`sysinfo`/`getrlimit`/`statx` 系统调用；以纯 `x86-64-v1` `musl-1.2.5` 交叉编译官方 FFmpeg 7.1 解码库与 `user/wmos_ffdec.c` 为 `/disk/plugins/wmos_ffdec.elf`（通过 `objdump` ISA 闸门与全 7 类格式宿主机冒烟），实现 `WMV2` 音画一体输出（RGB24 双线性缩放帧 + `SwrContext` 重采样 16-bit PCM 音轨 + `av_seek_frame` 跳转）。
  - **可插拔编解码插件注册表与全格式智能路由（`gfx/codec.rs`、`gfx/media.rs`、`pkg/mod.rs`）**：内置 `CODEC_CATALOG` 4 套插件包（内置 `h264-baseline` + 可安装 `ffmpeg-universal`/`codec-audio-hd`/`codec-webp-pro`），支持 ELF64/SHA-256 验签、零拷贝 `Arc<Vec<u8>>` 内存插件缓存与纯元数据仓库探测（零磁盘读取）、`/disk/codecs.cfg` 持久化、本地文件/HTTP(S) 外部插件安装及 App Store `FFmpegCodec.plugin` 一键安装（`CATALOG` 增至 `12`）；`media.rs` 识别 MP4 `avcC` `profile_idc`、MKV/WebM/FLV/TS/MP3/AAC/OGG/FLAC/WebP 及渐进式 JPEG (`SOF2`)，未装插件时返回 `MediaError::PluginRequired`（`[wmos] media plugin required`），装完插件后全自动直放并经 Intel HDA 48 kHz DMA 播放解码后的 AAC/MP3/Opus 音频。
  - **播放器 GUI 一键装插件卡片与 `codec` CLI（`gfx/player.rs`、`gfx/desktop.rs`、`shell.rs`）**：默认窗口扩至 `756×444`，顶部 HUD 新增 `[+装插件]` / `[全能插件]` 状态徽章及 `H.264 High+AAC` 音视频复合标签（`wmos_ffdec.c` 直接按数字 `AV_PROFILE_H264_*` 判定以兼容 `--enable-small`，HUD 标题采用紧凑格式 + `..` 省略号防裁切，侧栏格式徽章扩至 `36px` 适配 `WEBM`/`WEBP`），遇到缺插件媒体在影院主舞台弹出 macOS 风格 `[一键安装插件并立即播放]` 卡片；新增 `codec [list|install|install-file|pull|rm]` 命令（共 `143` 条命令，`sw_vers` 升至 `24.0.0` / `26M2400`，必检启动标记扩至 `42` 项）。
  - **CI 11 格式全链路实测（`build.yml`、`build-images.sh`、`verify-qemu.sh`）**：预置并实测 `high_aac.mp4`（H.264 High+AAC）、`hevc_clip.mp4`（H.265/HEVC）、`cinema.mkv`（MKV）、`web_vp9.webm`（VP9+Opus）、`music.mp3`、`photo_pro.webp` 与 `prog_photo.jpg`（`cjpeg -progressive` SOF2），验证“未装插件拦截提示 -> `codec install ffmpeg-universal` -> 全格式实时解码+HDA 播放 -> 冷重启 `codecs.cfg` 持久化 -> GUI 实播 `high_aac.mp4` 截图”。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`955` 字模）+ `cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`BAD_CS=0`；`py_compile` 通过；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47847931091](https://github.com/wmsir/wmos/actions/runs/47847931091)）与 `v24.0.0` 标签 CI（[Run #47850595759](https://github.com/wmsir/wmos/actions/runs/47850595759)）4 阶段实机全绿通过，`WMOS v24.0.0` Release（[v24.0.0](https://github.com/wmsir/wmos/releases/tag/v24.0.0)，`draft=False`，8 项资产）已发布并通过独立真机截图像素级复审（`VERDICT: SHIP`）。

---

## [v23.0.0] - 2026-12-07

- **变更类型**：`feat` / `multimedia` / `ci` / `docs`
- **改动文件**：
  - Ring-3 可写文件与 `writev` 系统调用 + ISO/IEC 14496-10 H.264/AVC MP4/MOV 静态 `musl` 解码器：`kernel/src/arch/syscall.rs`、`user/wmos_mp4dec.c`（新增）
  - 统一原生多媒体引擎、多帧动态 GIF89a、Annex-K MJPEG 支持与 Intel HDA 任意采样率 PCM 重采样：`kernel/src/gfx/media.rs`（新增）、`kernel/src/gfx/gif.rs`、`kernel/src/gfx/jpeg.rs`、`kernel/src/drivers/audio.rs`、`kernel/src/gfx/mod.rs`
  - macOS Sequoia `影音播放 Media` 原生 GUI、Dock #12 图标、App Store `MediaPlayer.app`、Finder/Spotlight 联动与 `play`/`media`/`mediainfo` 命令：`kernel/src/gfx/player.rs`（新增）、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/icons.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/shortcuts.rs`、`kernel/src/pkg/mod.rs`、`kernel/src/fs/mod.rs`、`kernel/src/shell.rs`（`142` 条命令）、`kernel/src/main.rs`、`kernel/src/net/httpd.rs`、`kernel/src/gfx/kiosk.rs`、`user/wmos_qjs.c`、`tools/wmos_agent_sdk.py`、`kernel/src/gfx/font_cjk.rs`（`954` 字模）
  - `h264dec.elf` 构建、`ffmpeg` 预置标准 MP4/AVI/WAV 样本与 QEMU 实机全格式解码/播放验证：`.github/workflows/build.yml`、`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **Ring-3 可写文件 I/O 与真实 H.264/AVC MP4/MOV 解码器（`arch/syscall.rs`、`user/wmos_mp4dec.c`、`scripts/build-images.sh`）**：为 Ring-3 补齐 `O_WRONLY`/`O_RDWR`/`O_CREAT`/`O_TRUNC` 可写内存文件缓冲（上限 `24 MiB`，受 `SandboxPolicy.allow_write` 守护，`close` 或进程退出时自动落盘 VFS）及对任意 `fd >= 1` 生效的 `SYS_WRITEV`、`fstat` 与 `lseek`；以纯 `x86-64-v1` `musl` 静态编译 `oneam/h264bsd` + ISO BMFF 解复用器为 `/disk/bin/h264dec.elf`（通过 `objdump` ISA 闸门与宿主机 `ffmpeg` H.264 MP4 解码冒烟），输出 `WMV1` RGB888 帧包。
  - **统一内核多媒体引擎与 Intel HDA 硬件音频播放（`gfx/media.rs`、`gfx/gif.rs`、`gfx/jpeg.rs`、`drivers/audio.rs`）**：实现 MP4/MOV（`avc1`/`avc3` H.264 调度 Ring-3 `h264dec.elf`、内核直接解 MJPEG 帧与 `sowt`/`twos`/`raw ` PCM 音轨）、RIFF AVI（MJPEG + 8/16-bit PCM）、多帧动态 GIF89a（含 GCE 延迟、透明色与内置 `aurora_anim.gif` 样本）、WAV PCM（48 柱实时波形与 `audio::play_raw_pcm` 纯整数重采样直推 48 kHz Intel HDA DMA）及 7 种最高 4K 照片格式解码；`jpeg.rs` 预填标准 Annex-K 霍夫曼表以原生兼容无 `DHT` 摄像头/AVI MJPEG 帧。
  - **macOS Sequoia `影音播放 Media`（Dock #12、`gfx/player.rs`、`shell.rs`）**：将 `APP_COUNT` 扩至 `12`、`pkg::CATALOG` 扩至 `11`（新增 `wmos-media` / `MediaPlayer.app`）、Finder 侧栏新增 `Movies`/`影片视频`（`FINDER_SIDEBAR_ZH` 编译期绑定长度）且支持双击任意视频/音频/照片直达播放器；客户端采用 `724×444` 布局与 `202px` 媒体库筛选边栏（含 `..` 省略号防截断）、顶部编解码 HUD、90° 照片旋转与一键 `[设为壁纸]`、进度条拖动、QuickTime 播控栏与 `tick()` 实时帧驱动；终端新增 `play [--decode] [path|list]`、`media`、`mediainfo`/`ffprobe`（共 `142` 条命令，`sw_vers` 升至 `23.0.0` / `26M2300`）。
  - **CI 预置真实标准媒体与全格式 QEMU 实机验证（`build.yml`、`build-images.sh`、`verify-qemu.sh`）**：CI 通过 `ffmpeg` 生成真实标准 `demo_h264.mp4`、`clip_mjpeg.mp4`、`retro_mjpeg.avi`、`chime.wav` 写入 `wmos.img` `::/Media/`，在 QEMU UEFI Boot #1 实测全部 6 类媒体格式解码、`mediainfo`、Intel HDA WAV 播放，并开启 live GUI `影音播放 Media` 播放真实 H.264 MP4 抓取 `boot-preview.png`。
- **验证结果**：
  - 本地 Windows `gcc` 实测 `user/wmos_mp4dec.c` + `h264bsd` 真实 `ffmpeg` H.264 `.mp4` 解码通过（`18/18` 帧，精确 `3,110,416` 字节）；`tools/gen_cjk_font.ps1`（`954` 字模）+ `cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`py_compile` 通过；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47825194096](https://github.com/wmsir/wmos/actions/runs/47825194096)）与 `v23.0.0` 标签 CI（[Run #47826839599](https://github.com/wmsir/wmos/actions/runs/47826839599)）4 阶段实机全绿通过，`WMOS v23.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v22.0.0] - 2026-12-07

- **变更类型**：`feat` / `security` / `ci` / `docs`
- **改动文件**：
  - 纯 Rust `#![no_std]` SHA-512、RFC 8032 Ed25519 与商业 WebPKI 根 CA 信任库：`kernel/src/crypto/sha512.rs`（新增）、`kernel/src/crypto/ed25519.rs`（新增）、`kernel/src/crypto/ca.rs`（新增）、`kernel/src/crypto/x509.rs`、`kernel/src/crypto/mod.rs`、`kernel/src/net/tls.rs`、`kernel/src/main.rs`
  - Ed25519 签名 OTA、`WMOS QQ` X25519/ChaCha20-Poly1305 端到端加密与零信任 HMAC-SHA256 `:8080` 控制面：`kernel/src/ota/mod.rs`、`kernel/src/net/chat.rs`、`kernel/src/gfx/chat.rs`、`kernel/src/net/httpd.rs`、`tools/wmos_agent_sdk.py`、`tools/wmos_chat_relay.py`
  - `ca`/`ota`/`qq e2ee`/`httpd auth|token` 命令、Chrome `TLS 1.3 CA` 徽章与版本/字库同步：`kernel/src/shell.rs`（`139` 条命令，`MAX_INPUT_LEN = 256`）、`kernel/src/gfx/browser.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/fs/mod.rs`、`kernel/src/arch/syscall.rs`、`user/wmos_qjs.c`、`kernel/src/gfx/font_cjk.rs`（`949` 字模）
  - CI OpenSSL Ed25519 CA + 签名 OTA 篡改拒绝 + QQ 零知识 E2EE + HMAC `:8080` 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **纯 Rust `#![no_std]` FIPS 180-4 SHA-512 & RFC 8032 Ed25519（`crypto/{sha512,ed25519}.rs`）**：零浮点零依赖实现 5-limb radix-$2^{51}$ GF($2^{255}-19$) 扭曲爱德华兹曲线密钥派生、签名与验签，开机通过官方 §7.1 测试向量与篡改拒绝校验并输出 `[wmos] crypto ed25519 selftest ok`（必检启动标记扩至 `41` 项）。
  - **商业 WebPKI 根 CA 信任库与 TLS 1.3 Ed25519 证书链/握手验签（`crypto/{ca,x509}.rs`、`net/tls.rs`、`gfx/browser.rs`）**：内置 4 枚主流 WebPKI 根 CA（ISRG Root X1 / DigiCert Global Root G2 / GTS Root R1 / GlobalSign Root CA）并持久化自定义企业 CA 至 `/disk/ca_roots.cfg`（新增 `ca list|add|rm|verify`）；完整解析多证书链并对 Ed25519 签发证书 `TBSCertificate` 与 TLS 1.3 `CertificateVerify` (`0x0807`) 执行真实密码学验签，Chrome 升级显示翡翠绿 `TLS 1.3 CA` 徽章与信任卡。
  - **Ed25519 签名 OTA、QQ 端到端加密与零信任 HMAC-SHA256 `:8080` 控制面（`ota/mod.rs`、`net/{chat,httpd}.rs`、`gfx/chat.rs`、`tools/*.py`）**：`ota` 支持 `pubkey`/`strict` 与 `.sig` 验签及篡改拒收；`WMOS QQ` 集成 X25519 + HKDF-SHA256 + ChaCha20-Poly1305 `E2EE:` 信封加密（`qq e2ee` 与聊窗 `[E2EE]` 开关）；`:8080` 控制面新增 `httpd auth on|off` 与 `httpd token` 强制校验 `X-WMOS-Auth: hmac-sha256=<hex>`（未授权返回 `401 Unauthorized`），`wmos_agent_sdk.py` 新增 `--auth-token`（共 `139` 条命令，`sw_vers` 升至 `22.0.0` / `26M2200`）。
- **验证结果**：
  - 本地 `rustc` RFC 8032/FIPS 180-4 向量实测 PASS + `tools/gen_cjk_font.ps1`（`949` 字模）+ `cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`py_compile` 通过；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47744324333](https://github.com/wmsir/wmos/actions/runs/47744324333)）与 `v22.0.0` 标签 CI（[Run #47745247287](https://github.com/wmsir/wmos/actions/runs/47745247287)）4 阶段实机一次全绿通过，`WMOS v22.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v21.0.0] - 2026-12-07

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - PCIe USB 3.0 xHCI 主控制器驱动与设备枚举：`kernel/src/drivers/xhci.rs`（新增）、`kernel/src/drivers/pci.rs`、`kernel/src/drivers/mod.rs`、`kernel/src/main.rs`
  - Intel HD Audio (`intel-hda`/`hda-duplex`) & AC97 纯整数 PCM 音频驱动与混音器：`kernel/src/drivers/audio.rs`（新增）
  - `lsusb`/`audio` 命令、活动监视器 `USB/Aud` 栏与版本/字库同步：`kernel/src/shell.rs`（`138` 条命令）、`kernel/src/gfx/desktop.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/browser.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/arch/syscall.rs`、`user/wmos_qjs.c`、`kernel/src/gfx/font_cjk.rs`（`951` 字模）
  - CI 挂载真实 QEMU `qemu-xhci` + `usb-kbd` + `usb-mouse` + `intel-hda` + `hda-duplex` 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **PCIe USB 3.0 xHCI 驱动与完整设备枚举（`drivers/xhci.rs`）**：映射 xHCI BAR0 至 `0xFFFF_B008_0000_0000`，以 32 位对齐读取 `CAPLENGTH`/`HCIVERSION`（确保正确识别 `1.00` 版本），完成 `HCRST` 复位、DCBAA/Command Ring/Event Ring/ERST 配置与 `NO_OP` Command TRB 自检；自动复位并枚举已连接 Root Hub 端口，经 `ENABLE_SLOT` + `ADDRESS_DEVICE` + EP0 3-TRB `GET_DESCRIPTOR(DEVICE)` 读取真实 USB VID/PID/Class/Speed，新增 `lsusb` 命令（`[wmos] xhci ok` / `[wmos] usb device ok`）。
  - **Intel HD Audio & AC97 纯整数 PCM 音频引擎（`drivers/audio.rs`）**：映射 Intel HDA BAR0 至 `0xFFFF_B009_0000_0000`，实现 `GCTL.CRST` 复位、CORB/RIRB 动词环（对 QEMU `hda-codec` 静默忽略的可选 SET 动词增加分层轮询上限与 `RIRBWP` 重同步以规避 TCG 初始化超时）、Codec Vendor/AFG/DAC/Pin 自动配置，通过纯整数 64 项正弦表 `SINE_Q64` 合成 48 kHz 16-bit 立体声和弦与纯音经 BDL DMA 输出，提供 `audio [info|beep|chime|vol|mute|unmute]`（共 `138` 条命令，`sw_vers` 升至 `21.0.0` / `26M2100`）。
  - **CI 硬件外设实测（`verify-qemu.sh`）**：UEFI Boot #1 挂载真实 `-device qemu-xhci -device usb-storage -device usb-hub -audiodev none,id=snd0 -device intel-hda -device hda-duplex,audiodev=snd0`（使用 USB 3.0 Mass Storage 与 USB Hub 验证多速率枚举，避免 QEMU `usb-kbd` 劫持 HMP `sendkey` PS/2 输入），端到端断言 `xhci ok`（`ver=1.00 noop=true devices=2`）、`usb device ok`、`audio intel-hda ok`、`lsusb devices=2`、`audio vol=80` 与 `audio play ok kind=chime`。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`951` 字模）+ `cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47740804604](https://github.com/wmsir/wmos/actions/runs/47740804604)）与 `v21.0.0` 标签 CI（[Run #47742019449](https://github.com/wmsir/wmos/actions/runs/47742019449)）4 阶段实机全绿通过，`WMOS v21.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v20.0.0] - 2026-12-07

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - Ring-3 POSIX 进程控制表、4 层嵌套系统调用栈、POSIX 管道/派生/回收与实测用户态 ELF：`kernel/src/user/proc.rs`（新增）、`kernel/src/user/mod.rs`、`kernel/src/user/elf.rs`、`kernel/src/arch/syscall.rs`、`user/proc_test.c`（新增）、`scripts/build-images.sh`
  - Per-CPU 无锁运行队列与跨核 Work Stealing 引擎：`kernel/src/arch/smp.rs`
  - 多进程 CLI（`spawn`/`jobs`/`wait`/`kill`/`proctest`/`smp runq`）、活动监视器与版本/字库同步：`kernel/src/shell.rs`（`136` 条命令）、`kernel/src/gfx/desktop.rs`、`kernel/src/main.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/browser.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/plugin.rs`、`user/wmos_qjs.c`、`kernel/src/gfx/font_cjk.rs`（`947` 字模）
  - CI 多进程/管道/工作窃取回归验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **Ring-3 POSIX 多进程控制表、管道 IPC 与父子派生/回收（`user/proc.rs`、`arch/syscall.rs`、`user/elf.rs`、`user/proc_test.c`）**：新增最多 32 项的 POSIX 进程表（单调 `PID >= 100`/`PPID`/`UID`/`GID`/`CPU`/退出码/stdout）与 4 层独立 32 KiB `SYSCALL_STACKS` 嵌套恢复机制；实现内核环形缓冲 `pipe`/`pipe2`（`22`/`293`）、`dup`/`dup2`（`32`/`33`）、`sched_yield`（`24`）、`wait4`（`61`，标准 `wstatus` 位编码）、`kill`（`62`）、`getppid`（`110`）、`sched_getcpu`（`309`）及父子嵌套 ELF 派生 `SYS_WMOS_SPAWN`（`450`）；通过 `x86-64-v1` `musl-1.2.5` 构建 `/disk/bin/proc_test.elf` 端到端实测管道与真实父子进程派生/回收。
  - **Per-CPU 无锁运行队列与跨核工作窃取（`arch/smp.rs`）**：每颗 CPU 增设 8 槽无锁 `PerCpuRunq`，空闲 AP 自动执行跨核 `try_steal_from_peers` 原子窃取；新增 `smp runq` 并发验证 16 项偏置作业的跨核调度与工作窃取，并在 `lscpu` 展示 `STEALS`/`RUNQ`。
  - **Shell (`136` 命令)、UI 与 CI 升级（`shell.rs`、`desktop.rs`、`verify-qemu.sh`）**：新增 `spawn`/`jobs`/`wait`/`kill`/`proctest`，`ps` 联合展示 RTOS 任务与 POSIX 进程表，`sw_vers` 升至 `20.0.0` / `26M2000`；UEFI Boot #1 实测 `smp runq`、`proctest`、`spawn /disk/bin/hello.elf` 与 `jobs`。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`947` 字模）+ `cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47736834786](https://github.com/wmsir/wmos/actions/runs/47736834786)）与 `v20.0.0` 标签 CI（[Run #47737813064](https://github.com/wmsir/wmos/actions/runs/47737813064)）一次通过，`WMOS v20.0.0` Release 已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v19.0.0] - 2026-12-07

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - ACPI MADT 解析、Local/IO APIC 与 Limine 多核 SMP 唤醒引擎：`kernel/src/arch/acpi.rs`（新增）、`kernel/src/arch/apic.rs`（新增）、`kernel/src/arch/smp.rs`（新增）、`kernel/src/arch/gdt.rs`、`kernel/src/arch/idt.rs`、`kernel/src/arch/mod.rs`、`kernel/src/main.rs`
  - PIT IRQ0 硬件定时器优先级抢占调度器：`kernel/src/task/mod.rs`
  - PCIe NVMe 1.4、VirtIO 1.0 Modern PCI Block/Net 与统一商业存储/网卡抽象层：`kernel/src/drivers/pci.rs`、`kernel/src/drivers/nvme.rs`（新增）、`kernel/src/drivers/virtio.rs`（新增）、`kernel/src/drivers/virtio_blk.rs`（新增）、`kernel/src/drivers/virtio_net.rs`（新增）、`kernel/src/drivers/block.rs`（新增）、`kernel/src/drivers/nic.rs`（新增）、`kernel/src/drivers/mod.rs`、`kernel/src/fs/fat32.rs`、`kernel/src/net/mod.rs`、`kernel/src/net/tcp.rs`、`kernel/src/license/mod.rs`
  - 多核/硬件诊断命令、系统监视器升级与版本/字库同步：`kernel/src/shell.rs`（`131` 条命令）、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/browser.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/arch/syscall.rs`、`user/wmos_qjs.c`、`kernel/src/gfx/font_cjk.rs`（`944` 字模）
  - 4 阶段实机 QEMU 验证（4 核 SMP + NVMe + VirtIO-Blk + Cloud/KVM VirtIO-Only 启动）与文档同步：`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **ACPI MADT + Local/IO APIC + Limine 多核 SMP 引擎（`arch/{acpi,apic,smp,gdt,idt}.rs`）**：通过 Limine `RsdpRequest`/`MpRequest` 与临时安全页表映射读窗（`ACPI_SCRATCH_VIRT = 0xFFFF_B007_0000_0000`，规避 Limine v10 HHDM 未映射 BIOS ROM/`ACPI_NVS`/`RESERVED` 导致的 `#PF`）解析 ACPI v1/v2 MADT 拓扑，映射 Local APIC（`0xFFFF_B002_0000_0000`）并探测 IOAPIC（`0xFFFF_B003_0000_0000`），以 PIT 20ms 窗口校准每核周期定时器；唤醒最多 16 颗 AP 核心并同步 BSP `CR3`、`load_ap_gdt()`（规避繁忙 TSS `#GP`）与 `load_idtr()`，接入 APIC 周期中断（Vector `64`）、硬件 IPI（Vector `65`）及无锁 SHA-256 并行计算线程池（`[wmos] acpi madt ok` / `[wmos] apic ok` / `[wmos] smp ok`）。
  - **硬件定时器优先级抢占调度（`task/mod.rs`、`idt.rs`、`main.rs`）**：在 PIT IRQ0（Vector `32`）发送 EOI 后安全执行 Ring-0 优先级时间片抢占（`Critical=60ms` / `Normal=30ms` / `Idle=10ms`，跳过 Ring-3 SSE2 上下文保护 XMM 寄存器），新增 `sched [preempt on|off]` 实时切换与统计（`[wmos] sched preempt ok`）。
  - **原生 PCIe NVMe 1.4、VirtIO 1.0 Block/Net 与统一驱动框架（`drivers/{nvme,virtio,virtio_blk,virtio_net,block,nic}.rs`）**：完整实现 NVMe 1.4 控制器初始化/Admin Identify/I/O Queue #1 DMA 读写刷盘，以及标准 VirtIO 1.0 Modern PCI 能力解析与 Split Virtqueue 块/网驱动；通过 `drivers/block.rs` 与 `drivers/nic.rs` 自动探测 AHCI/NVMe/VirtIO-Blk 并挂载 GPT/FAT32 `/disk/`，网络协议栈透明兼容 Intel `e1000` 与 AWS/GCP/阿里云/KVM `virtio-net`；终端新增 `lscpu`、`smp [bench]`、`sched`、`blktest <nvme|virtio|ahci>`（共 `131` 条命令，`sw_vers` 升至 `19.0.0` / `26M1900`），Activity Monitor 实时展示多核 CPU、抢占次数、多总线磁盘与活动网卡驱动。
  - **CI 升级为 4 阶段多核 + NVMe + 云主机 VirtIO-Only 全链路验证（`verify-qemu.sh`、`build.yml`）**：必检启动标记扩至 `40` 项；UEFI Boot #1 升级为 `-smp 4` 并挂载真实 QEMU NVMe 与 VirtIO-Blk 磁盘验证 `lscpu`/`smp bench`/`sched`（`preempts > 0`）/`blktest nvme|virtio|ahci`；新增 `[4/4]` Cloud/KVM VirtIO-Only 启动验证（`-smp 2`，零 AHCI / 零 e1000，仅用 `virtio-blk-pci` 挂载 FAT32 与 `virtio-net-pci` 完成真实 DHCP + ICMP Ping + 2 核 SMP 跑分）。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`944` 字模）+ `cargo +stable-x86_64-pc-windows-gnu clean && cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47731475912](https://github.com/wmsir/wmos/actions/runs/47731475912)）与 `v19.0.0` 标签 CI（[Run #47732197451](https://github.com/wmsir/wmos/actions/runs/47732197451)）4 阶段实机全绿通过，`WMOS v19.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v18.0.0] - 2026-12-07

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 纯 Rust `#![no_std]` 商业密码学套件与 RFC 8446 TLS 1.3 / HTTPS 协议栈：`kernel/src/crypto/mod.rs`、`kernel/src/crypto/sha256.rs`、`kernel/src/crypto/hmac.rs`（新增）、`kernel/src/crypto/x25519.rs`（新增）、`kernel/src/crypto/chacha20.rs`（新增）、`kernel/src/crypto/aes_gcm.rs`（新增）、`kernel/src/crypto/x509.rs`（新增）、`kernel/src/net/tls.rs`（新增）、`kernel/src/net/tcp.rs`、`kernel/src/net/mod.rs`、`kernel/src/main.rs`
  - 多用户 PBKDF2-HMAC-SHA256 认证、RBAC、安全审计与 Sequoia 毛玻璃锁屏：`kernel/src/auth/mod.rs`（新增）、`kernel/src/gfx/desktop.rs`、`kernel/src/shell.rs`（`127` 条命令）
  - 商用持久化 FAT32 嵌套子目录与 VFAT 长文件名（LFN）：`kernel/src/fs/fat32.rs`、`kernel/src/fs/mod.rs`
  - WMOS Chrome 原生 `https://` TLS 1.3 直连、标签页省略号与界面版本/字库同步：`kernel/src/gfx/browser.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/font_cjk.rs`（`935` 字模）、`kernel/src/arch/syscall.rs`、`user/wmos_qjs.c`
  - 真实 OpenSSL TLS 1.3 + 锁屏 + FAT32 LFN CI 验证与文档同步：`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **商业密码学套件与原生 RFC 8446 TLS 1.3 / HTTPS（`crypto/*`、`net/tls.rs`、`browser.rs`、`shell.rs`）**：在 `#![no_std]` 纯整数内核中零依赖实现 `HMAC`/`HKDF`/`PBKDF2-SHA256`、`X25519`、`ChaCha20-Poly1305`、`AES-128-GCM`、X.509 DER 解析与 `csprng_fill`，开机通过全套 RFC/NIST 向量自检（`[wmos] crypto tls13 selftest ok`）；实现完整 TLS 1.3 客户端（`0x1303`/`0x1301`、SNI、Finished 常量时间验签、`NewSessionTicket` 兼容、Chunked 解码、重定向与 `/disk/tlspins.cfg` 指纹钉扎），打通 Chrome 原生 `https://` 加密直连（绿锁 `TLS 1.3` 徽章 + 翡翠绿证书卡 + HTTPS 页内 `<script>` Ring-3 QuickJS 执行）及终端 `curl`/`https`/`tls`。
  - **多用户认证、RBAC 与 macOS Sequoia 毛玻璃锁屏（`auth/mod.rs`、`desktop.rs`、`shell.rs`）**：提供 `root`/`wmos` 与动态账户管理（`useradd`/`userdel`/`passwd`/`su`/`sudo`/`lock`/`audit`，1000 轮盐值 PBKDF2 落盘 `/disk/users.cfg`），联动动态 `whoami`/`id`/Shell 提示符；新增全屏毛玻璃锁屏界面（严格阻塞键鼠直至验证解锁），命令总数增至 `127`（`sw_vers` 升至 `18.0.0` / `26M1800`）。
  - **持久化 FAT32 嵌套子目录与 VFAT 长文件名（`fs/fat32.rs`、`fs/mod.rs`）**：支持 `/disk/` 任意 1..4 层目录创建（标准 `.`/`..` 项）与自动 VFAT `0x0F` LFN 生成/清理，保护 `/disk/EFI` 与 `/disk/boot` 并兼容 Windows/macOS/Linux `mtools` 原生读取；同步精修 Chrome 标签页省略号与终端左侧 `12px` 内边距。
  - **CI 升级为真实 OpenSSL TLS 1.3 + 锁屏 + FAT32 LFN 全链路验证（`verify-qemu.sh`）**：必检启动标记扩至 `36` 项；启动真实 Python `ssl.TLSVersion.TLSv1_3` 服务器实测 `tls inspect`、`curl https://`、Chrome 直连 `https://wmos.test:18443/secure.html` 并执行页内 QuickJS，同时验证锁屏键入密码解锁、`mtools` 校验 `::/projects/commercial_note.txt` 与 `::/users.cfg` 及冷重启恢复。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`935` 字模）+ `cargo +stable-x86_64-pc-windows-gnu clean && cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47684609673](https://github.com/wmsir/wmos/actions/runs/47684609673)）与 `v18.0.0` 标签 CI（[Run #47685411714](https://github.com/wmsir/wmos/actions/runs/47685411714)）一次全绿通过，`WMOS v18.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v17.0.0] - 2026-12-07

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - Ring-3 硬件 SSE2/x87 使能、~35 项 Linux/`musl` 兼容系统调用（`brk`/`mmap`/`mremap`/`arch_prctl`/`writev`/`clock_gettime`/`getrandom` 等）、256 KiB 用户栈与 `argc`/`argv`/`envp`/`auxv`：`kernel/src/arch/syscall.rs`、`kernel/src/user/elf.rs`、`kernel/src/mem/vmm.rs`、`kernel/src/arch/rtc.rs`、`kernel/src/arch/idt.rs`、`kernel/src/main.rs`
  - 官方 `bellard/quickjs` ES2023 静态 `musl` Ring-3 运行器与调度服务：`user/wmos_qjs.c`（新增）、`kernel/src/user/js.rs`（新增）、`kernel/src/user/mod.rs`、`scripts/build-images.sh`、`.github/workflows/build.yml`、`.gitignore`
  - 终端 `js`/`qjs`/`node` 命令、Chrome 网页 `<script>` Ring-3 实时执行、QQ 副标题细节精修与 936 字中文字库：`kernel/src/shell.rs`（`117` 条命令）、`kernel/src/gfx/browser.rs`、`kernel/src/gfx/chat.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/net/tcp.rs`、`kernel/src/gfx/font_cjk.rs`（`936` 字模）
  - CI QuickJS Ring-3 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **Ring-3 硬件 SSE2/x87 与 Linux/`musl` ABI 兼容层（`syscall.rs`、`elf.rs`、`vmm.rs`、`rtc.rs`、`idt.rs`）**：在保持内核 100% 纯整数无浮点的同时启用 Ring-3 硬件 x87/SSE2（`[wmos] fpu+sse2 ring3 ok`），将 `SYSCALL_STACK` 扩至 `32 KiB`、Ring-3 栈扩至 `256 KiB` 并按 System V AMD64 ABI 写入 `argc`/`argv`/`envp`/`auxv`（含 `AT_PHDR`/`AT_RANDOM`）；实现 `brk`/`mmap`/`mremap`/`arch_prctl(ARCH_SET_FS)`/`writev`/`readv`/`open`/`openat`/`fstat`/`stat`/`clock_gettime`（硬件 RTC Unix 时间戳）/`getrandom`/`exit_group` 等 ~35 项 Linux 系统调用，且 100% 向下兼容旧版 `user/hello.S`。
  - **移植真实官方 QuickJS ES2023 运行于 Ring-3 用户态（`user/wmos_qjs.c`、`user/js.rs`、`build-images.sh`）**：由 `scripts/build-images.sh` 从源码构建纯 `x86-64-v1` (SSE2-only) `musl-1.2.5` 静态库并在 `user/wmos_qjs.c` 内置纯基线 128 位除模（`__udivmodti4` 等覆盖宿主机 `amd64v3` `libgcc.a`），静态编译官方 `bellard/quickjs` 为 `/disk/bin/qjs.elf` 并通过 `objdump -d` 零 AVX/BMI/LZCNT/SSE4 非基线指令校验（放行基线安全的 `rep bsf`/`tzcnt`）（`16 MiB` 堆限、`192 KiB` 栈限、死循环中断守护）；同步加固 `syscall.rs` `MAP_FIXED` 零填充及 `idt.rs` 故障指令 8 字节诊断；支持完整 ES2023、SSE2 IEEE-754 `f64` 浮点、闭包、Promise 微任务、JSON、RegExp 与真实 RTC `Date`。
  - **终端 `js`/`qjs`/`node` 与 WMOS Chrome `<script>` 实机集成（`shell.rs`、`browser.rs`、`fs/mod.rs`、`verify-qemu.sh`）**：命令扩至 `117` 条（`sw_vers` 升至 `17.0.0` / `26M1700`），预置 `/home/wmos/Documents/demo.js`；WMOS Chrome 自动提取网页内联 `<script>` 并在 Ring-3 QuickJS DOM 模式执行，实时渲染 `QuickJS ES2023 Live Output (Ring-3)`；同步精修 `gfx/chat.rs` 广域网标题省略 `TCP ` 前缀以完整展示服务器名；CI 必检标记扩至 `35` 项并端到端实测 `demo.js`、`js -e 6*7` 与 Chrome `<script>` 实时计算。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`936` 字模）+ `cargo +stable-x86_64-pc-windows-gnu clean && cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47674624325](https://github.com/wmsir/wmos/actions/runs/47674624325)）与 `v17.0.0` 标签 CI（[Run #47675218017](https://github.com/wmsir/wmos/actions/runs/47675218017)）全部通过，`WMOS v17.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v16.0.0] - 2026-12-06

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 双模 QQ 聊天协议栈（局域网 UDP `:19999` + 广域网事件驱动持久 TCP `:19998`）：`kernel/src/net/chat.rs`（新增）、`kernel/src/net/mod.rs`、`kernel/src/net/tcp.rs`、`kernel/src/main.rs`
  - QQ NT 风格三栏图形客户端、企鹅 Squircle 图标、11 图标 Dock 与 `wmos-qq` 商店包：`kernel/src/gfx/chat.rs`（新增）、`kernel/src/gfx/mod.rs`、`kernel/src/gfx/icons.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/pkg/mod.rs`
  - `qq`/`chat` 命令行工具、版本标识与 933 字中文字库：`kernel/src/shell.rs`（`114` 条命令）、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/font_cjk.rs`（`933` 字模）
  - 零依赖跨平台中继服务器/客户端与 CI 验证：`tools/wmos_chat_relay.py`（新增）、`.github/workflows/build.yml`、`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **局域网 + 广域网双模 `WMOS QQ` 聊天协议栈（`net/chat.rs`、`net/mod.rs`）**：在 `net::handle_non_tcp_frame` 挂载入站 UDP `:19999` 与已注册 WAN TCP 本地端口的事件驱动分发，彻底避免 `net::poll()` 竞态丢包；局域网模式支持 `WMOSQQ|1|BEACON/PONG/GRP/DM/NUDGE` 自动发现与广播/直连消息；广域网模式通过共享 RFC-1035 DNS 解析域名/IP 建立持久 TCP `:19998` 连接，支持多人大厅（`#world`）、私聊 UIN、在线好友同步、20s 心跳与 `/disk/qq.cfg` + `/home/wmos/Documents/qq_history.log` 持久化。
  - **QQ NT 风格桌面应用与配套中继工具（`gfx/chat.rs`、`icons.rs`、`desktop.rs`、`pkg/mod.rs`、`shell.rs`、`tools/wmos_chat_relay.py`）**：新增应用 `#10`（`APP_COUNT = 11`、`CATALOG = 10` 款）与 4×4 抗锯齿红围巾企鹅 Squircle 图标，界面采用三栏布局（在线/忙碌/离开状态切换、局域网大厅/广域网广场/在线好友未读红点、蓝/灰圆角气泡、表情与窗口震动按钮、可展开广域网服务器栏与独占键盘输入）；`shell.rs` 扩至 `114` 条命令（新增 `qq`/`chat`，`sw_vers` 升级至 `16.0.0` / `26M1600`）；新增零依赖 Python 3 `tools/wmos_chat_relay.py`（支持 `--server` 部署于局域网主机或公网 VPS 与 `--client` 跨平台终端实聊）。
  - **CI 双模网络 + QQ GUI 键入全链路回归（`verify-qemu.sh`、`build.yml`）**：新增 Mock UDP `:19999` 局域网好友与 TCP `:19998` 广域网中继，端到端实测 `qq nick`/`qq lan scan`/`qq lan send`/`qq wan connect wmos.test 19998`/`qq wan send` 以及打开 `qq open #world` 后直接向 QQ 窗口键入 `hi-from-qq-gui` 收发实时气泡；BIOS/UEFI 必检标记扩至 `34` 项，并在 CI 新增 `py_compile tools/wmos_chat_relay.py`。
  - **高负载毛玻璃悬层输入防丢键加固（`keyboard.rs`、`desktop.rs`、`verify-qemu.sh`）**：将 PS/2 键盘 SPSC 环形队列由 `128` 扩至 `512` 槽；在 `desktop.rs` 新增矩形相交判定 `win_overlaps_glass_overlay()` 并在 `keyboard::has_pending()` 期间合并非回车连续字符重绘，避免通知横幅/控制中心开启时逐键全屏重绘拖慢合成导致丢码；并在 `verify-qemu.sh` 的 `wallpaper set 4k` 后增加落盘同步点。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`933` 字模）+ `cargo +stable-x86_64-pc-windows-gnu clean && cargo build --release`（inside `kernel/`）：0 errors, 0 warnings；`py_compile` 通过；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47668494963](https://github.com/wmsir/wmos/actions/runs/47668494963)）与 `v16.0.0` 标签 CI（[Run #47669093952](https://github.com/wmsir/wmos/actions/runs/47669093952)）全部通过，`WMOS v16.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v15.0.0] - 2026-12-06

- **变更类型**：`feat` / `fix` / `ci` / `docs`
- **改动文件**：
  - 共享 RFC-1035 UDP DNS 解析器、DHCP Option 6 解析、真实 `Host:` 请求头与 RFC-854 Telnet 会话引擎：`kernel/src/net/mod.rs`、`kernel/src/net/tcp.rs`
  - 根治 Chrome 键入网址窜入 Terminal 的焦点窃取缺陷、Omnibox 自动聚焦全选与 `WMOS MiniHTML v15.0` 内核说明：`kernel/src/gfx/browser.rs`、`kernel/src/gfx/desktop.rs`
  - 面向具体域名/IP 的 `ping`、`telnet`（交互式 `telnet>` + 单次探测）、`nslookup`、`dns` 与域名版 `http`：`kernel/src/shell.rs`（`112` 条命令）
  - 版本标识与中文字库同步：`kernel/src/main.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/font_cjk.rs`（`918` 字模）
  - CI Mock DNS/Telnet 与实时 Chrome Omnibox 键入回归验证及文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **根治 Chrome 键入网址窜入终端的焦点缺陷（`desktop.rs`、`browser.rs`）**：修正此前 `BrowserApp` 启动未聚焦地址栏、`handle_key` 返回 `false` 后被 `DesktopState::handle_key` 透传回 `Terminal`（`open_and_focus(1)`）的焦点窃取根因；现激活 Chrome 时由浏览器严格独占键盘输入，打开/新建标签/`Ctrl+L`/点击搜索框自动聚焦并蓝底全选 Omnibox，按任意可打印字符即自动聚焦覆写并支持 `Ctrl+A`/`Ctrl+C`/`Ctrl+V`；同时在 `chrome://version` 与 `chrome://newtab` 透明标明 `WMOS MiniHTML v15.0 (NOT Blink/V8)`，并经 `tcp::http_get_body_host` 发送真实 `Host: <domain>` HTTP 请求头。
  - **共享 RFC-1035 DNS 与面向域名/IP 的 `ping` / `telnet` / `nslookup` / `dns` / `http`（`net/mod.rs`、`net/tcp.rs`、`shell.rs`）**：在 `net/mod.rs` 新增 `NetConfig.dns`/`dns_port`、DHCP Option 6 DNS 解析及共享 `dns_resolve`/`dns_resolve_via`/`resolve_host`（自动按 `cfg.dns -> 10.0.2.3 -> 1.1.1.1 -> 8.8.8.8` 回退）；在 `net/tcp.rs` 实现 RFC-854 `TelnetSession`（自动处理 `IAC DO->WONT` / `WILL->DONT` 协商与子协商剥离）与 `telnet_exchange`；升级 `ping [-c N] <host|url|ip>`（修复旧版 RTT 误乘 `10` 问题、支持域名/URL/IPv4 与统计摘要），新增交互式/单次 `telnet [-q] <host|url|ip> [port=23] [send_line...]`（`handle_tick` 轮询 `poll_telnet()`）、`nslookup <domain> [dns_ip[:port]]`、`dns [ip[:port]]`，并升级 `http` 与 `ifconfig`/`ip` 支持域名与 DNS 显示（命令数增至 `112`，`sw_vers` 升级至 `15.0.0` / `26M1500`）。
  - **升级 CI 全链路网络与 Chrome 实时打字回归测试（`verify-qemu.sh`）**：Mock Hub 新增 RFC-1035 UDP DNS（`:15353`，解析 `wmos.test -> 10.0.2.2`）与 RFC-854 Telnet TCP（`:12323`，含 `IAC WILL ECHO` 协商），端到端验证 `dns`/`nslookup`/`ping`/`telnet`，并改为执行 `chrome` 后直接通过 QEMU `sendkey` 向 Chrome 地址栏键入 `http://wmos.test:18080/welcome.html` + 回车，实证按键不泄漏至终端且携带 `Host: wmos.test` 成功渲染网页。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`918` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`kernel/src/**` 无 `f32`/`f64`/`TODO`/`FIXME`；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47663692013](https://github.com/wmsir/wmos/actions/runs/47663692013)）与 `v15.0.0` 标签 CI（[Run #47664214558](https://github.com/wmsir/wmos/actions/runs/47664214558)）全部通过，`WMOS v15.0.0` Release（`draft=False`，8 项资产）已发布并通过独立真机截图审查（`VERDICT: SHIP`）。

---

## [v14.0.1] - 2026-12-06

- **变更类型**：`fix` / `docs`
- **改动文件**：
  - Bento 控制中心 `4K` 壁纸标题防裁切、壁纸全屏绘制不再屏蔽硬件中断（消除毛玻璃悬层期间 PS/2 按键丢码）、Chrome 回环页 `httpd :8080` 端口修正与 JPEG `dc_cat > 11` 边界加固：`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/wallpaper.rs`、`kernel/src/gfx/browser.rs`、`kernel/src/gfx/jpeg.rs`
  - 版本标识与校验同步：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/kiosk.rs`、`scripts/verify-qemu.sh`
  - 文档同步与勘误修正：`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **修复 Bento 控制中心 `4K` 标识裁切与壁纸锁关中断导致 PS/2 丢键（`desktop.rs`、`wallpaper.rs`）**：将 4K 壁纸的 `4K` 标记移至标题行（`桌面壁纸 4K` / `Wallpaper 4K`，`76px`–`96px <= 122px`），第二行完整保留 `JPEG 3840x2160`（`112px <= 122px`）；同时移除 `wallpaper.rs` `IrqGuard` 中的 `cpu::cli()`/`sti()`（`WALL` 从不在 ISR 中访问），避免全屏 4 MiB 壁纸块拷贝期间阻塞 IRQ1 键盘中断造成快速输入丢键。
  - **修正 Chrome 回环状态页端口并加固 JPEG 解码（`browser.rs`、`jpeg.rs`）**：将 `http://127.0.0.1/` 诊断页中的 `Built-in httpd (:80)` 修正为 `:8080` 与 `httpd::HTTP_PORT` 一致；在 `jpeg.rs` 解码循环新增 `dc_cat > 11` 防护拒绝损坏 DHT 符号；`sw_vers` 升级至 `14.0.1`（`26M1401`），同步修正 `docs/DESIGN.md` 中 `resolution_tier` 与 `shortcuts` 历史勘误。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47657939559](https://github.com/wmsir/wmos/actions/runs/47657939559)）与 `v14.0.1` 标签 CI（[Run #47659759375](https://github.com/wmsir/wmos/actions/runs/47659759375)）全部通过，`WMOS v14.0.1` Release（`draft=False`，8 项资产）已发布并通过独立真机截图二轮复检（`SHIP`）。

---

## [v14.0.0] - 2026-12-06

- **变更类型**：`feat` / `perf` / `ci` / `docs`
- **改动文件**：
  - 128 MiB 堆上限、4K 双缓冲帧缓存与 512 KiB HTTP 载荷上限：`kernel/src/mem/heap.rs`、`kernel/src/gfx/fb.rs`、`kernel/src/net/tcp.rs`
  - 纯整数 `#![no_std]` JPEG/GIF/TGA/4K 流式 PNG 相片壁纸引擎与 4×2 预览图库：`kernel/src/gfx/jpeg.rs`（新增）、`kernel/src/gfx/gif.rs`（新增）、`kernel/src/gfx/png.rs`、`kernel/src/gfx/wallpaper.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/mod.rs`、`kernel/src/main.rs`
  - 原生 macOS Chrome 风格浏览器、跨平台 Linux/macOS/Windows 安装包兼容与 4×4 超采样 Chrome 图标：`kernel/src/gfx/browser.rs`（新增）、`kernel/src/pkg/mod.rs`、`kernel/src/gfx/icons.rs`
  - 10 应用桌面集成、`winget`/`chrome` 命令、4K HiDPI Dock 缩放与全量中文字库：`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/shortcuts.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/fs/mod.rs`、`kernel/src/shell.rs`、`kernel/src/gfx/font_cjk.rs`（`916` 字模）
  - CI 双阶段校验与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **128 MiB 4K 堆与多格式 4K UHD 相片壁纸引擎（`heap.rs`、`fb.rs`、`jpeg.rs`、`gif.rs`、`png.rs`、`wallpaper.rs`）**：将 `heap.rs` 上限扩至 `MAX_PAGES = 32768`（`128 MiB`，按 `free_frames / 3` 安全封顶），`fb.rs` 支持至完整 DCI/UHD 4K 双缓冲（`MAX_BACKBUFFER_PIXELS = 8_847_360`，并按剩余堆 `>= needed + 16 MiB` 保护）与 `Framebuffer::resolution_tier()`；新增纯整数 `#![no_std]` Baseline DCT JPEG 编解码（`jpeg.rs`，支持至 `4096x4096`、`4:4:4`/`4:2:2`/`4:2:0`、`DRI`/`RST`、流式 MCU 降采样与 DC 快速路径）、GIF87a/89a LZW 编解码（`gif.rs`）、无压缩/RLE TGA 解码，并将 `png.rs` 升级为双行流式重构（4K RGBA 仅需约 `32 KiB` 行缓冲）；开机自检 `[wmos] jpeg ok` 与 `[wmos] gif ok`，预置真实 `3840x2160` 4K UHD JPEG（`sequoia_4k.jpg`，默认壁纸）、`alpine_sunset.jpg` 与 `ocean_wave.gif`，支持 `.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm` 共 7 种常见相片格式。
  - **跨平台 Google Chrome 安装兼容与原生 Chrome-UI 浏览器（`browser.rs`、`pkg/mod.rs`、`icons.rs`、`shell.rs`、`fs/mod.rs`）**：诚实界定裸机微内核边界（未修改的 300+ MB 官方 Linux/macOS/Windows Chromium 二进制无法直接在无 glibc/Cocoa/Win32/GPU Skia 的微内核运行），提供完整跨平台兼容体验：`pkg::CATALOG` 扩至 `9` 款（新增 `google-chrome` / `GoogleChrome.app`，缩短 `hello-cli` 中文副标题消除截断），支持 Linux（`apt install google-chrome-stable`、`dpkg -i *.deb`）、macOS（`brew install --cask google-chrome`、`hdiutil attach *.dmg`）与 Windows（`winget install Google.Chrome`、`.exe`/`.msi`/`MZ` 安装并落盘 `/Program Files/Google/Chrome/chrome.exe`），预置 `google-chrome-stable.deb`、`GoogleChrome.dmg`、`ChromeSetup.exe`；新增 `BrowserApp`（桌面应用 `#9`，`APP_COUNT = 10`）支持最多 4 标签页、地址栏编辑、`http://` 真实 e1000 TCP + RFC-1035 UDP DNS（`10.0.2.3:53`）抓取与纯整数 HTML 排版、`https://` 诚实 TLS 边界提示与一键 HTTP/代理回退、`file:///` 本地文本与 4K 相片预览及一键 `[设为桌面壁纸]`、`chrome://newtab|version|bookmarks`；`icons.rs` 新增 4×4 超采样纯整数 4 色 Google Chrome Squircle 图标。
  - **UI 精修与终端/CI 升级（`apps.rs`、`desktop.rs`、`plugin.rs`、`shell.rs`、`verify-qemu.sh`）**：`SettingsApp` 壁纸区重构为 4×2 可视化相片缩略图图库（`wallpaper::render_preset_swatch`）并实时显示屏幕分辨率档位与源图格式/4K 标识；`Finder` Quick Look 显示相片格式/源尺寸并支持双击安装 `.exe`/`.msi`；Bento 控制中心壁纸卡显示格式与 `4K` 标记；`MacOsPlugin` 适配 10 图标 Dock 与 `>=2560px` 4K 图标缩放；`shell.rs` 扩充至 `109` 条命令（新增 `winget`、`chrome`、`google-chrome`），`sw_vers` 升级至 `14.0.0`（`26M1400`）；`verify-qemu.sh` 扩充至 `33` 项必检标记并实测 4K JPEG/GIF 壁纸、`.deb`/`.dmg`/`.exe` 安装与真实 HTTP HTML 网页抓取。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`916` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`kernel/src/**` 无 `f32`/`f64`/`TODO`/`FIXME`；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47651767135](https://github.com/wmsir/wmos/actions/runs/47651767135)）与 `v14.0.0` 标签 CI（[Run #47652318253](https://github.com/wmsir/wmos/actions/runs/47652318253)）全部通过，`WMOS v14.0.0` Release（`draft=False`，8 项资产）已发布；独立真机截图审查确认 4K 壁纸、Chrome 实时网页与 10 图标 Dock 全部达标，并检出 Bento 控制中心 `4K` 标识裁切与回环端口文案两处细节，已在 `v14.0.1` 彻底修复。

---

## [v13.0.1] - 2026-12-06

- **变更类型**：`fix` / `perf` / `docs`
- **改动文件**：
  - 合成器悬层遮挡修复、空心外环柔影 8x 性能优化与监视器图标高对比银框：`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/fb.rs`、`kernel/src/gfx/icons.rs`
  - 版本标识、Kiosk 标牌文案与 QEMU 截图落稳等待：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/kiosk.rs`、`scripts/verify-qemu.sh`
  - 文档同步：`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **修复悬层局部覆写 Bug（`desktop.rs`）**：新增 `DesktopState::has_glass_overlay()` 统一守护 `handle_key`、`handle_mouse`、`handle_tick` 与 `present_window_dirty`，彻底消除终端键入或光标闪烁覆写已打开的毛玻璃 Bento 控制中心、Launchpad、右键菜单或通知横幅的问题。
  - **空心外环投影 ~8x 性能与通透度优化（`fb.rs`）**：`draw_soft_shadow` 通过 `fill_rect_alpha_excl` 跳过窗口/面板内部不透明或玻璃中心区，只绘制外围柔化投影环，大幅加快 QEMU 软件合成速度，同时避免自身黑影暗化毛玻璃内部模糊区域。
  - **视觉精修与截图同步（`icons.rs`、`verify-qemu.sh`）**：为 Activity Monitor Dock 图标增设银灰金属外框与高对比描边；更新 `verify-qemu.sh` Kiosk 标牌文案至 `v13.0.1` 并将 `open store` 截图前等待由 `0.3s` 调至 `1.5s`，确保完整捕获打开后的 `App Store` 窗口与完整 Bento 控制中心；`sw_vers` 升级至 `13.0.1`（`26M1301`）。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47622939108](https://github.com/wmsir/wmos/actions/runs/47622939108)）与 `v13.0.1` 标签 CI（[Run #47623310599](https://github.com/wmsir/wmos/actions/runs/47623310599)）全部通过，`WMOS v13.0.1` Release（`draft=False`，8 项资产）已发布并通过真实截图二次审查（`SHIP`）。

---

## [v13.0.0] - 2026-12-06

- **变更类型**：`feat` / `docs`
- **改动文件**：
  - 核心图形引擎、毛玻璃模糊、4×4 抗锯齿与 32 MiB 堆上限：`kernel/src/mem/heap.rs`、`kernel/src/gfx/color.rs`、`kernel/src/gfx/fb.rs`、`kernel/src/gfx/mod.rs`
  - Apple Squircle 像素图标库与 `240×150` 双线性缓存高清壁纸：`kernel/src/gfx/icons.rs`（新增）、`kernel/src/gfx/wallpaper.rs`
  - macOS Sequoia 窗口、黑底白边光标、毛玻璃顶栏/Dock、Bento 控制中心与应用/Kiosk 视觉精修：`kernel/src/gfx/ui.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/kiosk.rs`
  - 版本标识与中文字库同步：`kernel/src/main.rs`、`kernel/src/shell.rs`、`kernel/src/fs/mod.rs`、`kernel/src/gfx/font_cjk.rs`（`891` 字模）
  - 文档同步：`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **纯整数毛玻璃合成器与 4×4 抗锯齿（`color.rs`、`fb.rs`、`heap.rs`）**：新增 `Color::unpack`/`blend`/`lerp`/`lighten`/`darken`、4×4 子像素超采样圆角与圆（`draw_circle_aa`）、4 层柔化阴影（`draw_soft_shadow`）、2-Pass 可分离整数盒式模糊毛玻璃面板（`draw_glass_panel`）及 8-bit 定点双线性插值图像缩放；`Dark` 主题升级为苹果 Sequoia 碳灰中性色板（`#1E1F24`/`#0A84FF`）；`MAX_PAGES` 扩至 `8192`（32 MiB）。
  - **高清壁纸缓存与 Apple Squircle 图标库（`wallpaper.rs`、`icons.rs`）**：5 张预置壁纸升级至 `240×150` 平滑多山脊与谷雾质感，并内置全屏 `ScreenCache`（`render_subrect` / `render_thumbnail`）；新建 `icons.rs` 替代纯文字方块，为全部 9 个 Dock 应用（含双色微笑 Finder、EKG 监视器、银框终端、黄顶便签、橙键计算器、调色板画板、蓝底白 A 商店、齿轮设置、智能家居）、8 款商店软件与桌面图标（铝制磁盘、雪山相册、空/满纸团金属网格废纸篓、Aqua 蓝文件夹）绘制光泽渐变 Squircle 像素图标及顶栏矢量微图标。
  - **全幅毛玻璃顶栏/Dock、Bento 控制中心与细节缺陷修复（`ui.rs`、`plugin.rs`、`desktop.rs`、`apps.rs`、`kiosk.rs`）**：窗口升级为 `28px` 渐变高光标题栏 + `12×12` 抗锯齿交通灯与 `13×19` 黑底白边苹果指针；顶栏动态计算宽度（修复 `"界面"` 截断）并采用单区天空恢复刷新防模糊叠加；桌面网格扩至 `88×76`（修复 `系统性能跑分` 截断）、商店默认窗口扩宽至 `544×380` 完整展示副标题与真实图标；控制中心重构为 `284×248` Bento 2×2 毛玻璃磁贴 + 实时双线性壁纸缩略图；`sw_vers` 升级至 `13.0.0`（`26M1300`）。
- **验证结果**：
  - 本地 `tools/gen_cjk_font.ps1`（`891` 字模）+ `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`kernel/src/**` 无 `f32`/`f64`/`TODO`/`FIXME`；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47621524570](https://github.com/wmsir/wmos/actions/runs/47621524570)）与 `v13.0.0` 标签 CI（[Run #47621888103](https://github.com/wmsir/wmos/actions/runs/47621888103)）全部通过，`WMOS v13.0.0` Release（`draft=False`，8 项资产）已发布；真实截图审查确认壁纸、毛玻璃、9 大 Squircle 图标、抗锯齿交通灯与中文防截断全部达标，并定位了悬层局部覆写与截图竞态问题，随即在 `v13.0.1` 根治修复。

---

## [v12.0.0] - 2026-12-06

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 中文 `12×12` 点阵字库、双语 `zh_CN`/`en_US` 与拼音输入法：`tools/gen_cjk_font.ps1`、`kernel/src/gfx/font_cjk.rs`（自动生成）、`kernel/src/gfx/i18n.rs`、`kernel/src/gfx/ime.rs`、`kernel/src/gfx/font.rs`、`kernel/src/gfx/fb.rs`、`kernel/src/drivers/keyboard.rs`
  - 纯整数 `#![no_std]` PNG 编解码与 Linux/macOS 壁纸兼容：`kernel/src/gfx/png.rs`、`kernel/src/gfx/wallpaper.rs`、`kernel/src/gfx/mod.rs`、`kernel/src/main.rs`
  - Linux `.deb`/`.desktop`/`.AppImage` 与 macOS `.dmg`/`.pkg`/`.app` 双生态安装与控制中心/启动台：`kernel/src/fs/mod.rs`、`kernel/src/pkg/mod.rs`、`kernel/src/gfx/shortcuts.rs`、`kernel/src/gfx/ui.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/shell.rs`
  - CI 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **中文点阵与拼音输入法（`font_cjk.rs`、`i18n.rs`、`ime.rs`、`fb.rs`）**：自动生成 `887+` 个常用汉字与中文标点 `12×12` 点阵字模，支持中英混合宽字符排版、`zh_CN.UTF-8`/`en_US.UTF-8` 实时切换（持久化 `/disk/lang.cfg`）及 `TextEdit` `Ctrl+Space` 拼音输入法。
  - **原生 PNG 壁纸管线（`gfx/png.rs` & `wallpaper.rs`）**：实现零浮点 `#![no_std]` PNG 编解码器（`IHDR`/`PLTE`/`IDAT`/`IEND` + DEFLATE 固定/动态哈夫曼 + 5 种滤波器）与启动自检 `[wmos] png ok`，新增 `cupertino.png` 并同步落盘 `System/Library/Desktop Pictures/Sequoia.png` 与 `usr/share/backgrounds/wmos-linux.png`。
  - **Linux/macOS 双生态软件兼容与 Sequoia 新界面（`pkg/mod.rs`、`desktop.rs`、`shell.rs`）**：`CATALOG` 扩充至 `8` 款应用（新增 `neovim` 与 `weather`），安装同时创建 `/Applications/<Name>.app` 与 `/usr/share/applications/<id>.desktop` + `/usr/bin/<id>`；支持 `.deb`/`.dmg`/`.pkg`/`.desktop`/`.AppImage` 安装及 `apt`/`apt-get`/`dpkg`/`hdiutil`/`xdg-open`/`gsettings`/`feh`/`osascript`/`locale`/`lang`/`launchpad`/`controlcenter`（共 `106` 条命令，`sw_vers 12.0.0 / 26M1200`）；桌面新增右上角 `[CC]` 控制中心、`F5` 全屏 Launchpad、窗口左/右/全屏平铺与通知横幅。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu clean && cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings。
  - GitHub Actions `main` 分支 CI（[Run #47614208120](https://github.com/wmsir/wmos/actions/runs/47614208120)）与 `v12.0.0` 标签 CI（[Run #47614541728](https://github.com/wmsir/wmos/actions/runs/47614541728)）全部通过，`WMOS v12.0.0` Release（`draft=False`，8 项资产）已自动发布并通过真实截图视觉验收。

---

## [v11.0.0] - 2026-12-06

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - PS/2 滚轮探测与 Alt+Tab 快捷键：`kernel/src/drivers/ps2.rs`、`kernel/src/drivers/mouse.rs`、`kernel/src/drivers/keyboard.rs`、`kernel/src/main.rs`
  - 智能回收站原位还原与目录回收：`kernel/src/fs/mod.rs`
  - 全局共享剪贴板、窗口角部缩放手柄、桌面拖入回收站/徽章与终端回滚：`kernel/src/gfx/clipboard.rs`（新增）、`kernel/src/gfx/mod.rs`、`kernel/src/gfx/ui.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/kiosk.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/shell.rs`
  - CI 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **PS/2 IntelliMouse 滚轮与 `Alt+Tab` 窗口切换（`ps2.rs`、`mouse.rs`、`keyboard.rs`）**：
    - `ps2::init()` 通过 `0xF3` + `200/100/80` + `0xF2` 探测 4 字节滚轮协议并在 `main.rs` 打印 `[wmos] mouse wheel=on|off`；`mouse.rs` 扩展 `WHEEL_DELTA` 与 `take_wheel()`；`keyboard.rs` 跟踪 `LEFT_ALT` 并新增 `KeyEvent::AltTab` 触发 `[wmos] window switch -> <title>`。
  - **窗口角部缩放、双击打开、滚轮滚动与全局剪贴板（`ui.rs`、`apps.rs`、`clipboard.rs`、`shell.rs`）**：
    - `Window::draw_themed` 绘制活动窗口右下角 3 点缩放抓手，`DesktopState` 支持 `ResizeState` 拖拽缩放及 `TerminalState::scroll_by` / `Finder::scroll_by` 滚轮滚动；`Finder` 支持 500ms 内双击条目直接打开。
    - 新增 IRQ 安全 `gfx/clipboard.rs`，联动 `TextEdit`（`Ctrl+C`/`Ctrl+V`）与终端 `pbcopy`/`pbpaste`；`sw_vers` 升级至 `11.0.0`（`26M1100`）。
  - **智能回收站、拖入删除与实时计数徽章（`fs/mod.rs`、`desktop.rs`、`verify-qemu.sh`）**：
    - `fs/mod.rs` 新增 `TRASH_ORIG` 映射与 `trash_count()`，支持非空子目录整体移入/还原 `.Trash` 并按原始父路径自动还原（`[wmos] trash restore <base> -> <target>`）；桌面 `Trash` 在非空时切换为橙色桶体与红色计数角标，右键菜单新增 `Empty Trash`，左键拖拽用户图标至 `Trash` 触发 `[wmos] desktop drop -> trash (<id>)`。
    - `scripts/verify-qemu.sh` 扩展至 `29` 项必检标记（新增 `[wmos] mouse wheel=`），并在 Boot #1 增测嵌套目录 `doc1.txt` 原位还原及保留 `old.tmp` 展示非空 `Trash` 徽章效果。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings。
  - GitHub Actions `main` 分支 CI（[Run #47549555733](https://github.com/wmsir/wmos/actions/runs/47549555733)）与 `v11.0.0` 标签 CI（[Run #47549958175](https://github.com/wmsir/wmos/actions/runs/47549958175)）全部通过，`WMOS v11.0.0` Release（`draft=False`，8 项资产）已自动发布。

---

## [v10.0.0] - 2026-12-05

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 帧缓冲像素块传输与 F4 按键支持：`kernel/src/gfx/fb.rs`、`kernel/src/drivers/keyboard.rs`
  - 图片壁纸解码/编码器与桌面快捷方式子系统：`kernel/src/gfx/wallpaper.rs`、`kernel/src/gfx/shortcuts.rs`、`kernel/src/gfx/mod.rs`、`kernel/src/fs/mod.rs`、`kernel/src/pkg/mod.rs`、`kernel/src/main.rs`
  - 桌面图标网格/右键菜单/显示桌面与视觉打磨：`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/kiosk.rs`
  - 终端命令与 `--desktop` 快捷方式参数：`kernel/src/shell.rs`
  - CI 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **真图片壁纸引擎（`gfx/wallpaper.rs` & `gfx/fb.rs`）**：
    - 实现纯整数 `#![no_std]` `decode_bmp`（24/32-bit RGB）、`decode_ppm`（`P6`）与 `encode_bmp_24`，支持 `Cover`/`Stretch`/`Tile` 适配；开机在 `/home/wmos/Pictures/` 预生成 4 张 macOS 风格 `.bmp` 壁纸（`sequoia.bmp`、`sonoma.bmp`、`aurora.bmp`、`ocean.bmp`），持久化保存于 `/disk/wall.cfg`。
    - `PaintApp` 新增 `Save` 与 `SetBG` 按钮可直接将手绘导出为 `paint.bmp` 并设成桌面壁纸；`Finder` 选中图片显示 `40x28` Quick Look 缩略图与 `[Set BG]` 按钮；`SettingsApp` 新增 5 项壁纸选择与 `[Fit]` 切换。
  - **可交互桌面、软件快捷方式与右键菜单（`gfx/shortcuts.rs` & `gfx/desktop.rs`）**：
    - 启动默认展示 `4` 个内置系统图标（`WMOS Disk`、`Pictures`、`App Store`、`Trash`），预留左侧图标展示带，支持双击打开、左键网格拖放、空白处/图标处右键上下文菜单、顶部 `[DT]` 按钮与 `F4` 显示桌面。
    - 安装应用后可通过 `App Store`（`[+DT]`/`[AutoDT]`）、`Finder`（`[+DT]`）或 `brew install <id> --desktop` / `shortcut add` 创建快捷方式，同步生成 `/home/wmos/Desktop/<id>.lnk` 并写入 `/disk/desk.cfg` 跨冷重启恢复；卸载应用自动清理关联快捷方式。
  - **CLI 与 QEMU 双阶段校验（`shell.rs` & `scripts/verify-qemu.sh`）**：
    - `COMMANDS` 扩充至 `94` 条，新增 `wallpaper`、`shortcut`、`desktop` 与 `defaults write wallpaper`，`sw_vers` 升级至 `10.0.0`（`26M1000`）。
    - `scripts/verify-qemu.sh` 扩展至 `28` 项必检标记（含 `[wmos] wallpaper ok`、`[wmos] shortcuts ok`），Boot #1 测试 `brew install worldclock --desktop`、`wallpaper set aurora|sequoia`、`shortcut add sysbench`，Boot #2 冷重启断言 `[wmos] wallpaper ok source=home/wmos/Pictures/sequoia.bmp` 与 `[wmos] shortcuts ok built_in=4 user=2`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu clean && cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`kernel/src/**` 无 `f32`/`f64`/`TODO`/`FIXME`；`scripts/*.sh` 纯 LF（0 `\r`）。
  - GitHub Actions `main` 分支 CI（[Run #47521230206](https://github.com/wmsir/wmos/actions/runs/47521230206)）与 `v10.0.0` 标签 CI（[Run #47521554129](https://github.com/wmsir/wmos/actions/runs/47521554129)）全部通过，`WMOS v10.0.0` Release（`draft=False`，8 项资产）已自动发布。

---

## [v9.0.0] - 2026-12-05

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - macOS 废纸篓与可视化文件系统底座：`kernel/src/fs/mod.rs`
  - macOS `.app` 包管理器与冷重启持久化：`kernel/src/pkg/mod.rs`、`kernel/src/main.rs`
  - macOS Sequoia 风格 Finder、App Store 与 9 窗口桌面：`kernel/src/gfx/apps.rs`、`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/kiosk.rs`
  - `brew`/`pkg`/`installer`/`trash` Shell 与 Spotlight 联动：`kernel/src/shell.rs`
  - CI 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **macOS Sequoia 视觉文件操作（`fs/mod.rs` & `gfx/apps.rs`）**：
    - `fs/mod.rs` 开机预置 `home/wmos/Downloads`、`Applications` 与 `.Trash` 目录，新增 `remove_tree`、`move_to_trash`（记录 `.orig` 源路径并打印 `[wmos] trash move <src> -> <dst>`）、`restore_from_trash`（`[wmos] trash restore <base>`）、`empty_trash`（`[wmos] trash empty count=<n>`）与 `list_trash`。
    - `FilesApp` 升级为 Sequoia `Finder`：左侧集成 7 项 `FINDER_SIDEBAR_ITEMS`（`All` / `Home` / `Docs` / `Dloads` / `Apps` / `Disk` / `Trash`），工具栏支持 `<`、`Open`、`+Dir`、`+New`、`Copy`、`Paste|Empty`、`Ren`（行内重命名 `is_renaming()`）、`Trash|Rest`、`Grid|List` 视图切换及底部 Quick Look 实时预览栏，支持双击 `.app` 直接拉起 `FilesAction::LaunchPkg`。
  - **可视化软件商店与 `.app` 捆绑包管理（`pkg/mod.rs` & `AppStoreApp`）**：
    - 新增 `CATALOG` 6 款内置软件（`hello-cli`/`HelloApp.app`、`sysbench`/`SysBench.app`、`worldclock`/`WorldClock.app`、`marknote`/`MarkNote.app`、`devtools`/`DevTools.app`、`homedash`/`HomeDash.app`）；安装后自动创建 `/Applications/<Name>.app/Info.plist` 并将已安装列表持久化至 `/disk/apps.cfg`。
    - 新增 `AppStoreApp`（桌面 9 窗口/9 图标 Dock 第 `6` 项，`Settings` 至第 `7` 项、`IoT Hub` 至第 `8` 项），提供 `Discover`/`Installed` 标签页、`[GET]`/`[OPEN]`/`[DEL]` 按钮与底部实时运行输出条；`F1` Spotlight 新增 `SpotlightTarget::Pkg` 支持按软件名搜索启动。
  - **Shell 包管理与 CI 双阶段冷重启校验（`shell.rs` & `scripts/verify-qemu.sh`）**：
    - `COMMANDS` 扩充至 `91` 条，`APP_NAMES` 扩充至 `9` 项；新增 `brew`/`pkg`（`list`/`search`/`install`/`install-url`/`remove`/`uninstall`/`info`/`run`/`launch`）、`installer -pkg` 与 `trash`，`open` 支持 `.app`/包名，`sw_vers` 升级至 `9.0.0`（`26M900`）。
    - `scripts/verify-qemu.sh` 新增 `[wmos] pkg ok` 必检，Boot #1 测试 `brew search`、`brew install sysbench|worldclock|hello-cli`、`pkg run ...`、`trash put|list|restore demo.txt`、`open finder|store`，Boot #2 冷重启校验 `[wmos] pkg ok catalog=6 installed=3`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu clean && cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`kernel/src/**` 无 `f32`/`f64`/`TODO`/`FIXME`；`scripts/*.sh` 纯 LF（0 `\r`）。
  - 提交 `e1b83097bc2d8548de997d3b1779930ee28c0501`：`main` CI（Run [`47505469996`](https://github.com/wmsir/wmos/actions/runs/47505469996)）与 `v9.0.0` 标签 CI（Run [`47505726763`](https://github.com/wmsir/wmos/actions/runs/47505726763)）双阶段 BIOS/UEFI + `tools/wmos_agent_sdk.py --smoke-test` 全部通过；GitHub Release [`v9.0.0`](https://github.com/wmsir/wmos/releases/tag/v9.0.0) 已正式发布（含 8 项验证产物）。

---

## [v8.0.0] - 2026-12-05

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 个人桌面优先（后端默认待机）：`kernel/src/net/httpd.rs`、`kernel/src/net/mod.rs`、`kernel/src/main.rs`
  - 可插拔 macOS 风格桌面、新应用与主题系统：`kernel/src/gfx/plugin.rs`、`kernel/src/gfx/mod.rs`、`kernel/src/gfx/color.rs`、`kernel/src/gfx/fb.rs`、`kernel/src/gfx/ui.rs`、`kernel/src/gfx/apps.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/kiosk.rs`
  - 树形目录与 Mac/Linux POSIX 终端：`kernel/src/fs/mod.rs`、`kernel/src/shell.rs`、`kernel/src/drivers/keyboard.rs`
  - CI 验证与文档同步：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **个人电脑优先，取消开机强制后端（`net/httpd.rs`、`net/mod.rs`、`main.rs`）**：`net::httpd` 引入 `ENABLED: AtomicBool`（开机默认 `false`），`kmain` 打印 `[wmos] boot ok (v8.0.0)` 与 `[wmos] httpd standby (personal mode)`，不再默认监听 `:8080`；用户可随时通过终端 `httpd start` / `httpd stop` 或 `System Settings` 按钮按需启停并输出 `[wmos] httpd started port=8080` / `[wmos] httpd stopped`。
  - **可插拔 UI 桌面框架与 macOS 风格个人界面（`gfx/plugin.rs`、`gfx/{color,fb,ui,apps,desktop,kiosk}.rs`）**：
    - 抽象 `UiShellPlugin` trait 与 `UiPluginId::{MacOs, Classic, Terminal, Kiosk}` 四套热插拔桌面外壳，支持通过 `ui use <id>`、`defaults write ui <id>`、顶部菜单栏 `UI` 下拉菜单、`System Settings` 或快捷键 `F2` 无重启热切换（输出 `[wmos] ui plugin=<id>`）。
    - 默认 `MacOsPlugin` 提供 24px 顶部菜单栏（可点击 `WM`/当前应用/`File`/`View`/`UI` 下拉菜单与右侧 `Find` 按钮）、底部居中悬浮 Dock（8 应用彩色图标与运行指示圆点）、纯整数 `fill_rounded_rect` / `draw_rounded_rect_outline` 圆角窗口、居中标题及红黄绿交通灯按钮（`WindowButton::{Close, Minimize, Zoom}` 支持最大/还原），并内置 `F1` 全局 `Spotlight` 聚焦搜索浮层与 `Theme::Light`（Sequoia 浅色）/ `Theme::Dark`（Sonoma 深色）/ `Ocean` / `Amber` 四套主题（`F3` 切换并输出 `[wmos] ui theme=<name>`）。
    - 应用扩展至 `8` 个（`Activity Monitor`、`Terminal`、`Finder`、`TextEdit`、`Calculator`、`Paint`、`System Settings`、`IoT Hub`）：`FilesApp` 升级为 `Finder`（支持 `All`/`Home`/`Disk` 过滤与 `[DIR ]` 目录项）、新增纯整数 64 位 `CalculatorApp`（仅在点击计算器窗口内容区时设置 `calc_kbd_focused = true` 捕获键盘，避免终端 `open calc` 后吞掉后续命令）与可交互切换 UI/主题/HTTP 开关的 `SettingsApp`。
  - **树形目录 RAMFS 与 Mac/Linux POSIX 兼容 Shell（`fs/mod.rs`、`shell.rs`、`drivers/keyboard.rs`）**：
    - `drivers/keyboard.rs` 扩展 `F1`/`F2`/`F3`/`Home`/`End`/`Delete` 与 `LEFT_CTRL` 组合键 `Ctrl(u8)`（`Ctrl+A/E/C/U/L`）。
    - `fs/mod.rs` 新增 `RAMDIRS` 虚拟目录树与 `mkdir`/`rmdir`/`is_dir`/`list_dirs`/`copy`/`rename`，预置 `/home/wmos`、`Desktop`、`Documents`、`tmp`、`etc/{hostname,os-release}`、`bin` 及多级目录自动创建。
    - `shell.rs` 重构命令行解释器，支持 `;` / `&&` 链式执行、`|` 管道、`>` / `>>` 输出重定向、`$VAR`/`$?`/`~` 展开、别名（`ll`/`la`/`cls`/`md`/`del`）、剪贴板（`pbcopy`/`pbpaste`）、macOS 命令（`sw_vers`、`open <app|file>`、`defaults`、`spotlight`、`ui`）及 Linux/POSIX 常用指令（`pwd`、`cd`、`ls [-la]`、`mkdir`、`rmdir`、`cp`、`mv`、`rm [-r]`、`head`、`tail`、`wc`、`grep`、`find`、`diff`、`sort`、`uniq`、`tee`、`hexdump`/`xxd`、`tree`、`df`、`uname`、`whoami`、`hostname`、`id`、`env`/`export`/`unset`、`alias`/`unalias`、`history`、`which`、`man`、`free`、`top`、`neofetch`、`cal`、`seq`、`expr`、`sleep`、`true`/`false`、`lsblk`、`ip`），兼容保留全部既有 `v7.0.0` IoT/Modbus/OTA/License/Sandbox 命令。
  - **QEMU 双阶段验证扩展（`scripts/verify-qemu.sh`）**：基础必检扩展至 25 项（含 `[wmos] httpd standby (personal mode)` 与 `[wmos] ui plugin=macos`）；Boot #1 覆盖 `uname -a`/`sw_vers`/`mkdir`/`cd`/`echo >`/`cat | grep | wc -l`/`cp`/`neofetch`/`ui use classic|terminal|macos`/`defaults write theme light|dark`/`open calc|settings` 与全部旧有测项；Boot #2 验证默认 standby 并在 `httpd start` 后实时运行 `tools/wmos_agent_sdk.py --smoke-test`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu clean && cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；`kernel/src/**` 无 `f32`/`f64`/`TODO`/`FIXME`；`scripts/*.sh` 纯 LF（0 `\r`）。
  - 提交 `968ba2c0f5161d64ae7411b66f431ff1c216fa32`：`main` CI（Run [`47501867180`](https://github.com/wmsir/wmos/actions/runs/47501867180)）与 `v8.0.0` 标签 CI（Run [`47502226968`](https://github.com/wmsir/wmos/actions/runs/47502226968)）双阶段 BIOS/UEFI + `tools/wmos_agent_sdk.py --smoke-test` 全部通过；GitHub Release [`v8.0.0`](https://github.com/wmsir/wmos/releases/tag/v8.0.0) 已正式发布（含 8 项验证产物）。

---

## [v7.0.0] - 2026-11-30

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 硬件授权与垂直设备引擎：`kernel/src/license/mod.rs`、`kernel/src/main.rs`
  - AI Agent 安全沙箱、快照与系统调用配额：`kernel/src/fs/mod.rs`、`kernel/src/sandbox/mod.rs`、`kernel/src/arch/syscall.rs`、`kernel/src/user/elf.rs`
  - 嵌入式 HTTP/1.1 API 服务：`kernel/src/net/httpd.rs`、`kernel/src/net/mod.rs`
  - 43 命令终端与桌面/看板界面：`kernel/src/shell.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/gfx/kiosk.rs`
  - Python Agent SDK 与第 11 章教材：`tools/wmos_agent_sdk.py`、`docs/APPLIANCE_AND_SANDBOX.md`、`docs/book/11-appliance-license-and-ai-sandbox.md`、`docs/book/README.md`
  - CI 验证、工作流与文档同步：`scripts/verify-qemu.sh`、`.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **硬件绑定 SHA-256 离线授权与行业设备模式（`kernel/src/license/mod.rs`）**：实现基于 CPUID 与 e1000 MAC 派生的 12 位十六进制硬件指纹 `hw_id`，结合 `sha256::hex("WMOS-V7-LIC|<hw_id>|<tier>")` 签发与大小写不敏感校验 `WMOS-<COM|PRO|ENT>-<12HEX>` 密钥；支持 `LicenseTier::{Community, Pro, Enterprise}` 与 `ApplianceMode::{Desktop, Nas, Router, ThinClient, Sandbox}`，激活后可持久化写入 `/disk/license.key` 并在冷重启自动恢复；开机输出 `[wmos] boot ok (v7.0.0)` 与 `[wmos] license ok hw=<12HEX> tier=<COM|PRO|ENT>`。
  - **毫秒级 RAMFS 快照、能力位掩码与 Ring-3 配额沙箱（`fs/mod.rs`、`sandbox/mod.rs`、`arch/syscall.rs`、`user/elf.rs`）**：在 `fs/mod.rs` 新增 `export_ramfs_snapshot()` / `restore_ramfs_snapshot()`；`sandbox/mod.rs` 实现 5 项能力位掩码（`CAP_FS_READ = 1 << 0`、`CAP_FS_WRITE = 1 << 1`、`CAP_NET = 1 << 2`、`CAP_EXEC = 1 << 3`、`CAP_SNAP = 1 << 4`、`CAP_ALL = 0x1F`）、最多 `MAX_SNAPS = 16` 个 RAMFS 快照（默认初始化 `"base"`）、最多 `MAX_AUDIT = 64` 条不可变审计日志与 JSON-RPC 调度器 `handle_agent_json(caps, body)`；`syscall.rs` 与 `elf.rs` 新增 `SandboxPolicy { max_syscalls, allow_write }` 与 `run_elf_sandboxed`，超限或禁写时打印 `[wmos] sandbox quota exceeded` 并通过 `syscall_return_to_kernel(-2)` 安全终止 Ring-3 进程。
  - **无依赖 `#![no_std]` HTTP/1.1 `:8080` API 服务器（`net/httpd.rs` & `net/mod.rs`）**：在 `net::poll()` 挂载 `HTTP_PORT = 8080` 多连接状态机（`MAX_CONNS = 8`），提供 `GET /`、`GET /api/status`、`GET /api/files`、`GET /api/audit` 与带 `X-Sandbox-Caps` 头部及 `Content-Length` 解析的 `POST /api/agent`，在调用 `sandbox::handle_agent_json` 前释放 `HTTPD` 自旋锁以防止与 Ring-3 `exec` 或文件系统死锁。
  - **43 命令终端与 `System Info` / Kiosk 看板升级（`shell.rs` & `gfx/{desktop,kiosk}.rs`）**：新增 `license`、`appliance`、`snap`、`sandbox`、`httpd` 共 5 组命令（`COMMANDS: [&str; 43]`），`System Info` 面板新增 `App/Lic` 与 `HTTP/SB` 行，Kiosk 看板升级为 `WMOS v7.0.0 // APPLIANCE & AI SANDBOX KIOSK` 并实时显示 `MODE`/`LIC`/`HTTP :8080` 与 `SB <snaps>/<audit>`。
  - **纯标准库 Python Agent SDK 与第 11 章课程（`tools/wmos_agent_sdk.py`、`docs/APPLIANCE_AND_SANDBOX.md`、`docs/book/11-appliance-license-and-ai-sandbox.md`）**：提供 `WmosSandboxClient`、`rollback_guard` 上下文管理器与 `--smoke-test` 自检入口，配套垂直设备商业化手册及第 11 章源码剖析教程。
  - **QEMU `hostfwd` 闭环联调与 CI 校验（`scripts/verify-qemu.sh` & `.github/workflows/build.yml`）**：工作流新增 `python3 --version` 与 `python3 -m py_compile tools/wmos_agent_sdk.py` 检查；`verify-qemu.sh` 扩展至 24 项基础串口标记（新增 `[wmos] license ok`、`[wmos] sandbox ok`、`[wmos] httpd ok port=8080`），Boot #1 动态生成并激活 `WMOS-PRO-` 密钥、切换 `appliance mode sandbox` 并实测 `snap`/`sandbox test`/`httpd status`；Boot #2 通过 `-netdev user,id=n0,hostfwd=tcp:127.0.0.1:18080-:8080 -device e1000,netdev=n0` 验证 `tier=PRO` 冷重启持久化并对 live QEMU 虚拟机执行 `python3 tools/wmos_agent_sdk.py --url http://127.0.0.1:18080 --smoke-test`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu clean && cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings（ELF64 `560360` B，`e_entry=0xffffffff8003cd60`，`PT_LOAD=3`）；`tools/wmos_agent_sdk.py` `py_compile` clean，`scripts/*.sh` 纯 LF（0 `\r`），全部 Markdown 链接与 Mermaid 校验通过。
  - GitHub Actions `main`（`aa81387`）Run [`46456959616`](https://github.com/wmsir/wmos/actions/runs/46456959616) 与 Tag Run [`46457796533`](https://github.com/wmsir/wmos/actions/runs/46457796533) 均全绿通过，正式发布 [`WMOS v7.0.0`](https://github.com/wmsir/wmos/releases/tag/v7.0.0)（8/8 资产：`wmos.iso` `4833280` B、`wmos.img` `67108864` B、`wmos.qcow2` `2162688` B、`wmos.vmdk` `1900544` B、`wmos.vhd` `67125760` B、`SHA256SUMS.txt` `378` B、`boot-preview.png` `23817` B、`kiosk-preview.png` `9103` B）。

---

## [v6.0.0] - 2026-11-30

### `06da2ea` — RTOS 优先级/看门狗、Modbus/TCP、SHA-256 OTA、Kiosk/Fleet 标牌、10 章课程与正式发版

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 安全校验与 OTA 升级：`kernel/src/crypto/mod.rs`、`kernel/src/crypto/sha256.rs`、`kernel/src/ota/mod.rs`
  - 网络与工业协议：`kernel/src/net/tcp.rs`（`MAX_HTTP_BYTES = 128 * 1024`、`http_get_body`、Modbus/TCP FC03/FC06）
  - 调度、看门狗与磁盘只读保护：`kernel/src/task/mod.rs`、`kernel/src/fs/mod.rs`、`kernel/src/main.rs`
  - Fleet 标牌、Kiosk 全屏看板与 38 命令终端：`kernel/src/iot/fleet.rs`、`kernel/src/gfx/{mod.rs,kiosk.rs,desktop.rs}`、`kernel/src/shell.rs`
  - CI 验证与 Release 工作流：`scripts/verify-qemu.sh`、`.github/workflows/build.yml`
  - 10 章教材、硬件实验室与商业化文档：`docs/book/README.md`、`docs/book/01-boot-and-ci.md` 至 `docs/book/10-iot-ota-kiosk.md`、`docs/HARDWARE_KIT.md`、`docs/COMMERCIAL.md`、`firmware/esp32_wmos_node/esp32_wmos_node.ino`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **纯 Rust SHA-256 与自验签 OTA（`crypto/sha256.rs` & `ota/mod.rs`）**：实现 `#![no_std]` FIPS 180-4 `Sha256`（`digest`/`hex`/`self_test`），开机输出 `[wmos] sha256 self-test ok`；`ota::pull_verified(ip, port, path, dest_name)` 通过 `tcp::http_get_body` 拉取二进制载荷与 `<path>.sha256`，比对 64 位小写十六进制摘要后写入 `/disk/<dest>`（无盘回退 RAMFS）并输出 `[wmos] ota verified sha256=<hex> dest=<path> bytes=<n>`。
  - **Modbus/TCP 工业 PLC 客户端（`net/tcp.rs`）**：将 `MAX_HTTP_BYTES` 提升至 `128 * 1024`（`128 KiB`）、升级 MQTT `clientId` 为 `"wmos-v6"` 并新增 `modbus_read_holding`（FC `0x03`，`1..=32` 寄存器）与 `modbus_write_single`（FC `0x06`，回显校验）。
  - **任务优先级、看门狗与 Kiosk 只读锁（`task/mod.rs`、`fs/mod.rs` & `main.rs`）**：为任务引入 `TaskPriority::{Critical, Normal, Idle}` 与 `WdtStats`（`wdt_kick()`/`wdt_stats()`，判断 `kicks > 0 && pit::ticks().wrapping_sub(last_tick) < 500`）；`fs::mod` 新增 `DISK_READONLY: AtomicBool` 与 `set_disk_readonly` / `is_disk_readonly`，只读开启时拦截 `/disk/` 的 `write`/`append`/`touch`/`remove`，输出 `[wmos] fs write blocked (ro)` 并返回 `Err("Read-only kiosk mode")`。
  - **Fleet 标牌、Kiosk 全屏看板与 38 命令终端（`iot/fleet.rs`、`gfx/{kiosk,desktop}.rs` & `shell.rs`）**：新增 `FleetSignage` 远程标牌同步（`fleet::sync` 输出 `[wmos] fleet sync ok`）与全屏 Kiosk 看板（顶部 `DISK RO`/`DISK RW` 徽章、2x RTC 时钟、Fleet 卡片及底部状态栏，`ESC` 退出并输出 `[wmos] kiosk mode=on|off`）；Start 菜单扩至 10 项（新增 `Kiosk Signage`），`System Info` 升级至 `v6.0.0` 并展示 `WDT/Disk`；`COMMANDS` 扩至 38 条，新增 `sha256`、`wdt`、`modbus`、`ota`、`fleet`、`kiosk`。
  - **教材与 ESP32 硬件套件（`docs/book/` & `firmware/`）**：新增 `firmware/esp32_wmos_node/esp32_wmos_node.ino`、`docs/HARDWARE_KIT.md`、`docs/COMMERCIAL.md` 与 10 章实战课程手册（`docs/book/README.md` 及 `01..10` 章）。
  - **QEMU 闭环扩展与 8 资产 Release（`scripts/verify-qemu.sh` & `.github/workflows/build.yml`）**：`verify-qemu.sh` 将必检基础串口标记扩至 21 项（新增 `[wmos] sha256 self-test ok`），在 Mock IoT Hub 新增 Modbus/TCP `15020`（FC03/FC06）与 HTTP `/ota/app.elf`、`/ota/app.elf.sha256`、`/fleet/signage.txt` 路由，实测 `modbus read/write`、`ota pull` + `exec /disk/otaapp.elf`、`fleet sync`、`kiosk ro on` + 拦截写盘验证及 `kiosk start`，同时导出 `dist/boot-preview.png` 与 `dist/kiosk-preview.png`；工作流上传并随 `v*` 标签自动发布全部 8 项 Release 资产。
- **验证结果**：
  - GitHub Actions `main` Run [`46442633897`](https://github.com/wmsir/wmos/actions/runs/46442633897) 全绿通过。
  - GitHub Actions Tag Run [`46443089743`](https://github.com/wmsir/wmos/actions/runs/46443089743) 全绿通过（`wmos-images` `3747640` B、`wmos-ci-logs-and-preview` `25282` B），正式发布 [`WMOS v6.0.0`](https://github.com/wmsir/wmos/releases/tag/v6.0.0)（8/8 资产：`wmos.iso` `4771840` B、`wmos.img` `67108864` B、`wmos.qcow2` `2097152` B、`wmos.vmdk` `1835008` B、`wmos.vhd` `67125760` B、`SHA256SUMS.txt` `378` B、`boot-preview.png` `23224` B、`kiosk-preview.png` `8984` B）。

---

## [v5.0.0] - 2026-11-27

### `655a2f5` & `de69bfb` — DHCP、TCP/HTTP/MQTT、COM2 MCU UART、`WMOS IoT Hub` 与正式发版

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 串口、网络与 IoT 内核子系统：`kernel/src/arch/serial.rs`、`kernel/src/net/mod.rs`、`kernel/src/net/tcp.rs`、`kernel/src/iot/mod.rs`、`kernel/src/main.rs`
  - 图形界面与终端：`kernel/src/gfx/apps.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/shell.rs`
  - IoT 闭环验证与文档：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **COM2 MCU 串口驱动 (`arch/serial.rs`)**：保留 COM1 (`0x3F8`) 内核日志通道，新增 COM2 (`0x2F8`, `115200 8N1`) `com2_init()`、`com2_write_bytes()` 与 `com2_exchange_line(cmd, timeout_ticks)`（先排空残留 RX、写入换行命令并在 PIT 超时内轮询接收最多 128 字节应答行），开机打印 `[wmos] com2 mcu uart ok`。
  - **DHCPv4 与 UDP 往返交换 (`net/mod.rs`)**：新增 `set_config`（更新 IP/掩码/网关并清空 ARP 缓存）、`dhcp_acquire()`（经 UDP `68 -> 67` 广播以 `DHCP_XID = 0x574D_5635` 完成 `DHCPDISCOVER`/`DHCPOFFER`/`DHCPREQUEST`/`DHCPACK` 租约获取）与 `udp_exchange`（在 `40000..=49999` 临时端口发送并等待回复）。
  - **TCP 状态机、HTTP/1.0 与 MQTT 3.1.1 (`net/tcp.rs`)**：实现基于伪首部校验和的同步 `TcpStream`（`SYN`/`SYN+ACK`/`ACK`/`PSH+ACK`/`FIN+ACK`/`RST`）、`http_get(dst_ip, port, path)`（上限 `MAX_HTTP_BYTES = 4096`）与 `mqtt_publish(broker_ip, port, topic, payload)`（发送 `CONNECT`、`CONNACK` 校验、QoS-0 `PUBLISH` 与 `DISCONNECT`）。
  - **IoT 智能家居设备中心 (`iot/mod.rs` & `main.rs`)**：实现 `DeviceKind::{WifiHttp, WifiMqtt, WifiUdp, UartMcu}` 与 `SmartDevice`，预置 4 台设备（`lamp` / `ac` / `plug` / `mcu`）并输出 `[wmos] iot hub ok devices=4`；支持 `toggle(id)`（记录 `[wmos] iot toggle <id> ok state=<on|off>`）、`mcu_send(cmd)`（记录 `[wmos] mcu ok <reply>`）与 `set_endpoint`。
  - **6 窗口桌面 `WMOS IoT Hub` 与 32 命令终端 (`gfx/{apps,desktop}.rs` & `shell.rs`)**：新增 `IotApp`（`[DHCP]`/`[Refresh]`、设备 `[ON ]`/`[OFF]` 状态、行内 `[Toggle]` 与 MCU `[Temp]` 按钮）；桌面扩展至 6 窗口、6 动态任务栏标签与 9 项 Start 菜单；`System Info` 升级至 `wmos v5.0.0` 并展示动态 IP 与 IoT 设备概览；终端新增 `dhcp`、`ipset`、`http`、`mqtt`、`mcu`、`iot list|toggle|set` 与 `open iot`（输出 `[wmos] dhcp ok`、`[wmos] http ok`、`[wmos] mqtt ok`）。
  - **CI Mock IoT Hub + Virtual MCU 闭环验证 (`scripts/verify-qemu.sh`)**：UEFI Boot #1 启动后台 Python Mock IoT Hub（HTTP `18080`、MQTT `11883`、UDP `18888`）与 `/tmp/wmos-mcu.sock` COM2 虚拟 MCU（等待 `[wmos] ready` 后连接，避免 OVMF 引导阶段回显干扰 Limine 超时），注入全套 IoT/DHCP/HTTP/MQTT/UDP/MCU/FAT32/e1000/Ring-3 命令并校验 `dist/qemu-uefi.log`、`dist/iot-mock.log`、`mtype` 及 Boot #2 冷重启。
- **验证结果**：
  - GitHub Actions `main` Run [`46030526010`](https://github.com/wmsir/wmos/actions/runs/46030526010) 全绿通过（`wmos-images` `3705937` B、`wmos-ci-logs-and-preview` `18509` B）。
  - GitHub Actions Tag Run [`46031016285`](https://github.com/wmsir/wmos/actions/runs/46031016285) 全绿通过，正式发布 [`WMOS v5.0.0`](https://github.com/wmsir/wmos/releases/tag/v5.0.0)（7/7 资产：`wmos.iso` `4755456` B、`wmos.img` `67108864` B、`wmos.qcow2` `2031616` B、`wmos.vmdk` `1769472` B、`wmos.vhd` `67125760` B、`SHA256SUMS.txt` `378` B、`boot-preview.png` `21785` B）。

---

## [v4.2.0-release] - 2026-11-27

### `19e5e91` — 自动化 GitHub Release 发布工作流与 `v4.2.0` 正式发版

- **变更类型**：`ci` / `docs`
- **改动文件**：
  - `.github/workflows/build.yml`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **自动化 GitHub Release 发布（`.github/workflows/build.yml`）**：扩展 `push` 触发器以同时监听全部分支（`branches: ["**"]`）与版本标签（`tags: ["v*"]`）；为 `build-and-verify` 作业赋予 `permissions: contents: write`；在 QEMU 验证与日志上传后新增 `Publish GitHub Release` 步骤（`if: startsWith(github.ref, 'refs/tags/v')`），调用 `softprops/action-gh-release@v2`（`generate_release_notes: true`、`fail_on_unmatched_files: true`）自动发布 `dist/wmos.iso`、`dist/wmos.img`、`dist/wmos.qcow2`、`dist/wmos.vmdk`、`dist/wmos.vhd`、`dist/SHA256SUMS.txt` 与 `dist/boot-preview.png` 共 7 项 Release 资产。
  - **文档同步**：更新 `docs/DESIGN.md` 第 6 节 CI/Release 流程与 `README.md` 从 GitHub Releases 下载及 `git tag` 发版指南，并补全 `[v4.2.0]` 的提交 SHA 与 CI Run 记录。
- **验证结果**：
  - GitHub Actions Tag Run [`46002497939`](https://github.com/wmsir/wmos/actions/runs/46002497939) 全绿通过，正式发布 [`WMOS v4.2.0`](https://github.com/wmsir/wmos/releases/tag/v4.2.0)（7/7 资产：`wmos.iso` `4698112` B、`wmos.img` `67108864` B、`wmos.qcow2` `2031616` B、`wmos.vmdk` `1769472` B、`wmos.vhd` `67125760` B、`SHA256SUMS.txt` `378` B、`boot-preview.png` `22635` B）。

---

## [v4.2.0] - 2026-11-27

### `fa445d9` — Ring-3 用户态隔离、`syscall`/`sysret` ABI、ELF64 加载器与 `/bin/hello.elf` CI 验证

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 架构、系统调用与地址空间隔离：`kernel/src/arch/{gdt.rs,idt.rs,mod.rs,syscall.rs}`、`kernel/src/mem/vmm.rs`
  - 用户态 ELF64 加载器与入口：`kernel/src/user/{mod.rs,elf.rs}`、`kernel/src/main.rs`
  - 终端、桌面与用户态汇编：`kernel/src/shell.rs`、`kernel/src/gfx/desktop.rs`、`user/hello.S`
  - 打包、验证与文档：`scripts/build-images.sh`、`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **7 项 GDT 与 Ring-3 异常隔离 (`arch/gdt.rs` & `arch/idt.rs`)**：GDT 扩展至 7 项（`0x00` Null、`0x08` `KERNEL_CS`、`0x10` `KERNEL_DS`、`0x18`/`0x1B` `USER_DS`、`0x20`/`0x23` `USER_CS`、`0x28`/`0x30` 16 字节 TSS），新增 16 KiB `TSS_RSP0_STACK` 绑定 `tss.rsp[0]`；`isr_dispatch` 对 `(frame.cs & 3) == 3` 的 CPL=3 异常打印 `[wmos] user fault vec=<v> err=<e> rip=<r>` 并调用 `syscall::abort_user_from_fault(-1)` 安全回退，不导致内核停机。
  - **独立用户地址空间 (`mem/vmm.rs`)**：新增 `USER_ACCESSIBLE (1 << 2)`、`kernel_cr3()`、`write_cr3()` 与 `UserAddressSpace`（复制高半核 `256..512`、清零低半部 `0..256`，通过 `map_user_page` / `ensure_user_page` 按需分配并跟踪全部数据与页表帧，退出时 `Drop` 自动释放）。
  - **`syscall`/`sysret` 快速系统调用与用户态切换 (`arch/syscall.rs`)**：配置 `IA32_EFER.SCE`、`IA32_STAR = (0x0010 << 48) | (0x0008 << 32)`、`IA32_LSTAR` 与 `IA32_FMASK = 0x200`；采用专用 16 KiB `SYSCALL_STACK` 与 `global_asm!` `syscall_entry` / `enter_user_trampoline` / `syscall_return_to_kernel` 实现 `SYS_WRITE (1)`（带 `USER_ADDR_LIMIT` 边界及页映射校验并输出 `[wmos] user: <line>`）、`SYS_GETPID (20)`、`SYS_EXIT (60)`、`SYS_UPTIME (96)`；`main.rs` 初始化后输出 `[wmos] syscall+ring3 ok`。
  - **ELF64 加载器与终端/桌面集成 (`user/elf.rs`、`shell.rs` & `gfx/desktop.rs`)**：实现 `ExecOutput` 与 `run_elf(bytes)`，校验 `ET_EXEC` / `EM_X86_64`、`PT_LOAD` 边界并映射 16 KiB 用户栈（`0x0000_7FFF_F000_0000..+0x4000`），同步运行后输出 `[wmos] user elf exit=<code>`；终端扩展至 26 条命令并新增 `exec <path>`，桌面顶栏与 `System Info` 升级至 `wmos v4.2.0` 并新增 `Ring-3  : Syscall + ELF64 READY`。
  - **用户态示例与 CI 闭环验证 (`user/hello.S` & `scripts/*.sh`)**：新增 AT&T 汇编 `user/hello.S`（调用 `SYS_WRITE`、`SYS_GETPID`、`SYS_UPTIME`、`SYS_EXIT`），由 `build-images.sh` 静态链接为 `dist/hello.elf`（`0x400000`）并打包至 ISO `/bin/hello.elf` 与磁盘 `::/bin/hello.elf`；`verify-qemu.sh` 在 BIOS/UEFI 双模式必检 `[wmos] syscall+ring3 ok`，并在 UEFI Boot #1 注入 `exec /disk/bin/hello.elf` 严格断言用户态输出与 `[wmos] user elf exit=0`。
- **验证结果**：
  - GitHub Actions Run [`45993761160`](https://github.com/wmsir/wmos/actions/runs/45993761160) 全绿通过（BIOS + UEFI Boot #1 `exec /disk/bin/hello.elf` 输出两行用户态日志与 `[wmos] user elf exit=0`、`ping 10.0.2.2 ok rtt=10ms`、`mtype ::/PERSIST.TXT => hello-v4` + Boot #2 冷重启 `[wmos] fs cat disk/persist.txt ok`，产出 `wmos-images` `3583263` B 与 `wmos-ci-logs-and-preview` `19051` B）。

---

## [v4.1.0] - 2026-11-27

### `5498275` — Intel e1000 网卡 DMA 驱动、IPv4/ARP/ICMP/UDP 协议栈与 `ping`/`ifconfig` CI 验证

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - PCI 与 Intel e1000 驱动：`kernel/src/drivers/pci.rs`、`kernel/src/drivers/mod.rs`、`kernel/src/drivers/e1000.rs`
  - 网络协议栈与主循环：`kernel/src/net/mod.rs`、`kernel/src/main.rs`
  - 终端网络命令与桌面监控：`kernel/src/shell.rs`、`kernel/src/gfx/desktop.rs`
  - CI 网络验证与文档：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **PCI `bar0` 扩展 (`drivers/pci.rs`)**：`PciDevice` 新增 `pub bar0: u32`（读取配置空间偏移 `0x10`）。
  - **Intel e1000/e1000e DMA 驱动 (`drivers/e1000.rs`)**：识别 Intel `0x8086`（`0x100E`/`0x10D3`/`0x100F`/`0x1004`），开启 Memory Space + Bus Master (`0x04 |= 0x06`)，将 `bar0 & !0xFFF` 共 `32` 页（`128 KiB`）以非缓存属性映射至 `E1000_MMIO_VIRT (0xFFFF_B001_0000_0000)`；屏蔽中断、置位 `SLU`、读取 `RAL0`/`RAH0` 或 `EERD` EEPROM MAC 地址，并基于 PMM 物理帧建立 `16` 槽 `RxDesc` / `TxDesc` 环形缓冲区与 `2048 B` 收发缓冲，提供 `init`、`info`、`send_frame`、`poll_recv` 与 `stats`。
  - **IPv4/ARP/ICMP/UDP 协议栈 (`net/mod.rs` & `main.rs`)**：默认配置静态 QEMU SLIRP 地址 `10.0.2.15/24`（网关 `10.0.2.2`）；实现 RFC 1071 校验和、`ARP_CACHE_SIZE = 16` 缓存及解析重试、`ICMP_ECHO_ID = 0x574D` Echo 请求/回复（含自动响应入站 ARP/ICMP Echo）以及最大 `1472 B` 载荷 `send_udp`；`kmain` 输出 `[wmos] e1000 ok mac=<mac>`、`[wmos] net ok ip=<ip> gw=<gw>`（无网卡时输出 `[wmos] e1000 skipped`）并在事件循环每轮执行 `net::poll()`。
  - **Shell 网络命令与 `System Info` 集成 (`shell.rs` & `gfx/desktop.rs`)**：终端扩展至 `25` 条命令，新增 `ifconfig`、`ping [ip]`（发送 3 次 ICMP 探测并输出 `[wmos] ping <ip> ok rtt=<ms>ms`）与 `udp <ip> <port> <msg>`（输出 `[wmos] udp sent <ip>:<port>`）；桌面顶栏与 `System Info` 升级至 `wmos v4.1.0` 并实时展示 `Net` IPv4 与 TX/RX 包统计。
  - **CI e1000 + `ping` 闭环验证 (`scripts/verify-qemu.sh`)**：UEFI Boot #1 挂载 `-netdev user,id=net0 -device e1000,netdev=net0`，注入 `ifconfig` 与 `ping 10.0.2.2` 并严格断言 `[wmos] e1000 ok mac=`、`[wmos] net ok ip=10.0.2.15`、`[wmos] cmd: ifconfig`、`[wmos] cmd: ping 10.0.2.2` 及 `[wmos] ping 10.0.2.2 ok`，完整保留 BIOS、FAT32 写入、`mtype` 与 Boot #2 冷重启检查。
- **验证结果**：
  - GitHub Actions Run [`45991687075`](https://github.com/wmsir/wmos/actions/runs/45991687075) 全绿通过（BIOS + UEFI Boot #1 `[wmos] e1000 ok mac=52:54:00:12:34:56`、`[wmos] ping 10.0.2.2 ok rtt=10ms` + `mtype ::/PERSIST.TXT => hello-v4` + Boot #2 冷重启 `[wmos] fs cat disk/persist.txt ok` 全部通过，产出 `wmos-images` `3576527` B 与 `wmos-ci-logs-and-preview` `18018` B）。

---

## [v4.0.0] - 2026-11-27

### `2c01a9d` — AHCI DMA 写入、FAT32 根目录 `/disk/<8.3>` 持久化与冷重启 CI 校验

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - AHCI 写盘与 FAT32 持久化：`kernel/src/drivers/ahci.rs`、`kernel/src/fs/fat32.rs`、`kernel/src/fs/mod.rs`
  - 图形应用、桌面与终端：`kernel/src/gfx/apps.rs`、`kernel/src/gfx/desktop.rs`、`kernel/src/shell.rs`
  - 持久化校验与文档：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **AHCI DMA 写扇区与缓存刷盘 (`drivers/ahci.rs`)**：`issue_dma_cmd` 支持写方向位 `flags = 5 | (1 << 6)` 与零 PRDT 刷盘命令；新增 `write_sectors(lba, count, buf)`（最大 8 扇区 / 4 KiB 分片经 `(dma_phys + hhdm)` 发送 `ATA_CMD_WRITE_DMA_EXT (0x35)`，末尾下发 `ATA_CMD_FLUSH_CACHE_EXT (0xEA)` 确保落盘）。
  - **FAT32 根目录 8.3 读写与簇链管理 (`fs/fat32.rs` & `fs/mod.rs`)**：`Fat32Volume` 记录 `num_fats`、`sectors_per_fat`、`root_cluster`、`total_clusters`；新增 `encode_short_name`、`set_fat_entry`（多 FAT 镜像同步）、`alloc_chain`、`free_chain`、`scan_root_dir`、`write_root_file`（支持空槽复用与目录簇扩容）与 `delete_root_file`（标记 `0xE5` 并释放簇链）。`split_disk_root` 限定仅根目录 `/disk/<8.3>` 可写可删，子目录（`/disk/boot`、`/disk/EFI`）继续受保护；读取增加大小写不敏感匹配兜底；新增串口标记 `[wmos] fs disk write <norm> ok (<B> B)` 与 `[wmos] fs disk rm <norm> ok`。
  - **GUI 与 Shell 可写 `/disk/` 集成 (`gfx/{apps,desktop}.rs` & `shell.rs`)**：`NotepadApp` 通过 `is_disk_readonly_path` 放行根目录 `/disk/<8.3>` 保存且在写入失败时显示 `Error`；`FilesApp` 支持删除根目录 `/disk/<8.3>` 磁盘文件并显示 `FAT32 RW` / `Protected` / `RAMFS` 状态；桌面顶栏、`System Info` 与终端 `help`/`info`/`about` 升级至 `wmos v4.0.0`，支持 `write`/`append`/`touch`/`rm` 操作 `/disk/<8.3>`。
  - **CI 持久化与冷重启闭环验证 (`scripts/verify-qemu.sh`)**：UEFI Boot #1 挂载副本镜像 `dist/wmos-persist-test.img` 注入 `write /disk/persist.txt hello-v4`；宿主 `mtype -i dist/wmos-persist-test.img@@2M ::/PERSIST.TXT` 验证 `hello-v4` 落盘；UEFI Boot #2 冷重启挂载同一镜像注入 `cat /disk/persist.txt` 并断言 `[wmos] fs cat disk/persist.txt ok`。
- **验证结果**：
  - GitHub Actions Run [`45989950613`](https://github.com/wmsir/wmos/actions/runs/45989950613) 全绿通过（BIOS + UEFI Boot #1 写入 `/disk/persist.txt` + `mtype ::/PERSIST.TXT => hello-v4` + UEFI Boot #2 冷重启读取 `[wmos] fs cat disk/persist.txt ok` 全部通过，产出 `wmos-images` `3517455` B 与 `wmos-ci-logs-and-preview` `17962` B）。

---

## [v3.0.0] - 2026-11-27

### `c592cb9` — PCI 枚举、AHCI SATA DMA、FAT32 `/disk/` 挂载、3 任务调度与多主题桌面

- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - 内核、PCI/AHCI 与调度：`kernel/src/main.rs`、`kernel/src/arch/{io.rs,cpu.rs}`、`kernel/src/mem/vmm.rs`、`kernel/src/drivers/{mod.rs,pci.rs,ahci.rs}`、`kernel/src/task/mod.rs`
  - FAT32 与存储：`kernel/src/fs/{mod.rs,fat32.rs}`
  - 主题、文件管理器与终端：`kernel/src/gfx/{color.rs,apps.rs,desktop.rs}`、`kernel/src/shell.rs`
  - 校验与文档：`scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - **PCI 枚举 (`drivers/pci.rs`)**：基于 `0xCF8`/`0xCFC` 扫描总线 `0..=7`、设备 `0..32` 与多功能设备，输出 `[wmos] pci ok devices=<n>`。
  - **AHCI SATA DMA (`drivers/ahci.rs` & `mem/vmm.rs`)**：VMM 新增 `WRITE_THROUGH` / `CACHE_DISABLE` 与 `hhdm_offset()`；映射 HBA BAR5 至 `0xFFFF_B000_0000_0000`，使用 PMM 物理 DMA 中转帧执行 `IDENTIFY (0xEC)` 与 `READ_DMA_EXT (0x25)`，输出 `[wmos] ahci ok disks=0|1`。
  - **GPT + FAT32 只读 `/disk/` 挂载 (`fs/fat32.rs` & `fs/mod.rs`)**：解析 GPT `EFI PART` (`ef00` GUID) 与 FAT32 BPB/簇链/LFN+8.3 文件名，透明集成于 `disk/` 路径并强制写保护，输出 `[wmos] disk fat32 ok files=<n>` 或 `skipped`。
  - **协作式多任务调度器 (`task/mod.rs`)**：通过 `global_asm!` `switch_context` / `task_trampoline` 运行 3 个 16 KiB 栈任务（`desktop-ui`、`sys-monitor`、`idle-worker`），开机验证 2 次切换并输出 `[wmos] sched ok tasks=3`，主循环每轮调用 `task::yield_now()`。
  - **ACPI 关机 (`arch/{io,cpu}.rs`)**：新增 16/32 位端口读写与 `cpu::shutdown()`（`0x604`/`0xB004` `0x2000`、`0x4004` `0x3400`）。
  - **GUI 与 Shell 升级 (`gfx/{color,apps,desktop}.rs` & `shell.rs`)**：新增 `Theme::{Dark, Ocean, Amber}`、5 窗口桌面与 `WMOS Files` 文件管理器（支持浏览与只读打开 `/disk/` 文件）、8 项 Start 菜单（含主题切换与 `Shutdown`）；终端扩展至 22 条命令（新增 `lspci`、`ps`、`disks`、`theme`、`poweroff` 及 `ls /disk`、`cat /disk/<path>`、`open files`、`open notepad <file>`）。
  - **CI 校验与文档同步**：`scripts/verify-qemu.sh` 在 UEFI 模式挂载 `dist/wmos.img` 验证真实 AHCI + FAT32 `/disk/` 挂载，校验 17 项启动标记与 7 条交互命令（含 `cat /disk/boot/limine/limine.conf` 与 `open files`）；同步更新 `docs/DESIGN.md`、`docs/CHANGELOG.md` 与 `README.md`。
- **验证结果**：
  - 本地 `cargo +stable-x86_64-pc-windows-gnu clean && cargo +stable-x86_64-pc-windows-gnu build --release`（inside `kernel/`）：0 errors, 0 warnings；ELF64 (`355536` B, `e_entry=0xffffffff8000ccb0`, 3 `PT_LOAD`)、`.sh` 纯 LF 与零禁用标记检查全部通过。
  - 待提交推送后由 GitHub Actions `Build and Verify WMOS` 执行云端 BIOS/UEFI + SATA 磁盘交互验证。

---

## [v2.0.0] - 2026-11-27

### `4bd2fd7` — 新增内核堆、CMOS RTC、RAMFS、双缓冲桌面、Paint/Notepad 应用与文档同步
- **变更类型**：`feat` / `ci` / `docs`
- **改动文件**：
  - `kernel/src/main.rs`、`kernel/src/arch/{mod.rs,rtc.rs}`、`kernel/src/mem/{mod.rs,heap.rs}`、`kernel/src/fs/mod.rs`
  - `kernel/src/shell.rs`、`kernel/src/gfx/{mod.rs,fb.rs,ui.rs,apps.rs,desktop.rs}`
  - `scripts/verify-qemu.sh`、`docs/DESIGN.md`、`docs/CHANGELOG.md`、`README.md`
- **变更摘要**：
  - 实现 `HEAP_START = 0xFFFF_A000_0000_0000` 全局分配器、`0x70`/`0x71` CMOS RTC、`BTreeMap` RAMFS、`Vec<u32>` RAM 双缓冲帧缓存、`PaintApp` / `NotepadApp`、Start 菜单以及支持历史与 Tab 补全的 17 命令终端。
- **验证结果**：
  - GitHub Actions Run [`45925487872`](https://github.com/wmsir/wmos/actions/runs/45925487872) 全绿通过（BIOS + UEFI 双模式与 `ls`/`write`/`cat`/`date`/`open paint` 交互全部通过，产出 `wmos-images` `3372980` B 与 `wmos-ci-logs-and-preview` `12830` B）。

---

## [docs-baseline] - 2026-11-27

### `bec16e4` — 新增系统设计文档、变更日志与强制文档同步规范
- **变更类型**：`docs`
- **改动文件**：
  - `docs/DESIGN.md`、`docs/CHANGELOG.md`、`AGENTS.md`、`README.md`
- **变更摘要**：
  - 建立代码核验版 `docs/DESIGN.md`、`docs/CHANGELOG.md` 与 `AGENTS.md` 文档同步硬性规范，并在 `README.md` 顶部补充规范入口与目录树。
- **验证结果**：
  - GitHub Actions Run [`45922116722`](https://github.com/wmsir/wmos/actions/runs/45922116722) 全绿通过（`wmos-images` `3170777` B、`wmos-ci-logs-and-preview` `12454` B）。

---

## [v1.0.0-mvp] - 2026-11-27

### `c494b6d` — 修复 PS/2 鼠标初始化与中断状态同步竞争
- **变更类型**：`fix`
- **改动文件**：
  - `kernel/src/drivers/{ps2.rs,mouse.rs,keyboard.rs}`
- **变更摘要**：
  - `ps2::init()` 在发送鼠标 `0xF6` / `0xF4` 与 `flush()` 期间保持 IRQ1/IRQ12 屏蔽，并在 `mouse`/`keyboard` 中增加 `0x64` 状态校验与 `cycle == 0` 同步校验。
- **验证结果**：
  - GitHub Actions Run [`45913901340`](https://github.com/wmsir/wmos/actions/runs/45913901340) 全绿通过（`[wmos] mouse active (756, 385)` 与 `[wmos] cmd: help` 均通过，产出 `wmos-images` `3170785` B）。

### `481a0ac` — 升级 `wmos v1.0.0-mvp` 完整内核、内存管理、PS/2 驱动与交互桌面终端
- **变更类型**：`feat`
- **改动文件**：
  - `kernel/src/arch/{mod.rs,cpu.rs,gdt.rs,idt.rs,pic.rs,pit.rs}`、`kernel/src/mem/{mod.rs,pmm.rs,vmm.rs}`
  - `kernel/src/drivers/{mod.rs,ps2.rs,keyboard.rs,mouse.rs}`、`kernel/src/shell.rs`、`kernel/src/gfx/{mod.rs,fb.rs,ui.rs,desktop.rs}`、`kernel/src/main.rs`、`scripts/verify-qemu.sh`、`README.md`
- **变更摘要**：
  - 新增 GDT/TSS（16 KiB IST1）、256 项 IDT、`8259 PIC`、`100 Hz PIT`、PMM 位图、VMM 4 级页表、PS/2 键鼠驱动、`CursorLayer` 防残影与交互终端。
- **验证结果**：
  - CI Run [`45913203157`](https://github.com/wmsir/wmos/actions/runs/45913203157) 暴露 PS/2 鼠标初始化锁存竞争，已在 `c494b6d` 修复。

---

## [v0.1.0 / Step 1] - 2026-11-27

### `af625d7` — 修复 GPT 磁盘镜像 BIOS Boot 分区以支持 `limine bios-install`
- **变更类型**：`fix`
- **改动文件**：
  - `scripts/build-images.sh`
- **变更摘要**：
  - 新增 GPT 分区 1（`2048:4095`，`ef02`）供 Limine 安装 BIOS 阶段，并将 FAT32 ESP（`ef00`）移至分区 2（`@@2M`, `-T 122880`）。
- **验证结果**：
  - GitHub Actions Run [`45862122916`](https://github.com/wmsir/wmos/actions/runs/45862122916) 全绿通过（`wmos-images` `3076037` B）。

### `106f29d` — 初始化 WMOS Step 1 裸机内核、静态桌面与 CI 打包流水线
- **变更类型**：`feat`
- **改动文件**：
  - `.gitattributes`、`.gitignore`、`.github/workflows/build.yml`、`README.md`、`rust-toolchain.toml`、`boot/limine.conf`、`scripts/{build-images.sh,verify-qemu.sh}`、`kernel/`
- **变更摘要**：
  - 建立 Rust `#![no_std]` + Limine v10 引导原型、静态桌面与多格式镜像 CI 流水线。
- **验证结果**：
  - 首次 CI Run [`45861395773`](https://github.com/wmsir/wmos/actions/runs/45861395773) 内核编译与 ISO 生成成功，GPT `ef02` 问题在 `af625d7` 修复。
