# WMOS v87.0.0 GNU GCC 开发者指南 / Real GNU GCC Developer Guide

本文档说明如何在 WMOS v87.0.0 内直接使用完整的 **原生 GNU GCC 13.3.0 + GNU Binutils 2.44**（挂载于 `/opt/gcc`），以及如何在宿主机通过 `tools/wmos_gnu_gcc_toolchain.py` 和 `tools/wmos_sdk.py` 交叉编译符合 WMOS Ring-3 基线 ISA 的 ELF64 应用。

This guide covers native on-device GNU GCC 13.3.0 + GNU Binutils 2.44 compilation under `/opt/gcc`, host cross-compilation with `tools/wmos_gnu_gcc_toolchain.py` and `tools/wmos_sdk.py`, and the WMOS v87.0.0 Linux ABI kernel mechanisms that power the real multi-process GCC pipeline.

---

## 1. 机内原生 GNU GCC 13.3.0 + GNU Binutils 2.44 (`/opt/gcc`)

WMOS 将独立的原生 GNU 工具链镜像打包为 `dist/wmos-gnu-gcc.img`，挂载到系统根目录的 `/opt/gcc`。未挂载该镜像时，WMOS 保留内置 TinyCC（`/disk/bin/tcc.elf`）提供即开即用的 C99 编译能力；挂载 `dist/wmos-gnu-gcc.img` 后，`gcc`、`as`、`ld`、`ar`、`strip`、`objdump` 与 `make CC=gcc` 直接调度 `/opt/gcc` 内的真实 GNU GCC 13.3.0 与 GNU Binutils 2.44。

### 1.1 在 QEMU 中挂载 `dist/wmos-gnu-gcc.img`

启动 WMOS UEFI 镜像 `dist/wmos.img` 时，通过 VirtIO-Blk 附加第二块磁盘 `dist/wmos-gnu-gcc.img`（需提供至少 `512M` 内存以满足 `cc1` `-O2` 优化器与静态链接器内存需求）：

```bash
qemu-system-x86_64 \
	-M q35 \
	-m 1024M \
	-smp 4 \
	-drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
	-drive id=sysdisk,file=dist/wmos.img,format=raw,if=none \
	-device ahci,id=ahci \
	-device ide-hd,drive=sysdisk,bus=ahci.0 \
	-drive id=gccdisk,file=dist/wmos-gnu-gcc.img,format=raw,if=none \
	-device virtio-blk-pci,drive=gccdisk \
	-serial stdio
```

> 在 Windows 宿主机运行 QEMU 时，将 `/usr/share/OVMF/OVMF_CODE_4M.fd` 替换为本地 OVMF 固件路径。

### 1.2 在 VMware Workstation / VMware Fusion 中挂载 `dist/wmos-gnu-gcc.img`

1. 使用 `qemu-img` 将原始磁盘镜像转换为 VMDK：

```bash
qemu-img convert -f raw -O vmdk dist/wmos-gnu-gcc.img dist/wmos-gnu-gcc.vmdk
```

2. 打开 WMOS 虚拟机设置，将内存调整为 `1024 MB` 或更高。
3. 选择 **添加硬件 -> 硬盘 -> SATA 或 NVMe -> 使用现有虚拟磁盘**，指向 `dist/wmos-gnu-gcc.vmdk`。
4. 启动 WMOS，内核自动探测该磁盘并挂载工具链卷至 `/opt/gcc`。

### 1.3 WMOS 终端工具链命令参考

开机后打开 WMOS Terminal（或通过串口控制台），执行以下命令：

#### 检查工具链状态 (`gcc --toolchain-status`)

```sh
gcc --toolchain-status
```

该命令输出当前激活的编译器后端（`/opt/gcc/bin/gcc` GNU GCC 13.3.0 或回退的 `/disk/bin/tcc.elf` TinyCC）、GNU Binutils 2.44 路径及 sysroot（`crt1.o`、`crti.o`、`libwmos.a`、`libc.a`、`libgcc.a`、`crtn.o`）就绪状态。

#### 编译并链接可执行文件 (`gcc -O2 -Wall -std=gnu11`)

```sh
gcc -O2 -Wall -std=gnu11 hello.c -o hello.elf
./hello.elf
```

#### 分阶段编译：生成汇编 (`gcc -S`)、目标文件 (`gcc -c`)、汇编器 (`as`) 与链接器 (`ld`)

