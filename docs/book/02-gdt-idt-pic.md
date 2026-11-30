# 第 2 章：7 项 64 位 GDT/TSS、IDT 异常隔离、PIC 与时钟

## 1. 学习目标

本章剖析 x86_64 保护模式与长模式下的特权级底座：构建兼容 `SYSCALL`/`SYSRET` 的 7 项 GDT 与 TSS、使用 Stable Rust `global_asm!` 编写 256 项 IDT 中断入口、重映射双 8259 PIC，并驱动 100 Hz PIT 定时器与 CMOS RTC 实时时钟。

---

## 2. 架构原理：段表、中断栈切换与硬件定时器

1. **为什么 GDT 需要精确排列 7 项？**
   - x86_64 的 `SYSRETQ` 指令会依据 `IA32_STAR[63:48]` 自动推算用户态数据段（`base + 8`）与代码段（`base + 16`）选择子。
   - 因此 [kernel/src/arch/gdt.rs](../../kernel/src/arch/gdt.rs) 将 `USER_DS`（`0x18 | 3 = 0x1B`）排在 `USER_CS`（`0x20 | 3 = 0x23`）之前，严禁调换顺序。
2. **TSS 与 IST1 双重错误保护**：
   - 当用户态 CPL=3 发生硬件中断时，CPU 自动从 `tss.rsp[0]` 加载 16 KiB `TSS_RSP0_STACK` 栈顶；
   - 当发生 `#DF`（Double Fault，向量 8）时，CPU 切换到 `tss.ist[0]` 指向的独立 16 KiB `DOUBLE_FAULT_STACK`，防止栈溢出导致三重错误重启。

---

## 3. 核心源码导读

### 3.1 GDT 与 TSS 初始化（`kernel/src/arch/gdt.rs`）

[kernel/src/arch/gdt.rs](../../kernel/src/arch/gdt.rs) 定义了 7 项 64 位段描述符与 `Tss` 结构：

| 偏移 | 选择子常量 | 描述符值 | 用途 |
| :--- | :--- | :--- | :--- |
| `0x00` | Null | `0x0000_0000_0000_0000` | 空描述符 |
| `0x08` | `KERNEL_CS` | `0x00AF_9A00_0000_FFFF` | 内核 64 位代码段 |
| `0x10` | `KERNEL_DS` | `0x00CF_9200_0000_FFFF` | 内核数据段 |
| `0x18` | `USER_DS (0x1B)` | `0x00CF_F200_0000_FFFF` | 用户数据段（RPL=3） |
| `0x20` | `USER_CS (0x23)` | `0x00AF_FA00_0000_FFFF` | 用户 64 位代码段（RPL=3） |
| `0x28..0x30` | TSS | 16 字节系统描述符 | 指向 `TSS`（`ltr 0x28` 加载） |

```rust
let tss = &mut *TSS.0.get();
tss.rsp[0] = (TSS_RSP0_STACK.0.get() as u64) + STACK_SIZE as u64;
tss.ist[0] = (DOUBLE_FAULT_STACK.0.get() as u64) + STACK_SIZE as u64;
```

### 3.2 256 项 IDT 与用户态异常隔离（`kernel/src/arch/idt.rs`）

因为 Rust Stable 禁止 `extern "x86-interrupt"`，[kernel/src/arch/idt.rs](../../kernel/src/arch/idt.rs) 通过 `core::arch::global_asm!` 为 256 个中断向量生成统一汇编桩：
- 对无硬件错误码的异常压入伪错误码 `0`，保存 15 个通用寄存器并调用 `isr_dispatch`；
- 对异常 `0..=31` 检测 `(frame.cs & 3) == 3`：若异常源自 CPL=3 用户态，则打印 `[wmos] user fault vec=<v> err=<e> rip=<r>` 并调用 `syscall::abort_user_from_fault(-1)` 隔离终止用户进程，内核自身不受影响；
- 对内核态异常则输出 `[wmos] EXCEPTION vec=<v> err=<e> rip=<r> rsp=<s>` 后安全停机；
- 硬件中断分发：`IRQ0`（向量 `0x20`）递增 PIT 滴答；`IRQ1`（`0x21`）与 `IRQ12`（`0x2C`）分别喂入 PS/2 键盘和鼠标队列。

### 3.3 PIC、PIT、CMOS RTC 与 ACPI 电源（`pic.rs`、`pit.rs`、`rtc.rs`、`cpu.rs`）

- **[kernel/src/arch/pic.rs](../../kernel/src/arch/pic.rs)**：将主从 8259 PIC 重映射到 `0x20` 与 `0x28`（避免与 CPU 异常 `0..=31` 冲突），初始化掩码 `0xF8`/`0xEF` 开启定时器、键盘、级联与鼠标中断，中断结束调用 `send_eoi`。
- **[kernel/src/arch/pit.rs](../../kernel/src/arch/pit.rs)**：配置 8254 通道 0 分频系数为 `11931`，实现 `100 Hz`（每 tick 10 ms）全局心跳与 `uptime_secs()` 计算。
- **[kernel/src/arch/rtc.rs](../../kernel/src/arch/rtc.rs)**：通过 `0x70`/`0x71` 端口双读一致性校验获取 `RtcDateTime`，自动完成 BCD 到二进制及 12/24 小时制转换。
- **[kernel/src/arch/cpu.rs](../../kernel/src/arch/cpu.rs)**：提供 `sti_and_hlt()`、`reboot()`（PS/2 `0xFE` 复位）与 `shutdown()`（向 `0x604`、`0xB004`、`0x4004` 写入 ACPI 关机指令）。

---

## 4. 动手实验（时钟、异常与电源管理）

启动 WMOS 后在终端依次执行：

```text
wmos> date
wmos> uptime
wmos> info
wmos> reboot
```

观察桌面状态栏右下角 `CMOS RTC` 时钟每秒跳动，验证 `uptime` 随 100 Hz PIT 持续增长，并在 `dist/qemu-uefi.log` 中核对 `[wmos] gdt+tss ok`、`[wmos] idt+pic ok` 与 `[wmos] rtc ok YYYY-MM-DD HH:MM:SS`。

---

## 5. 自测思考题

1. 为什么 x86_64 `GDT` 中 `USER_DS`（`0x18`）必须放在 `USER_CS`（`0x20`）之前？
2. 如果没有为 Double Fault（向量 8）配置独立的 `IST1` 栈，当内核栈溢出时会发生什么现象？
3. 在 `isr_dispatch` 中如何区分一次缺页异常（`#PF`，向量 14）是发生在内核态还是 CPL=3 用户态？
