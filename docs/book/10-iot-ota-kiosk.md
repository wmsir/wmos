# 第 10 章：SHA-256 验签 OTA、Fleet 标牌同步与 Kiosk 只读终端

## 1. 学习目标

本章完成从“实验室极客玩具”到“商业级边缘工业与展示终端 OS”的最后一跃：从零实现无外部依赖的 FIPS 180-4 SHA-256 校验引擎、端到端远程 `ota pull` 安全升级、`fleet sync` 云端标牌内容拉取，以及防篡改只读锁与全屏 `Kiosk` 模式。

---

## 2. 架构原理：安全升级、只读防篡改与全屏展示闭环

```text
[1. 验签 OTA 升级]  ota pull -> HTTP 下载载荷 + .sha256 -> 内核 sha256::hex 比对 -> 落盘 /disk/
[2. 锁定只读防护]    kiosk ro on -> fs::set_disk_readonly(true) -> 拦截 write/append/touch/rm
[3. 远程内容热更新]  fleet sync -> HTTP 拉取 signage.txt -> 更新 FleetSignage (title + body)
[4. 全屏商业终端]    kiosk start -> kiosk::render (Live RTC + Signage + NET/WDT 状态栏)
```

---

## 3. 核心源码导读

### 3.1 FIPS 180-4 SHA-256 与安全 OTA（`crypto/sha256.rs`、`ota/mod.rs`）

- **[kernel/src/crypto/sha256.rs](../../kernel/src/crypto/sha256.rs)**：纯整数实现 SHA-256 64 轮压缩函数，提供 `digest(data) -> [u8; 32]`、`hex(data) -> String`（64 位小写十六进制）与启动自检 `self_test()`（校验 `b"abc"` 摘要等于 `ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad` 并输出 `[wmos] sha256 self-test ok`）。
- **[kernel/src/ota/mod.rs](../../kernel/src/ota/mod.rs)**：`pull_verified(ip, port, path, dest_name)` 先经 `tcp::http_get_body` 下载二进制与 `<path>.sha256` 校验文件，校验通过才落盘：

```rust
let actual = crypto::sha256::hex(&payload);
if !actual.eq_ignore_ascii_case(expected) {
    return Err("OTA SHA-256 verification failed");
}
let dest_path = if fs::is_disk_mounted() && !fs::is_disk_readonly() {
    let disk_key = format!("disk/{}", clean_dest);
    fs::write(&disk_key, &payload)?;
    format!("/disk/{}", clean_dest)
} else {
    fs::write(clean_dest, &payload)?;
    String::from(clean_dest)
};
```

### 3.2 只读存储锁、Fleet 同步与 Kiosk 渲染（`fs/mod.rs`、`iot/fleet.rs`、`gfx/kiosk.rs`）

- **[kernel/src/fs/mod.rs](../../kernel/src/fs/mod.rs)**：`DISK_READONLY` 原子标志启用后，任何针对 `disk/` 的 `write`、`append`、`touch` 与 `remove` 操作都会立即记录 `[wmos] fs write blocked (ro)` 并返回错误 `"Read-only kiosk mode"`。
- **[kernel/src/iot/fleet.rs](../../kernel/src/iot/fleet.rs)**：`sync(ip, port, path)` 通过 HTTP 拉取 UTF-8 标牌公告（首个非空行作为 `title`，余下各行拼接为 `body`），递增 `sync_count`、更新 `last_sync_secs = pit::uptime_secs()` 并输出 `[wmos] fleet sync ok`。
- **[kernel/src/gfx/kiosk.rs](../../kernel/src/gfx/kiosk.rs)** 与 **[kernel/src/gfx/desktop.rs](../../kernel/src/gfx/desktop.rs)**：`kiosk::render` 在双缓冲中绘制全屏商业标牌（含 `WMOS KIOSK // INDUSTRIAL SIGNAGE v6.0.0` 顶栏、`DISK RO/RW` 徽章、2 倍放大实时 RTC 时钟、`FleetSignage` 公告卡片以及底部 `NET` / `WDT` / `IOT` 状态栏）；按下 `Esc` 或执行 `kiosk stop` 即可切回 6 窗口桌面。

---

## 4. 动手实验（全套商业终端上线演练）

在 WMOS 终端依次执行完整上线流程：

```text
wmos> ota pull 10.0.2.2 18080 /ota/app.elf otaapp.elf
wmos> sha256 /disk/otaapp.elf
wmos> exec /disk/otaapp.elf
wmos> fleet sync 10.0.2.2 18080 /fleet/signage.txt
wmos> kiosk ro on
wmos> write /disk/blocked.txt test
wmos> kiosk start
```

确认 `write /disk/blocked.txt test` 被只读保护拦截，并观察全屏 `WMOS KIOSK // INDUSTRIAL SIGNAGE v6.0.0` 画面与实时跳动的时钟和 `WDT` 计数器；最后按 `Esc` 或执行 `kiosk stop` 退出 Kiosk 模式，再执行 `kiosk ro off` 解除只读锁。

---

## 5. 自测思考题

1. `ota::pull_verified` 为什么要先在内存中下载完整个文件并比对 `.sha256` 摘要，通过后再调用 `fs::write`，而不是一边接收网络包一边覆盖磁盘？
2. 开启 `kiosk ro on` 后，如果此时运行 `ota pull`，下载的固件会被允许写入 `/disk/` 吗？为什么？
3. 如果远端下发了被篡改的 `app.elf`（或 `app.elf.sha256` 少了一个字符），`pull_verified` 会如何处理？
