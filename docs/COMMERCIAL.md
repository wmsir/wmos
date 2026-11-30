# WMOS Commercial Strategy & Turnkey OS Architecture (`v6.0.0`)

本文档定义 **WMOS (`wmos v6.0.0`)** 面向工业控制与垂直行业商业终端的两条商业化演进路径：

- **Direction 3（RTOS Open-Core B2B 模式）**：开源核心内核与协议栈 + 闭源/企业订阅高可靠工业增值包。
- **Direction 5（垂直行业交钥匙终端 OS）**：面向数字标牌、酒店自助机、医疗诊室叫号屏的只读防篡改、自愈、远程统一编排系统。

---

## 1. Direction 3：RTOS Open-Core B2B 商业模式

### 1.1 开源核心 vs. 商业增值模块边界

| 层级 | 授权方式 | WMOS v6.0.0 对应模块与能力 | 目标客户价值 |
| :--- | :--- | :--- | :--- |
| **开源核心层 (Open Core)** | MIT / Apache-2.0 | `kernel/src/arch/`（GDT/IDT/PIC/PIT/RTC/COM1+COM2/Syscall）、`kernel/src/mem/`（PMM/VMM/Heap）、`kernel/src/drivers/`（PCI/AHCI/e1000/PS2）、`kernel/src/fs/`（RAMFS + FAT32）、`kernel/src/net/`（DHCP/ICMP/UDP/TCP/HTTP/MQTT）、`kernel/src/user/elf.rs`、`kernel/src/gfx/` | 透明可审计、无后门、零授权费用即可完成教学、原型验证与内部评估 |
| **实时调度与看门狗增强** | 商业扩展包 | 基于 `kernel/src/task/mod.rs` 中的 `TaskPriority`（`Critical` / `Normal` / `Idle`）与 `WdtStats`（`wdt_kick` / `wdt` 命令）构建硬实时抢占插件、多核 APIC 绑定与硬件看门狗定时器驱动 | 满足 PLC 周期采集、医疗设备 UI 零卡顿与无人值守 7x24 自动复位要求 |
| **SHA-256 签名 OTA 车队服务器** | 商业扩展包 / SaaS | 配合内核 `kernel/src/crypto/sha256.rs`（`digest`/`hex`/`self_test`）与 `kernel/src/ota/mod.rs`（`pull_verified` / `ota pull`），提供分批灰度发布、Ed25519/SHA-256 双验签服务端、断点续传与失败自动回滚 | 解决百台至万台边缘终端远程升级“变砖”与固件被中间人篡改的风险 |
| **工业网关协议包 (Modbus/TCP)** | 商业扩展包 | 基于 `kernel/src/net/tcp.rs` 中的 `modbus_read_holding`（FC `0x03`）与 `modbus_write_single`（FC `0x06`）扩展为多从站轮询调度器、OPC-UA 桥接、TLS 隧道与断线本地缓存 | 一台低功耗 x86_64 工业网关即可同时接管 PLC、ESP32 传感器节点与云端 MQTT Broker |
| **Kiosk 锁定与只读存储防护** | 商业扩展包 | 基于 `kernel/src/fs/mod.rs`（`set_disk_readonly` / `is_disk_readonly`）与 `kernel/src/gfx/kiosk.rs` 构建不可绕过的只读安全策略、USB 端口白名单与远程审计日志 | 防止现场操作员误删系统引导区或恶意写入未授权 ELF64 可执行文件 |

### 1.2 OEM BSP 定制移植与 SLA 分级定价

| 服务档位 | 适用对象 | 核心交付内容 | 建议定价（参考） |
| :--- | :--- | :--- | :--- |
| **Community (开源免费)** | 个人极客、高校教学 | GitHub 公开源码（`wmos`）、QEMU/OVMF 镜像与 10 章课程教材 | `$0`（MIT / Apache-2.0） |
| **Pro Embedded (按设备或年度)** | 中小自动化厂商、IoT 方案商 | 商业 OTA 服务端授权 + Modbus/TCP 多通道网关套件 + 邮件工单 SLA（48h 响应） | `$1,800 / 年`（含 100 台终端授权，超出 `$12 / 台/年`） |
| **Enterprise OEM & BSP** | 工控主机厂、医疗/自助设备制造商 | 定制主板 ACPI/PCI/NIC BSP 移植、专属启动 Logo 与 Kiosk 锁定镜像、私有化 Fleet 控制台、7x24 电话 SLA（4h 响应）与源代码托管escrow | `$18,000` 一次性 NRE + `$8 / 台` 永久出货版税（或 `$60,000 / 年` 无限量协议） |

