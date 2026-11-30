# WMOS Vertical Appliance OS & AI Agent Sandbox Guide (`v7.0.0`)

本文档面向商业交付与平台架构师，系统阐述 **WMOS (`v7.0.0`)** 新增的两大核心商业方向：

- **Direction 1：垂直行业专用设备 OS（Vertical Appliance OS）** —— 依托硬件绑定 SHA-256 离线授权与动态设备模式切换，一键变身为 NAS、软路由、瘦客户机、数字标牌或沙箱主机。
- **Direction 2：AI Agent 安全执行沙箱（AI Agent Secure Sandbox Runtime）** —— 依托毫秒级 RAMFS 快照回滚、最小权限位掩码、Ring-3 系统调用配额熔断与原生 `#![no_std]` HTTP/1.1 JSON-RPC 接口，为自动化 Agent 提供可回滚、可审计的裸机级执行环境。

---

## 1. Direction 1：垂直行业专用设备 OS 与离线硬件授权

### 1.1 五大设备形态（`ApplianceMode`）

通过 [kernel/src/license/mod.rs](../kernel/src/license/mod.rs) 中的 `ApplianceMode` 与终端命令 `appliance mode <mode>`，系统可在不停机条件下切换业务运行形态并同步呈现在桌面 `System Info`、`Kiosk` 标牌及 `GET /api/status` 中：

| 模式标识符 | 枚举成员 | 典型商业产品形态 | 核心依赖子系统 |
| :--- | :--- | :--- | :--- |
| `desktop` | `ApplianceMode::Desktop` | 轻量工控桌面 / 运维工作站 | 6 窗口双缓冲桌面、43 命令终端 |
| `nas` | `ApplianceMode::Nas` | 嵌入式存储盒子 / 数据采集盒 | AHCI SATA DMA、GPT FAT32 `/disk/`、HTTP 巡检 |
| `router` | `ApplianceMode::Router` | 工业边界软路由 / 协议网关 | Intel e1000 DMA、DHCP/ICMP/UDP/TCP、Modbus/TCP |
| `thinclient` | `ApplianceMode::ThinClient` | 政务/医疗/酒店只读瘦客户机 | `kiosk ro on` 只读锁、WDT 自愈、`fleet sync` |
| `sandbox` | `ApplianceMode::Sandbox` | AI Agent 专用微内核沙箱宿主 | `sandbox` 毫秒快照、能力鉴权、`HTTP :8080` API |

### 1.2 硬件绑定 SHA-256 离线授权机制

针对无公网接入的工控与政企内网设备，WMOS 采用纯离线确定性硬件绑定授权：
1. **硬件指纹采集（`derive_hw_id`）**：融合 CPU `CPUID` 叶 `0`/`1` 签名与 Intel e1000 网卡 MAC 地址（无网卡时回退静态盐 `"WMOS-HW"`），经 FIPS 180-4 SHA-256 哈希取前 12 位大写十六进制字符作为 `hw_id`。
2. **授权签名（`sign_key`）**：计算 `SHA-256("WMOS-V7-LIC|<hw_id>|<COM|PRO|ENT>")` 并截取前 12 位大写十六进制生成格式为 `WMOS-<COM|PRO|ENT>-<12HEX>` 的授权码。
3. **大小写不敏感激活与落盘**：`license::activate(key)` 归一化输入并比对当前硬件指纹，通过后当 `/disk/` 可写时自动持久化至 `/disk/license.key`，同时输出串口标记 `[wmos] license activated tier=<TIER>`。

### 1.3 商业版本分级与定价模型

| 授权等级 (`LicenseTier`) | 标识码 | 面向客户与解锁能力 | 建议商业定价 |
| :--- | :--- | :--- | :--- |
| **Community** | `COM` | 个人学习、教学评估、开源基础桌面与本地沙箱调试 | `$0`（默认预激活） |
| **Pro** | `PRO` | 商业 NAS / 软路由 / 瘦客户机定制、离线批量授权、HTTP 沙箱 API 商用 | `$149 / 设备` 买断或 `$39 / 年` |
| **Enterprise** | `ENT` | 产线定制主板 BSP、无限台数 OEM 密钥签发器、SLA 7x24 支持与审计合规包 | `$12,000 / 年`（含 500 节点 OEM 签发权） |

