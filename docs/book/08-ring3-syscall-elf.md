# 第 8 章：SYSCALL/SYSRET ABI、独立页表与 ELF64 加载器

## 1. 学习目标

本章让 WMOS 真正具备现代操作系统的内核-用户态隔离边界：配置 x86_64 快速系统调用 MSR 寄存器、为每个外部程序构建独立低半部 `UserAddressSpace`、解析并加载静态 `ET_EXEC` ELF64 二进制，并实现 CPL=3 异常捕获与安全回收。

---

## 2. 架构原理：从 Ring 0 跨越到 Ring 3 再安全返回

```text
Kernel (CPL=0) --[enter_user_trampoline: 切 CR3 + iretq]--> User ELF64 (CPL=3, 0x400000)
                                                               |
Kernel (CPL=0) <--[syscall / sysretq, IA32_LSTAR]--------------+
      |
      +--> SYS_WRITE (1) / SYS_GETPID (20) / SYS_UPTIME (96) / SYS_EXIT (60)
      +--> 若发生 CPL=3 异常 -> idt.rs 捕获并调用 abort_user_from_fault(-1)
```

---

## 3. 核心源码导读

### 3.1 `SYSCALL`/`SYSRET` MSR 与蹦床（`kernel/src/arch/syscall.rs`）

[kernel/src/arch/syscall.rs](../../kernel/src/arch/syscall.rs) 完成以下核心工作：
- `init()` 编程 4 个核心 MSR：
  - `IA32_EFER (0xC000_0080)`：置位 `SCE`（bit 0）启用 `syscall`/`sysret` 指令；
  - `IA32_STAR (0xC000_0081)`：高 32 位填入 `(0x0010 << 48) | (0x0008 << 32)` 匹配 7 项 GDT 选择子布局；
  - `IA32_LSTAR (0xC000_0082)`：指向 `global_asm!` 入口 `syscall_entry`；
  - `IA32_FMASK (0xC000_0084)`：设为 `0x200`（进入内核时自动屏蔽 `IF` 中断标志）。
- `syscall_entry` 先把用户态 `rsp` 存至 `USER_RSP_SCRATCH` 并切换至 16 KiB `SYSCALL_STACK_TOP`，重排 System V 参数 `(rax, rdi, rsi, rdx)` 后调用 `syscall_dispatch`；
- `SYS_WRITE (1)` 会调用 `verify_user_readable` 严格校验指针 `< USER_ADDR_LIMIT (0x0000_7FFF_FFFF_0000)`、长度 `<= 4096` 且页表已映射，防止恶意用户程序传入内核高半部地址越权读取内核内存。

### 3.2 ELF64 加载与用户态示例（`kernel/src/user/elf.rs`、`user/hello.S`）

- **[kernel/src/user/elf.rs](../../kernel/src/user/elf.rs)**：`run_elf(bytes)` 校验 `ELF64 LSB`、`e_type == 2` (`ET_EXEC`)、`e_machine == 62` (`EM_X86_64`) 与入口 `< USER_ADDR_CEIL (0x0000_7000_0000_0000)`；按 `PT_LOAD` 段页对齐分配帧并拷贝字节，同时映射 `USER_STACK_PAGES = 4` 页（`16 KiB`）用户栈至 `0x0000_7FFF_F000_0000..0x0000_7FFF_F000_4000`（初始栈顶 `USER_RSP_INIT = 0x0000_7FFF_F000_3FF0`）。
- **[user/hello.S](../../user/hello.S)**：用 freestanding x86_64 AT&T 汇编依次发起系统调用：

```asm
    # SYS_WRITE(1, msg1, len1)
    movq $1, %rax
    movq $1, %rdi
    leaq msg1(%rip), %rsi
    movq $(msg1_end - msg1), %rdx
    syscall
    # SYS_EXIT(0)
    movq $60, %rax
    xorq %rdi, %rdi
    syscall
```

该汇编程序在打包阶段被静态链接至 `0x400000` 并预装为 `/disk/bin/hello.elf`。

---

## 4. 动手实验（执行 Ring-3 ELF64 程序）

在 `WMOS Terminal` 中直接运行磁盘上的用户态二进制：

```text
wmos> ls /disk
wmos> exec /disk/bin/hello.elf
```

在桌面终端与宿主机 `COM1` 串口中均应输出：

```text
[wmos] user: Hello from WMOS Ring-3 ELF64 userland!
[wmos] user: Syscall ABI verified (CPL=3 -> Ring 0 -> CPL=3).
[wmos] user elf exit=0
```

---

## 5. 自测思考题

1. 为什么进入 `syscall_entry` 时硬件不会自动切换 `rsp`（不像中断会查 `TSS.rsp0`），必须由汇编第一行手动保存并切换至 `SYSCALL_STACK_TOP`？
2. `verify_user_readable` 如果不检查 `ptr < USER_ADDR_LIMIT`，用户程序传递 `0xffffffff80000000` 给 `SYS_WRITE` 会造成什么安全漏洞？
3. 当 `hello.elf` 执行 `SYS_EXIT(0)` 返回 `run_elf` 后，`UserAddressSpace` 是如何确保所有分配的物理页帧不泄漏的？