```sh
# 1. C 源码 -> x86_64 汇编文本
gcc -S -O2 -std=gnu11 hello.c -o hello.s

# 2. 直接编译为可重定位目标文件
gcc -c -O2 -Wall -std=gnu11 hello.c -o hello.o

# 3. 使用 GNU Binutils 2.44 汇编器手动汇编
as hello.s -o hello_as.o

# 4. 使用 GNU Binutils 2.44 链接器按标准 WMOS 顺序静态链接
ld -static -nostdlib --build-id=none \
	/opt/gcc/sysroot/lib/crt1.o \
	/opt/gcc/sysroot/lib/crti.o \
	hello_as.o \
	--start-group \
	/opt/gcc/sysroot/lib/libwmos.a \
	/opt/gcc/sysroot/lib/libc.a \
	/opt/gcc/sysroot/lib/libgcc.a \
	--end-group \
	/opt/gcc/sysroot/lib/crtn.o \
	-o hello_ld.elf
```

#### 静态库打包 (`ar`)、裁剪符号 (`strip`) 与反汇编检查 (`objdump`)

```sh
# 创建静态库
gcc -c -O2 math_helper.c -o math_helper.o
ar rcs libmath_helper.a math_helper.o

# 链接静态库并裁剪调试符号
gcc -O2 main.c libmath_helper.a -o app.elf
strip --strip-unneeded app.elf

# 反汇编并核查机器指令
objdump -d --no-show-raw-insn app.elf
```

#### 多文件工程构建 (`make CC=gcc`)

```sh
make CC=gcc
make clean
```

在项目目录存在 `Makefile` 时，传入 `CC=gcc` 可强制工程使用 `/opt/gcc` 中的原生 GNU GCC 13.3.0 与 GNU Binutils 2.44 执行多文件增量编译。

---

## 2. 宿主机交叉编译 (`tools/wmos_gnu_gcc_toolchain.py` 与 `tools/wmos_sdk.py`)

宿主机开发无需等待虚拟机内部编译，可使用纯 Python 3 标准库脚本（零第三方依赖）完成交叉编译、ELF64 校验和 `.wapp` 签名打包。

### 2.1 `tools/wmos_gnu_gcc_toolchain.py` 用法

支持目标三元组：`x86_64-wmos-musl`（`EM_X86_64 = 62`）和 `aarch64-wmos-musl`（`EM_AARCH64 = 183`）。

#### 1. 探测宿主机与仓库本地 GNU GCC 工具链 (`detect`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py detect
python3 tools/wmos_gnu_gcc_toolchain.py detect --json
```

探测顺序优先检查仓库本地工具链（`gnu-gcc-v1/cross/bin/x86_64-linux-musl-gcc`、`gnu-gcc-v1/native/bin/gcc`、`musl-v1/out/bin/musl-gcc`），随后探测 `PATH` 上的 `x86_64-wmos-gcc`、`x86_64-linux-musl-gcc`、`musl-gcc`、`x86_64-linux-gnu-gcc`、`gcc` 及 `aarch64-linux-gnu-gcc`，并自动区分目标格式（`elf64` / `pe-coff` / `mach-o`）。

#### 2. 生成官方 GNU GCC `specs` 文件 (`specs`)

```bash
# x86_64-wmos-musl
python3 tools/wmos_gnu_gcc_toolchain.py specs \
	--arch x86_64 \
	--sysroot ./musl-v1/out \
	--out dist/wmos-x86_64.specs

# aarch64-wmos-musl
python3 tools/wmos_gnu_gcc_toolchain.py specs \
	--arch aarch64 \
	--sysroot /opt/gcc/sysroot-aarch64 \
	--out dist/wmos-aarch64.specs
```

生成的 `wmos.specs` 固定写入以下约束：

- **x86-64-v1 基线指令集**（避免 QEMU `qemu64` 与旧 CPU 触发 `#UD`）：
  `-march=x86-64 -mtune=generic -msse2 -mfpmath=sse -mno-sse3 -mno-ssse3 -mno-sse4.1 -mno-sse4.2 -mno-avx -mno-avx2 -mno-bmi -mno-bmi2 -mno-fma -mno-popcnt -mno-lzcnt -mno-movbe -fcf-protection=none`
- **Ring-3 静态非 PIE 布局**：`-static -no-pie -fno-pie`
- **标准链接顺序**：`crt1.o` -> `crti.o` -> 用户目标文件 -> `--start-group libwmos.a libc.a libgcc.a --end-group` -> `crtn.o`

