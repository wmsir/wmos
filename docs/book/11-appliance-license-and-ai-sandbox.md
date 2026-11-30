# 第 11 章：专用设备授权引擎、AI Agent 沙箱与嵌入式 HTTP API

## 1. 学习目标

本章将 WMOS 从单机嵌入式系统推进到“商业专用设备操作系统（Appliance OS）”与“AI Agent 裸机安全沙箱”：掌握硬件指纹绑定与 SHA-256 离线授权验证、基于 `BTreeMap` 的毫秒级 RAMFS 快照回滚、`SandboxPolicy` Ring-3 系统调用配额熔断、能力位掩码审计以及避免锁死锁的 `#![no_std]` HTTP/1.1 服务器设计。

---

## 2. 架构原理：离线授权、沙箱边界与锁顺序

```text
Python Agent SDK (tools/wmos_agent_sdk.py)
       |  HTTP/1.1 :8080 (X-Sandbox-Caps: CAP_FS_READ,CAP_SNAP,CAP_EXEC)
       v
net/httpd.rs (释放 HTTPD 锁后分发!) ---> sandbox/mod.rs (能力位校验 + AuditEntry)
       |                                         |
       |                                         +--> fs::export/restore_ramfs_snapshot
       |                                         +--> elf::run_elf_sandboxed (SandboxPolicy)
       v
license/mod.rs (CPUID + MAC -> SHA-256 hw_id -> /disk/license.key & ApplianceMode)
```

1. **为什么必须在调用 `handle_agent_json` 前释放 `HTTPD` 自旋锁？**
   - `HTTPD` 使用了关中断自旋锁（`IrqGuard`）；若持有 `HTTPD` 锁期间再调用 `sandbox::handle_agent_json` 进而触发 `FS`、`SANDBOX` 锁或进入 Ring-3 执行 `exec`，极易引发多锁嵌套死锁或长时间关中断。
   - [kernel/src/net/httpd.rs](../../kernel/src/net/httpd.rs) 先在锁内提取 `PendingRequest` 并置 `responded = true`，离开作用域自动释放 `HTTPD` 锁后，再在无锁上下文组装响应并分块发送 TCP 报文。

---

## 3. 核心源码导读

### 3.1 硬件绑定离线授权与设备模式（`kernel/src/license/mod.rs`）

- `derive_hw_id()` 读取 CPU `CPUID(0)` / `CPUID(1)` 与 `e1000::info()` MAC 地址计算 SHA-256，取前 12 位大写十六进制作为硬件指纹 `hw_id`；
- `sign_key(hw_id, tier)` 对 `"WMOS-V7-LIC|<hw_id>|<COM|PRO|ENT>"` 计算 SHA-256 生成 `WMOS-<TIER>-<12HEX>` 授权码；
- `activate(key)` 对输入执行 `trim().to_ascii_uppercase()` 实现大小写不敏感校验，写入 `/disk/license.key` 并输出 `[wmos] license activated tier=<TIER>`；`set_mode(mode)` 切换 `Desktop`/`Nas`/`Router`/`ThinClient`/`Sandbox` 五种人格。

### 3.2 快照回滚、能力矩阵与审计日志（`kernel/src/fs/mod.rs`、`kernel/src/sandbox/mod.rs`）

- [kernel/src/fs/mod.rs](../../kernel/src/fs/mod.rs) 暴露 `export_ramfs_snapshot()` 与 `restore_ramfs_snapshot()`，依托 `BTreeMap<String, Vec<u8>>` 整体克隆与替换实现毫秒级状态回滚。
- [kernel/src/sandbox/mod.rs](../../kernel/src/sandbox/mod.rs) 定义 5 个权限位常量（`CAP_FS_READ = 1 << 0`、`CAP_FS_WRITE = 1 << 1`、`CAP_NET = 1 << 2`、`CAP_EXEC = 1 << 3`、`CAP_SNAP = 1 << 4`、`CAP_ALL = 0x1F`），所有 `POST /api/agent` 请求无论放行还是拒绝均写入 64 槽环形 `AuditEntry` 审计缓冲并输出 `[wmos] agent allow <op>` 或 `[wmos] agent deny <op>`。

### 3.3 Ring-3 系统调用配额熔断（`kernel/src/arch/syscall.rs`、`kernel/src/user/elf.rs`）

```rust
if count > policy.max_syscalls {
    serial_println!("[wmos] sandbox quota exceeded");
    unsafe { syscall_return_to_kernel(-2) }
}
```

当 `elf::run_elf_sandboxed(&bytes, policy)` 运行外部 ELF64 程序时，每次触发 `syscall` 都会检查 `SYSCALL_COUNT` 与 `policy.allow_write`；一旦超限即刻打印 `[wmos] sandbox quota exceeded` 并以退出码 `-2` 安全回收用户地址空间。

### 3.4 HTTP/1.1 协议栈接入与 Python SDK（`net/mod.rs`、`tools/wmos_agent_sdk.py`）

- `net::poll()` 识别 IPv4 `proto == 6` 且目标端口 `8080` 的报文并直接路由至 `httpd::on_tcp_packet`，支持 `GET /`、`GET /api/status`、`GET /api/files`、`GET /api/audit` 与带 `Content-Length` + `X-Sandbox-Caps` 的 `POST /api/agent`。
- 宿主机上的 [tools/wmos_agent_sdk.py](../../tools/wmos_agent_sdk.py) 提供 `WmosSandboxClient` 与 `with client.rollback_guard(snap_name):` 上下文管理器，零第三方依赖即可接入任意 Python AI Agent 框架。

---

## 4. 动手实验（授权激活、沙箱配额与 SDK 联调）

在 WMOS 终端内验证离线授权、设备模式与快照命令：

```text
wmos> license status
wmos> license keygen pro
wmos> license activate WMOS-PRO-<12HEX>
wmos> appliance mode sandbox
wmos> snap create lab0
wmos> write tmp.txt hello-agent
wmos> snap restore lab0
wmos> sandbox test
wmos> sandbox audit
wmos> httpd status
```

在启用 `-netdev user,id=n0,hostfwd=tcp:127.0.0.1:18080-:8080` 的宿主机运行 Python SDK 冒烟测试：

```bash
python3 tools/wmos_agent_sdk.py --url http://127.0.0.1:18080 --smoke-test
```

---

## 5. 自测思考题

1. 在 `kernel/src/net/httpd.rs` 中，如果把 `build_http_response` 放进 `IrqGuard::acquire(&HTTPD)` 的作用域内执行 `exec` 操作，会发生什么问题？
2. 为什么 `snap_create` 与 `snap_restore` 选择对 RAMFS 而非 `/disk/` FAT32 扇区执行快照？在 AI Agent 试错场景中这样设计有什么优势？
3. 当 `WmosSandboxClient.exec("/disk/bin/hello.elf", max_syscalls=1)` 被内核熔断时，`exit_code` 返回 `-2` 的执行路径经过了哪些函数？