---

## 2. Direction 5：垂直行业交钥匙终端 OS (Turnkey Kiosk OS)

### 2.1 目标行业场景

1. **商业数字标牌（Digital Signage）**：商场导视屏、连锁餐饮价目表、电梯与楼宇公告屏。
2. **酒店与政务自助机（Hotel / Lobby Kiosk）**：大堂信息公告牌、房间环境状态展示（联动 `WMOS IoT Hub` HTTP/MQTT/UDP/COM2 设备）。
3. **医疗诊室与工业看板（Medical / Factory Terminal）**：候诊叫号信息屏、产线 PLC 寄存器实时状态大屏（通过 `modbus read` 读取寄存器并投屏）。

### 2.2 为什么 WMOS 比通用桌面系统更适合 Turnkey 终端？

- **极简攻击面与毫秒级冷启动**：内核为纯 Rust `#![no_std]` 单体高半核 ELF64（约 500 KiB 级体积），无臃肿系统服务、无弹窗更新、无“蓝屏死机”式第三方内核驱动冲突。
- **物理级只读防篡改（Read-Only Storage Guard）**：
  - 通过 `kiosk ro on` 调用 `fs::set_disk_readonly(true)`，内核文件系统层直接拦截对 `/disk/` 的 `write`、`append`、`touch` 与 `rm` 操作并记录 `[wmos] fs write blocked (ro)`。
  - 断电重启不会损坏 FAT32 分区结构；`ota pull` 仅在管理员显式关闭只读保护且 SHA-256 校验通过后才允许落盘。
- **看门狗自愈（Watchdog Self-Healing）**：
  - `kernel/src/main.rs` 主事件循环持续调用 `task::wdt_kick()` 刷新心跳计数器；`task::wdt_stats()` 实时判定 `healthy` 状态（500 ticks 窗口，约 5 秒，100 Hz PIT）。
  - 在 `kiosk::render` 全屏界面底部状态栏持续显示 `WDT OK (<kicks>)` 与网络 IP，配合硬件看门狗可在死锁时自动硬件复位。
- **远程统一内容同步与固件升级**：
  - **内容热更新**：通过 `fleet sync <ip> <port> <path>` 调用 `iot::fleet::sync()` 拉取远程最新公告文本并即时刷新 `WMOS KIOSK // INDUSTRIAL SIGNAGE v6.0.0` 全屏界面，无需重启设备。
  - **程序安全升级**：通过 `ota pull <ip> <port> <path> <dest>` 自动下载二进制及其 `.sha256` 摘要，在内存完成 FIPS 180-4 校验后才写入磁盘并交由 `exec` 执行。

### 2.3 Turnkey OS 商业订阅模型

| 订阅方案 | 终端形态 | 包含软件能力 | 计费模式 |
| :--- | :--- | :--- | :--- |
| **Signage Lite** | 商业信息展示屏 | `kiosk` 全屏标牌 + `fleet sync` 定时内容同步 + `kiosk ro on` 只读锁 | `$3.5 / 台 / 月`（按年付 `$36 / 台 / 年`） |
| **Kiosk Pro** | 酒店/医疗自助终端 | Signage Lite 全部能力 + SHA-256 签名 `ota pull` + 看门狗健康告警上报 + 远程 `reboot` | `$7 / 台 / 月`（按年付 `$72 / 台 / 年`） |
| **Industrial Plant** | 工厂产线看板 & 网关 | Kiosk Pro 全部能力 + Modbus/TCP (`modbus read/write`) + MQTT/HTTP/COM2 设备联动 | `$15 / 台 / 月`（含本地化 Fleet 私有镜像） |

---

## 3. 典型商业落地工作流（基于 v6.0.0 实机命令）

```text
1. 终端上电启动 Limine v10 -> 进入 kmain -> SHA-256 自检 ([wmos] sha256 self-test ok)
2. DHCP 自动获取局域网地址:        dhcp
3. 校验并拉取最新 Ring-3 业务模块: ota pull 10.0.2.2 18080 /ota/app.elf otaapp.elf
4. 锁定 FAT32 磁盘为只读防篡改模式: kiosk ro on
5. 拉取最新云端标牌公告内容:       fleet sync 10.0.2.2 18080 /fleet/signage.txt
6. 切换至全屏 Kiosk 商业展示模式:   kiosk start
7. 运维人员远程/本地巡检看门狗与进程: wdt / ps / ifconfig
```