#### 3. 导出独立交叉编译包装脚本 (`emit-wrapper`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py emit-wrapper --arch x86_64 --out dist/toolchain/bin
python3 tools/wmos_gnu_gcc_toolchain.py emit-wrapper --arch aarch64 --out dist/toolchain/bin
```

该命令生成纯 LF 行尾的 POSIX 包装脚本 `x86_64-wmos-gcc`、`aarch64-wmos-gcc` 及配套 `wmos.specs`，可直接加入 `PATH` 或用于第三方 C/C++ 项目的 `CC=x86_64-wmos-gcc ./configure && make`。

#### 4. 一键交叉编译并校验 ELF64 与基线 ISA (`compile`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py compile \
	--arch x86_64 \
	--opt O2 \
	--std gnu11 \
	--check-isa \
	src/main.c src/util.c \
	-o dist/myapp.elf
```

如需传入额外编译或链接参数，可重复使用 `--extra-flag`（例如 `--extra-flag -Wall --extra-flag -Iinclude`）。当宿主机 `gcc` 目标为 Windows PE/COFF 或 macOS Mach-O 时，该命令会明确报错并拒绝产出无效 `.elf` 文件。

#### 5. 独立 ELF64 与 x86-64-v1 校验器 (`verify-elf`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py verify-elf dist/myapp.elf --arch x86_64 --check-isa
```

纯 Python 校验项包括：
- ELF64 魔数（`\x7fELF`）、64 位小端序、`ET_EXEC` / `ET_DYN`、目标架构（`EM_X86_64 = 62` 或 `EM_AARCH64 = 183`）
- Program Header 与 `PT_LOAD` 边界完整性检查（拒绝截断文件）
- `PT_LOAD` W^X 权限卫生检查（拒绝同时具备 `PF_W` 与 `PF_X` 的段）
- `PT_INTERP` 识别（静态链接或 musl 动态加载器 `/lib/ld-musl-x86_64.so.1` / `/lib/ld-musl-aarch64.so.1`）
- 启用 `--check-isa` 时调用 `objdump -d --no-show-raw-insn` 扫描全部指令，确保零 AVX、AVX2、SSE3/SSSE3/SSE4、BMI/BMI2、FMA、POPCNT、LZCNT 或 MOVBE 指令（显式放行保护模式指令 `verr` / `verw`）

#### 6. 运行工具链自检 (`--self-test`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py --self-test
```

成功时输出 `WMOS_GNU_GCC_TOOLCHAIN_SELFTEST_PASS` 并返回退出码 `0`。

---

### 2.2 使用 `tools/wmos_sdk.py` 编译并打包 `.wapp` 应用

WMOS SDK v87.0.0 在 `build` 子命令中新增 `--compiler auto|gcc|tcc` 参数：

| 参数值 | 编译策略 |
| :--- | :--- |
| `--compiler auto`（默认） | 优先检测本地/宿主 musl GNU GCC（`x86_64-linux-musl-gcc`、`musl-gcc`、`x86_64-wmos-gcc`）与其他 ELF64 GNU GCC，附带 x86-64-v1 基线参数编译；若未找到则尝试 `tcc`；非 Linux 宿主机自动执行 C99 语法校验并生成合规 ELF64 占位产物以便完成 `.wapp` 签名流程 |
| `--compiler gcc` | 指定使用 ELF64 GNU GCC + x86-64-v1 基线参数编译（无交叉 GCC 时自动执行语法检查并回退） |
| `--compiler tcc` | 指定使用 TinyCC 编译（无 ELF64 `tcc` 时自动执行语法检查并回退） |

完整工作流示例：

```bash
# 查看 SDK v87.0.0 与 GNU GCC 工具链状态
python3 tools/wmos_sdk.py info

# 1. 初始化应用工程
python3 tools/wmos_sdk.py init demo_app --runtime elf --out build/demo_app

# 2. 使用 GNU GCC 后端构建 ELF64
python3 tools/wmos_sdk.py build build/demo_app --compiler gcc

# 3. 打包并使用 RFC 8032 Ed25519 签名生成 .wapp
python3 tools/wmos_sdk.py pack build/demo_app --out dist/demo_app.wapp

# 4. 校验 .wapp 签名与 ELF64 载荷
python3 tools/wmos_sdk.py verify dist/demo_app.wapp

# 5. 运行 SDK 全套自检
python3 tools/wmos_sdk.py --self-test
```

---

## 3. 支撑真实 GNU GCC 运行的 WMOS 内核 Linux ABI 机制