---

## 2. Direction 2：AI Agent 安全沙箱运行时

### 2.1 三重硬件级安全隔离

与传统运行在巨型宿主机 Linux 上的 Docker/Python 沙箱不同，WMOS 将沙箱直接下沉到 64 位微内核中：
1. **能力位掩码门控（Capability Bitmask）**：每次 `POST /api/agent` 请求必须携带 `X-Sandbox-Caps` 请求头，由 [kernel/src/sandbox/mod.rs](../kernel/src/sandbox/mod.rs) 解析并校验 5 个独立权限位：
   - `CAP_FS_READ` (`1 << 0`)：`fs_list`、`fs_read`
   - `CAP_FS_WRITE` (`1 << 1`)：`fs_write`、`fs_rm`
   - `CAP_NET` (`1 << 2`)：网络扩展预留位
   - `CAP_EXEC` (`1 << 3`)：`exec`
   - `CAP_SNAP` (`1 << 4`)：`snap_create`、`snap_list`、`snap_restore`
   - `CAP_ALL` (`0x1F`)：全权限掩码
2. **毫秒级 RAMFS 快照与异常自动回滚**：
   - 基于 `fs::export_ramfs_snapshot()` 与 `fs::restore_ramfs_snapshot()` 实现整个内存文件系统的原子导出与恢复（上限 `MAX_SNAPS = 16`，内置基线 `"base"` 不可删除）。
   - Agent 在执行危险写操作前调用 `snap_create`，一旦出错或检测到异常只需 `snap_restore` 即可在毫秒内彻底消除所有副作用。
3. **Ring-3 系统调用配额熔断（`SandboxPolicy`）**：
   - [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) 的 `run_elf_sandboxed(bytes, policy)` 与 [kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs) 对每次 `syscall` 计数。
   - 当调用次数超出 `policy.max_syscalls` 或在 `allow_write == false` 时尝试 `SYS_WRITE`，内核立即打印 `[wmos] sandbox quota exceeded` 并通过 `syscall_return_to_kernel(-2)` 强制终止用户进程、回收 `UserAddressSpace`。

### 2.2 不可篡改审计日志与 HTTP/1.1 API (`:8080`)

[kernel/src/net/httpd.rs](../kernel/src/net/httpd.rs) 在端口 `HTTP_PORT = 8080` 提供零外部依赖的嵌入式 HTTP/1.1 服务（并严格在调用 `sandbox::handle_agent_json` 之前释放 `HTTPD` 锁以杜绝死锁）：

| HTTP 路由 | 说明 |
| :--- | :--- |
| `GET /` | 实时 HTML 仪表板（展示 `hw_id`、授权等级、模式、IP、WDT 与快照统计） |
| `GET /api/status` | 返回 `ok`、`version`、`hw_id`、`tier`、`mode`、`ip`、`wdt_healthy`、`wdt_kicks`、`snaps`、`audit`、`ramfs_files`、`http_requests` |
| `GET /api/files` | 列出当前 RAMFS 文件名与字节大小 |
| `GET /api/audit` | 返回环形缓冲区（`MAX_AUDIT = 64`）中的全部 `AuditEntry` 记录 |
| `POST /api/agent` | 根据 `X-Sandbox-Caps` 执行 `status`、`fs_list`、`fs_read`、`fs_write`、`fs_rm`、`snap_create`、`snap_list`、`snap_restore`、`exec`、`audit` |

### 2.3 Python Agent SDK 快速上手

仓库内置纯 Python 3 标准库实现的 [tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py)：

```python
from tools.wmos_agent_sdk import WmosSandboxClient

client = WmosSandboxClient(base_url="http://127.0.0.1:18080")
with client.rollback_guard("pre_task"):
    client.fs_write("plan.txt", "step1")
    res = client.exec("/disk/bin/hello.elf", max_syscalls=64)
    print(res["stdout"])
```

端到端联调自检命令（QEMU 开启 `hostfwd=tcp:127.0.0.1:18080-:8080` 后运行）：

```bash
python3 tools/wmos_agent_sdk.py --url http://127.0.0.1:18080 --smoke-test
```
