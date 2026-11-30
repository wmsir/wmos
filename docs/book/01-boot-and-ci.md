# 第 1 章：Limine 高半核引导、COM1 串口与自动化 CI

## 1. 学习目标

本章带你打通操作系统的“第 0 公里”：让 x86_64 CPU 在上电后通过 **Limine v10** 引导协议跳转到 Rust `kmain`，建立高半核虚拟地址空间映射，点亮 `COM1 (0x3F8)` 串口诊断日志，并理解 WMOS 的双模式 QEMU 自动化验证体系。

---

## 2. 架构原理：高半核与零浮点约束

1. **为什么选择高半核（Higher-Half Kernel）？**
   - x86_64 规范虚拟地址分为低半部（用户态 `0x0000_0000_0000_0000 .. 0x0000_7FFF_FFFF_FFFF`）与高半部。
   - [kernel/linker-x86_64.ld](../../kernel/linker-x86_64.ld) 将内核链接起始虚拟地址固定为 `0xffffffff80000000`，配合 [kernel/.cargo/config.toml](../../kernel/.cargo/config.toml) 中的 `relocation-model=static` 与 `code-model=kernel`，把内核镜像稳固放置在最高 2 GiB 地址窗口内，为后续第 8 章 Ring-3 用户态让出全部低半部空间。
2. **纯整数 `#![no_std]` 工程规范**：
   - WMOS 内核禁止使用 `f32`/`f64` 浮点类型与 nightly 特性（如 `extern "x86-interrupt"`），不依赖宿主机 `std` 标准库，`panic = "abort"`。
   - 锁定工具链为 `stable` + `x86_64-unknown-none`（见 [rust-toolchain.toml](../../rust-toolchain.toml)）。

---

## 3. 核心源码导读

### 3.1 引导配置与高半核链接脚本

- **[boot/limine.conf](../../boot/limine.conf)**：设置 `timeout: 1`，声明 `protocol: limine` 并加载 `boot():/boot/wmos-kernel`。
- **[kernel/linker-x86_64.ld](../../kernel/linker-x86_64.ld)**：
  - `ENTRY(kmain)` 指定内核入口符号；
  - 3 个 `PT_LOAD` 程序头（`text`、`rodata`、`data`）页对齐隔离权限；
  - 在 `.data` 段中显式保留请求标记，防止链接器 `--gc-sections` 误删 Limine 请求结构体：
    ```ld
    . = 0xffffffff80000000;
    .data : {
        KEEP(*(.requests_start_marker))
        KEEP(*(.requests))
        KEEP(*(.requests_end_marker))
        *(.data .data.*)
    } :data
    ```

### 3.2 内核入口 `kmain` 与 Limine 请求（`kernel/src/main.rs`）

在 [kernel/src/main.rs](../../kernel/src/main.rs) 中，内核声明了 4 项 Limine 请求：
- `BASE_REVISION: BaseRevision`：协议版本协商；
- `FRAMEBUFFER_REQUEST: FramebufferRequest`：获取线性帧缓冲基址、宽高、位深与行距 `pitch`；
- `MEMORY_MAP_REQUEST: MemoryMapRequest`：获取物理内存布局；
- `HHDM_REQUEST: HhdmRequest`：获取高半核物理内存直映偏移量（默认 `0xffff_8000_0000_0000`）。

进入 `kmain()` 后严格按以下顺序初始化早期硬件并汇总引导摘要：

```rust
#[no_mangle]
pub extern "C" fn kmain() -> ! {
    arch::cpu::cli();
    arch::serial::init();
    serial_println!("[wmos] boot ok");

    arch::serial::com2_init();
    serial_println!("[wmos] com2 mcu uart ok");

    assert!(BASE_REVISION.is_supported(), "Unsupported Limine base revision");
    let summary = BootSummary::from_limine(
        BASE_REVISION.loaded_revision().unwrap_or(0),
        hhdm_response.offset(),
        memmap_response,
        &fb,
    );
```

引导信息摘要封装于 [kernel/src/boot_info.rs](../../kernel/src/boot_info.rs) 的 `BootSummary` 与 `FramebufferInfo` 中，供桌面、Terminal 与 Kiosk 模块共享。

### 3.3 COM1 串口驱动（`kernel/src/arch/serial.rs`）

[kernel/src/arch/serial.rs](../../kernel/src/arch/serial.rs) 将 `COM1 = 0x3F8` 配置为 `115200` 波特率（除数 `0x0001`）、`8N1` 数据格式及 `0xC7`（14 字节 FIFO），先开启环回模式（`MCR = 0x1E`）写入 `0xAE` 自检，再恢复 `MCR = 0x0F`。同时通过 `SerialWriter` 实现 `core::fmt::Write` 并导出 `serial_print!` / `serial_println!` 宏，在写入 `'\n'` 时自动补齐 `'\r'` 以兼容各类串口监视器。

### 3.4 自动化镜像打包与 QEMU 双模式 CI

- **[scripts/build-images.sh](../../scripts/build-images.sh)**：编译 `user/hello.S` 为 `dist/hello.elf`，生成 Hybrid BIOS+UEFI `wmos.iso`、64 MiB GPT `wmos.img` 以及 `wmos.qcow2`、`wmos.vmdk`、`wmos.vhd` 与 `SHA256SUMS.txt`；
- **[scripts/verify-qemu.sh](../../scripts/verify-qemu.sh)** 与 **[.github/workflows/build.yml](../../.github/workflows/build.yml)**：在无头 QEMU BIOS 与 UEFI (OVMF) 下校验全部串口标记且无 `PANIC` / `EXCEPTION`。

---

## 4. 动手实验（编译与 QEMU 启动）

在仓库根目录运行以下命令，验证本地编译与 QEMU 启动日志：

```bash
# 1. 在 kernel/ 目录编译高半核 ELF64
(cd kernel && cargo build --release)

# 2. 打包多格式镜像（Linux / WSL2）
./scripts/build-images.sh

# 3. 运行 BIOS + UEFI 自动验证脚本
./scripts/verify-qemu.sh
```

进入 `WMOS Terminal` 后运行以下基础核验命令：

```text
wmos> help
wmos> info
wmos> about
```

在宿主机串口日志 `dist/qemu-uefi.log` 中应能观察到 `[wmos] boot ok`、`[wmos] limine rev=`、`[wmos] fb=` 与 `[wmos] ready`。

---

## 5. 自测思考题

1. 为什么在编译 WMOS 时必须进入 `kernel/` 目录执行 `cargo build --release`，而不能只在仓库根目录使用 `--manifest-path kernel/Cargo.toml`？
2. 如果 `kernel/linker-x86_64.ld` 中去掉了 `KEEP(*(.requests))`，Limine 引导阶段会出现什么问题？
3. 为什么 `kmain` 的前三条语句就要初始化 `COM1 (0x3F8)` 而不是等到图形桌面就绪之后？