真实 GNU GCC 并非单体二进制，而是由驱动进程 `gcc` 动态调度 `cc1`（预处理与优化编译器）、`as`（汇编器）、`collect2` 与 `ld`（链接器）组成的多进程流水线。WMOS v87.0.0 在 `kernel/src/arch/syscall.rs` 与 `kernel/src/user/elf.rs` 等内核子系统中提供以下关键 Linux x86_64 ABI 支持：

| 内核能力 | 对应系统调用 / 机制 | 对 GNU GCC 流水线的必要性 |
| :--- | :--- | :--- |
| **进程派生与程序替换** | `vfork`、`posix_spawn`、`execve`、`wait4` | `gcc` 主驱动通过 `vfork`/`posix_spawn` + `execve` 依次拉起 `cc1`、`as`、`collect2`、`ld`，并经 `wait4` 回收子进程退出码，同时不破坏父进程地址空间与参数缓冲。 |
| **共享管道与 `O_CLOEXEC`** | `pipe`、`pipe2`、`dup`、`dup2`、`fcntl(F_SETFD, FD_CLOEXEC)`，内核以 `Arc` 共享管道缓冲 | 支撑 `gcc -pipe` 将 `cc1` 汇编输出直接流式喂给 `as`，并捕获子进程诊断信息；`O_CLOEXEC` 确保 `execve` 后及时关闭多余写端，避免读端永久阻塞等待 EOF。 |
| **确定性唯一 `st_ino`** | `stat`、`fstat`、`newfstatat`、`statx` 基于规范化路径计算 64 位 FNV-1a 哈希作为 `st_ino` | `cc1` 依赖 `(st_dev, st_ino)` 实现 `#pragma once` 与头文件去重，`ld` 依赖其判断重复输入文件；若 `st_ino` 碰撞为常量，GCC 会误判不同头文件为同一文件而跳过包含。 |
| **自定位路径 `/proc/self/exe`** | `readlink`、`readlinkat` 解析 `/proc/self/exe` 返回当前执行镜像绝对路径 | 可重定位 GNU GCC 通过读取 `/proc/self/exe`（如 `/opt/gcc/bin/gcc`）推导相对前缀 `../libexec/gcc/.../13.3.0/cc1` 与 `../sysroot/include`，无需硬编码宿主构建目录。 |
| **进程级工作目录** | `chdir`、`getcwd` | 支撑相对路径 `#include "foo.h"`、相对输出路径 `-o build/a.o` 以及 `make -C subdir` 递归目录构建。 |
| **2 MiB Ring-3 用户栈** | 扩展 `USER_STACK_PAGES` 至 `2 MiB` 独立栈映射 | `cc1` 在 `-O2` 优化阶段执行深层递归下降语法分析、GIMPLE SSA 与 RTL 遍，需要远超 512 KiB 的稳定调用栈空间。 |
| **256 MiB 动态 `mmap`/`brk` 堆空间** | 动态按需分配匿名页与扩展 `brk` 区间至 `256 MiB` | `cc1` 语法树/优化内存池及 GNU `ld` 符号表与节合并缓冲在静态链接 libc/libgcc 时需数十至上百 MiB 虚拟与物理内存。 |

---

## 4. 常见问题排查 / Troubleshooting

1. **宿主运行 `compile` 提示 `not ELF64`（例如 Windows MinGW `gcc`）**：
   Windows 自带 MinGW64 `gcc` 的目标三元组为 `x86_64-w64-mingw32`（输出 PE/COFF `.exe`），不能直接链接 WMOS ELF64。请在 WSL / Linux 宿主机安装 `x86_64-linux-musl-gcc` 或 `musl-gcc`，或在 WMOS 机内挂载 `dist/wmos-gnu-gcc.img` 后使用 `/opt/gcc/bin/gcc` 编译。
2. **编译产物在 QEMU `qemu64` 中触发 `#UD` 非法指令异常**：
   说明产物中混入了 SSE4/AVX/AVX2/BMI 指令。请使用 `tools/wmos_gnu_gcc_toolchain.py verify-elf <file.elf> --arch x86_64 --check-isa` 定位违规指令，并确保编译时显式传入 `wmos.specs` 或完整的 x86-64-v1 基线编译选项。
3. **机内 `gcc` 仍回退到 TinyCC**：
   运行 `gcc --toolchain-status` 检查 `/opt/gcc` 是否已挂载，确认 QEMU/VMware 启动参数已正确附加 `dist/wmos-gnu-gcc.img` 且虚拟机内存不低于 `512M`（推荐 `1024M`）。
