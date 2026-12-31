# WMOS v88.0.0 GNU GCC / G++ 开发者指南 / Real GNU GCC & G++ Developer Guide

本文档说明如何在 WMOS v88.0.0 内直接使用完整的 **原生 GNU GCC / G++ 13.3.0（C11 / C++17 / C++20 + `libstdc++` + 异常/RTTI）+ GNU Binutils 2.44**（挂载于 `/opt/gcc`），如何通过多端口 SATA AHCI、NVMe 或 VirtIO-Blk 自动挂载工具链卷，以及如何在宿主机通过 `tools/wmos_gnu_gcc_toolchain.py` 和 `tools/wmos_sdk.py` 交叉编译符合 WMOS Ring-3 基线 ISA 的 C/C++20 ELF64 应用。

This guide covers native on-device GNU GCC / G++ 13.3.0 (C11, C++17, C++20, `libstdc++`, exceptions, and RTTI) and GNU Binutils 2.44 under `/opt/gcc`, multi-port SATA AHCI (`ahci1`..`ahci3`), NVMe, and VirtIO-Blk automatic discovery, host C/C++20 cross-compilation with `tools/wmos_gnu_gcc_toolchain.py` and `tools/wmos_sdk.py` v88.0.0, and the v88.0.0 FAT32 `O(log N)` header index and 4-slot hot driver cache.

---

## 1. 机内原生 GNU GCC / G++ 13.3.0 + GNU Binutils 2.44 (`/opt/gcc`)

WMOS 将独立的原生 GNU C/C++ 工具链镜像打包为 `dist/wmos-gnu-gcc.img`（GPT + FAT32，卷标 `WMOSGCC`），启动时自动挂载到系统根目录的 `/opt/gcc`。未挂载该镜像时，WMOS 保留内置 TinyCC（`/disk/bin/tcc.elf`）提供 C99 编译能力；挂载 `dist/wmos-gnu-gcc.img` 后，`gcc`、`g++`、`as`、`ld`、`ar`、`strip`、`objdump` 与 `make` 直接调度 `/opt/gcc` 内的真实 GNU GCC/G++ 13.3.0（含 `cc1`、`cc1plus` 与 `libstdc++.a`）以及 GNU Binutils 2.44。

### 1.1 多端口 SATA AHCI (`ahci1`..`ahci3`) + NVMe + VirtIO-Blk 自动发现 `/opt/gcc`

WMOS v88.0.0 在启动阶段统一扫描全部已接入的块存储通道，自动识别携带 `WMOSGCC` 卷标或 `/opt/gcc/bin/gcc` 的工具链磁盘并挂载至 `/opt/gcc`，无需手工执行挂载命令：

| 存储通道 | 设备槽位 | 典型场景 |
| :--- | :--- | :--- |
| **多端口 SATA AHCI** | `ahci`（系统盘）+ **`ahci1`..`ahci3`**（副盘） | **VMware Workstation / Fusion 第二块 SATA 硬盘**、QEMU Q35 AHCI 多盘、实体机多块 SATA SSD/HDD |
| **PCIe NVMe 1.4** | `nvme` 命名空间 | 现代工作站 NVMe 副盘、VMware NVMe 虚拟硬盘 |
| **VirtIO-Blk 1.0** | `virtio-blk` | QEMU / KVM 高速半虚拟化数据盘 |

#### 在 QEMU 中通过多端口 SATA AHCI (`ahci1`) 或 VirtIO-Blk 挂载 `dist/wmos-gnu-gcc.img`

启动 WMOS UEFI 镜像 `dist/wmos.img` 时，至少分配 `512M` 内存（推荐 `1024M`，满足 `cc1plus` `-O2` 优化与 `libstdc++.a` 静态链接内存需求）。可使用 VirtIO-Blk 附加第二块磁盘：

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

也可以将 `dist/wmos-gnu-gcc.img` 直接挂在同一 AHCI 控制器的第二端口（`ahci.1` -> 内核 `ahci1`），与 VMware SATA 双盘拓扑一致：

```bash
qemu-system-x86_64 \
	-M q35 \
	-m 1024M \
	-smp 4 \
	-drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
	-drive id=sysdisk,file=dist/wmos.img,format=raw,if=none \
	-drive id=gccdisk,file=dist/wmos-gnu-gcc.img,format=raw,if=none \
	-device ahci,id=ahci \
	-device ide-hd,drive=sysdisk,bus=ahci.0 \
	-device ide-hd,drive=gccdisk,bus=ahci.1 \
	-serial stdio
```

> 在 Windows 宿主机运行 QEMU 时，将 `/usr/share/OVMF/OVMF_CODE_4M.fd` 替换为本地 OVMF 固件路径。

#### 在 VMware Workstation / VMware Fusion 中挂载第二块 SATA 硬盘 (`ahci1`)

1. 使用 `qemu-img` 将原始磁盘镜像转换为 VMDK：

```bash
qemu-img convert -f raw -O vmdk dist/wmos-gnu-gcc.img dist/wmos-gnu-gcc.vmdk
```

2. 打开 WMOS 虚拟机设置，将内存调整为 `1024 MB` 或更高。
3. 选择 **添加硬件 -> 硬盘 -> SATA（推荐，挂载为第二块 SATA 硬盘 `ahci1`）或 NVMe -> 使用现有虚拟磁盘**，指向 `dist/wmos-gnu-gcc.vmdk`。
4. 启动 WMOS。内核多端口 AHCI 驱动自动探测 `ahci1`..`ahci3`（以及 NVMe 与 VirtIO-Blk），发现 `WMOSGCC` 卷后自动挂载到 `/opt/gcc`。

---

### 1.2 机内原生 GNU `g++` 13.3.0（C++17 / C++20 + `libstdc++` + 异常/RTTI）

WMOS v88.0.0 在 `/opt/gcc` 中内置完整的 GNU `g++` 13.3.0 驱动、`cc1plus` 前端、C++ 标准库头文件与静态 `libstdc++.a`（含完整 C++ 异常处理 unwind 与 RTTI `dynamic_cast`/`typeid` 运行时）。

#### 1. 检查 `g++` 版本与工具链状态

```sh
g++ --version
gcc --toolchain-status
```

- `g++ --version` 输出 `/opt/gcc/bin/g++` 13.3.0 版本信息。
- `gcc --toolchain-status` 显示当前激活的 `gcc`、`g++`、`cc1`、`cc1plus`、GNU Binutils 2.44（`as`、`ld`、`ar`、`strip`、`objdump`）以及 sysroot 静态库（`crt1.o`、`crti.o`、`libstdc++.a`、`libwmos.a`、`libc.a`、`libgcc.a`、`crtn.o`）就绪状态。

#### 2. 一键编译并运行内置 C++20 示例 (`g++ --run`)

```sh
g++ --run -O2 -Wall -std=c++20 /opt/gcc/examples/cpp20_demo.cpp
```

该命令调用真实 `/opt/gcc/bin/g++` 与 `cc1plus` 按 C++20 标准编译 `/opt/gcc/examples/cpp20_demo.cpp`，静态链接 `libstdc++.a` 后立即在 Ring-3 执行并输出运行结果，验证 STL 容器、模板、C++20 语法、`try`/`catch` 异常与 RTTI。

#### 3. 常规编译 C++17 / C++20 源码为静态 ELF64

```sh
# C++20 编译并运行
g++ -O2 -Wall -std=c++20 /opt/gcc/examples/cpp20_demo.cpp -o /tmp/cpp20_demo.elf
/tmp/cpp20_demo.elf

# C++17 编译自定义源码
g++ -O2 -Wall -std=c++17 app.cpp -o app.elf
./app.elf
```

#### 4. 混合 C11 + C++20 多文件工程构建 (`make -C /opt/gcc/examples/mix_proj`)

```sh
make -C /opt/gcc/examples/mix_proj
```

`/opt/gcc/examples/mix_proj` 演示由 GNU `gcc` 编译 C11 目标文件、GNU `g++` 编译 C++20 目标文件，再统一通过 `g++` 静态链接 `libstdc++.a` 的完整跨语言工程流水线。

---

### 1.3 机内 C 工具链与 GNU Binutils 2.44 命令参考

#### 编译并链接 C11 可执行文件 (`gcc -O2 -Wall -std=gnu11`)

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

#### 多文件工程构建 (`make CC=gcc` / `make CXX=g++`)

```sh
make CC=gcc CXX=g++
make clean
```

在项目目录存在 `Makefile` 时，传入 `CC=gcc` 和 `CXX=g++` 可强制工程使用 `/opt/gcc` 中的原生 GNU GCC/G++ 13.3.0 与 GNU Binutils 2.44 执行多文件增量编译。

---

## 2. 宿主机 C / C++20 交叉编译 (`tools/wmos_gnu_gcc_toolchain.py` 与 `tools/wmos_sdk.py`)

宿主机开发可使用纯 Python 3 标准库脚本（零第三方依赖）完成 C11 与 C++17/C++20 交叉编译、ELF64 校验和 `.wapp` 签名打包。

### 2.1 `tools/wmos_gnu_gcc_toolchain.py` 用法

支持目标三元组：`x86_64-wmos-musl`（`EM_X86_64 = 62`）和 `aarch64-wmos-musl`（`EM_AARCH64 = 183`）。

#### 1. 探测宿主机与仓库本地 GNU GCC / G++ 工具链 (`detect`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py detect
python3 tools/wmos_gnu_gcc_toolchain.py detect --json
```

探测顺序同时覆盖 C 与 C++ 编译器：

- **仓库本地 C 编译器**：`gnu-gcc-v1/cross/bin/x86_64-linux-musl-gcc`、`gnu-gcc-v1/native/bin/gcc`、`musl-v1/out/bin/musl-gcc`
- **仓库本地 C++ 编译器**：`gnu-gcc-v1/cross/bin/x86_64-linux-musl-g++`、`gnu-gcc-v1/native/bin/g++`
- **宿主机 `PATH`**：`x86_64-wmos-gcc`、`x86_64-wmos-g++`、`x86_64-linux-musl-gcc`、`x86_64-linux-musl-g++`、`musl-gcc`、`x86_64-linux-gnu-gcc`、`x86_64-linux-gnu-g++`、`gcc`、`g++`、`aarch64-linux-gnu-gcc`、`aarch64-linux-gnu-g++`

探测器自动区分目标格式（`elf64`、`pe-coff`、`mach-o`）并分别输出 `recommended` 与 `recommended_cxx` 推荐路径。

#### 2. 生成官方 GNU GCC / G++ `specs` 文件 (`specs`)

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
- **标准链接顺序**：`crt1.o` -> `crti.o` -> 用户目标文件 -> `[g++ 自动链接 libstdc++.a]` -> `--start-group libwmos.a libc.a libgcc.a --end-group` -> `crtn.o`

#### 3. 导出独立 `x86_64-wmos-gcc` / `x86_64-wmos-g++` 与 `aarch64-wmos-gcc` / `aarch64-wmos-g++` 包装脚本 (`emit-wrapper`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py emit-wrapper --arch x86_64 --out dist/toolchain/bin
python3 tools/wmos_gnu_gcc_toolchain.py emit-wrapper --arch aarch64 --out dist/toolchain/bin
```

该命令在输出目录同时生成纯 LF 行尾的 POSIX 包装脚本与配套 specs：

- `x86_64-wmos-gcc` 与 **`x86_64-wmos-g++`**（以及 `wmos-x86_64.specs`、`wmos.specs`）
- `aarch64-wmos-gcc` 与 **`aarch64-wmos-g++`**（以及 `wmos-aarch64.specs`、`wmos.specs`）

将 `dist/toolchain/bin` 加入 `PATH` 后，可直接用于第三方 C/C++20 项目的构建系统：

```bash
export PATH="$PWD/dist/toolchain/bin:$PATH"
CC=x86_64-wmos-gcc CXX=x86_64-wmos-g++ ./configure && make
x86_64-wmos-g++ -O2 -Wall -std=c++20 src/main.cpp -o dist/myapp_cpp20.elf
aarch64-wmos-g++ -O2 -Wall -std=c++20 src/main.cpp -o dist/myapp_arm64.elf
```

如需指定底层宿主机交叉编译器路径，可设置环境变量 `WMOS_REAL_GCC` 与 `WMOS_REAL_GXX`，或在生成时传入 `--gcc` / `--gxx`。

#### 4. 一键交叉编译 C / C++20 并校验 ELF64 与基线 ISA (`compile`)

`compile` 子命令支持 `--lang auto|c|cpp`：

- `--lang auto`（默认）：输入文件包含 `.cpp`、`.cc` 或 `.cxx` 时自动切换为 C++ 模式，默认 `--std` 为 `c++20`，调用 `g++` 并以 `-static -no-pie` 静态链接；纯 C 输入默认 `--std` 为 `gnu11`。
- `--lang cpp`：强制以 C++ 模式编译（默认 `-std=c++20`，可用 `--std c++17` 覆盖），以 `g++` + `-static -no-pie` 链接。
- `--lang c`：强制以 C 模式编译（默认 `-std=gnu11`）。

```bash
# C11 交叉编译并校验 x86-64-v1 指令卫生
python3 tools/wmos_gnu_gcc_toolchain.py compile \
	--arch x86_64 \
	--lang c \
	--opt O2 \
	--std gnu11 \
	--check-isa \
	src/main.c src/util.c \
	-o dist/myapp.elf

# C++20 交叉编译（自动识别 .cpp 并默认 -std=c++20 + g++ -static -no-pie）
python3 tools/wmos_gnu_gcc_toolchain.py compile \
	--arch x86_64 \
	--lang auto \
	--opt O2 \
	--check-isa \
	src/main.cpp \
	-o dist/myapp_cpp20.elf

# 显式指定 aarch64 C++17 编译
python3 tools/wmos_gnu_gcc_toolchain.py compile \
	--arch aarch64 \
	--lang cpp \
	--std c++17 \
	src/main.cxx \
	-o dist/myapp_arm64.elf
```

如需传入额外编译或链接参数，可重复使用 `--extra-flag`（例如 `--extra-flag -Wall --extra-flag -Iinclude`）。当宿主机 `gcc` 或 `g++` 目标为 Windows PE/COFF 或 macOS Mach-O 时，该命令会明确报错并拒绝产出无效 `.elf` 文件。

#### 5. 独立 ELF64 与 x86-64-v1 校验器 (`verify-elf`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py verify-elf dist/myapp_cpp20.elf --arch x86_64 --check-isa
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

自检验证 `x86_64` / `aarch64` specs 生成、`x86_64-wmos-gcc` + `x86_64-wmos-g++` 与 `aarch64-wmos-gcc` + `aarch64-wmos-g++` 包装脚本、C++20 `--lang cpp` 编译参数规划、ELF64 与 ISA 校验、以及 `gcc` / `g++` 探测，成功时输出 `WMOS_GNU_GCC_TOOLCHAIN_SELFTEST_PASS` 并返回退出码 `0`。

---

### 2.2 使用 `tools/wmos_sdk.py` v88.0.0 编译 C / C++20 并打包 `.wapp` 应用

WMOS SDK v88.0.0 在 `build` 子命令中支持 `--compiler auto|gcc|g++|tcc`，并在 `wmos.toml` 的 `entry` 指向 `.cpp`、`.cc` 或 `.cxx` 源文件时自动启用 C++20 (`g++`) 构建路径：

| 参数值 | 编译策略 |
| :--- | :--- |
| `--compiler auto`（默认） | 若 `entry` 为 `.cpp`/`.cc`/`.cxx`，自动选用 ELF64 `g++`（优先 `x86_64-linux-musl-g++` / `x86_64-wmos-g++`）按 `-std=c++20` + x86-64-v1 基线参数静态构建；若为 `.c`，优先选用 musl GNU GCC 与其他 ELF64 GNU GCC，其次尝试 `tcc`；无 ELF64 交叉编译器时在宿主机执行 C99 或 C++20 语法检查并生成合规 ELF64 占位产物以完成 `.wapp` 签名流程 |
| `--compiler gcc` | 若 `entry` 为 `.cpp`/`.cc`/`.cxx` 则自动转交 ELF64 GNU `g++`（C++20）；否则使用 ELF64 GNU `gcc` + x86-64-v1 基线参数编译 |
| `--compiler g++` | 强制使用 GNU `g++` 按 `-std=c++20` + x86-64-v1 基线参数与 `-static -no-pie` 编译链接（无 ELF64 交叉 `g++` 时调用宿主 `g++` / `clang++` 执行 C++20 语法检查并回退） |
| `--compiler tcc` | 指定使用 TinyCC 编译 C 源码（无 ELF64 `tcc` 时自动执行语法检查并回退） |

完整工作流示例：

```bash
# 查看 SDK v88.0.0 元数据、x86_64-wmos-g++、cc1plus 与 libstdc++.a 支持状态
python3 tools/wmos_sdk.py info

# 1. 初始化应用工程（可将 wmos.toml 的 entry 改为 main.cpp 使用 C++20）
python3 tools/wmos_sdk.py init demo_app --runtime elf --out build/demo_app

# 2. 使用 GNU GCC 或 GNU G++ 后端构建 ELF64
python3 tools/wmos_sdk.py build build/demo_app --compiler gcc
python3 tools/wmos_sdk.py build build/demo_cpp20 --compiler g++

# 3. 打包并使用 RFC 8032 Ed25519 签名生成 .wapp
python3 tools/wmos_sdk.py pack build/demo_cpp20 --out dist/demo_cpp20.wapp

# 4. 校验 .wapp 签名与 ELF64 载荷
python3 tools/wmos_sdk.py verify dist/demo_cpp20.wapp

# 5. 运行 SDK 全套自检（含 C、C++20 与 Wasm）
python3 tools/wmos_sdk.py --self-test
```

---

## 3. 支撑真实 GNU GCC / G++ 运行的 WMOS v88.0.0 内核与存储机制

真实 GNU GCC / G++ 是由驱动进程（`gcc` / `g++`）动态调度前端优化器（`cc1` / `cc1plus`）、汇编器（`as`）、`collect2` 与链接器（`ld`）组成的多进程流水线。WMOS v88.0.0 在 `kernel/src/arch/syscall.rs`、`kernel/src/user/elf.rs`、`kernel/src/drivers/ahci.rs` 与 `kernel/src/fs/fat32.rs` 等内核子系统中提供完整的 Linux x86_64 ABI 与存储加速支持。

### 3.1 内核 Linux x86_64 ABI 能力

| 内核能力 | 对应系统调用 / 机制 | 对 GNU GCC / G++ 流水线的必要性 |
| :--- | :--- | :--- |
| **进程派生与程序替换** | `vfork`、`posix_spawn`、`execve`、`wait4` | `gcc` / `g++` 主驱动通过 `vfork` / `posix_spawn` + `execve` 依次拉起 `cc1` / `cc1plus`、`as`、`collect2`、`ld`，并经 `wait4` 回收子进程退出码，同时不破坏父进程地址空间与参数缓冲。 |
| **共享管道与 `O_CLOEXEC`** | `pipe`、`pipe2`、`dup`、`dup2`、`fcntl(F_SETFD, FD_CLOEXEC)`，内核以 `Arc` 共享管道缓冲 | 支撑 `gcc -pipe` / `g++ -pipe` 将 `cc1` / `cc1plus` 汇编输出直接流式喂给 `as`，并捕获子进程诊断信息；`O_CLOEXEC` 确保 `execve` 后及时关闭多余写端，避免读端永久阻塞等待 EOF。 |
| **确定性唯一 `st_ino`** | `stat`、`fstat`、`newfstatat`、`statx` 基于规范化路径计算 64 位 FNV-1a 哈希作为 `st_ino` | `cc1` / `cc1plus` 依赖 `(st_dev, st_ino)` 实现 `#pragma once` 与 C++ 标准头文件去重，`ld` 依赖其判断重复输入文件；若 `st_ino` 碰撞为常量，编译器会误判不同头文件为同一文件而跳过包含。 |
| **自定位路径 `/proc/self/exe`** | `readlink`、`readlinkat` 解析 `/proc/self/exe` 返回当前执行镜像绝对路径 | 可重定位 GNU GCC / G++ 通过读取 `/proc/self/exe`（如 `/opt/gcc/bin/g++`）推导相对前缀 `../libexec/gcc/.../13.3.0/cc1plus`、`../include/c++/13.3.0` 与 `../sysroot/lib/libstdc++.a`，无需硬编码宿主构建目录。 |
| **进程级工作目录** | `chdir`、`getcwd` | 支撑相对路径 `#include "foo.h"`、相对输出路径 `-o build/a.o` 以及 `make -C /opt/gcc/examples/mix_proj` 递归目录构建。 |
| **2 MiB Ring-3 用户栈** | 扩展 `USER_STACK_PAGES` 至 `2 MiB` 独立栈映射 | `cc1plus` 在 `-O2` 与 C++20 模板实例化阶段执行深层递归下降解析、GIMPLE SSA 与 RTL 遍，需要充足且稳定的调用栈空间。 |
| **256 MiB 动态 `mmap`/`brk` 堆空间** | 动态按需分配匿名页与扩展 `brk` 区间至 `256 MiB` | `cc1plus` AST/模板缓存及 GNU `ld` 静态链接 `libstdc++.a` / `libc.a` / `libgcc.a` 时的符号表与节合并缓冲需数十至上百 MiB 虚拟与物理内存。 |

### 3.2 v88.0.0 FAT32 `O(log N)` 头文件索引与 4 槽热驱动缓存

C++20 头文件树（例如 `<iostream>`、`<vector>`、`<string>`、`<algorithm>`）包含上千个嵌套标准头文件与模板实现，同时 `make` 多文件工程会反复启动 `gcc`、`g++`、`cc1plus`、`as` 与 `ld`。WMOS v88.0.0 对 `/opt/gcc` 所在的 FAT32 文件系统与可执行加载路径实施了两项关键优化：

1. **FAT32 `O(log N)` 排序头文件索引与 `64 KiB` 突发读取**（`kernel/src/fs/fat32.rs`）：
   - 将卷内索引容量扩展至 **`4,096` 个文件**（`MAX_FAT_FILES = 4096`），目录递归深度扩展至 **`16` 层**（`MAX_DIR_DEPTH = 16`），单文件读写上限提升至 **`96 MiB`**（`MAX_READ_BYTES`），完整覆盖 `/opt/gcc/include/c++/13.3.0` 与 `x86_64-linux-musl` 多层子目录以及大型 `cc1plus` 映像，不再截断深层标准库头文件。
   - 通过排序索引表 `file_index` / `dir_index` 维护规范化路径，单次 `open` / `stat` 路径查找由线性 `O(N)` 降为二分查找 **`O(log N)`**，显著缩短 `cc1plus` 头文件搜索路径探测耗时。
   - 对连续簇链启用 **`64 KiB` 突发读取**（`MAX_READ_BURST_SECTORS = 128`，每次 DMA 传输最多合并 128 个 512 B 扇区），成倍减少 AHCI / NVMe / VirtIO-Blk 命令往返次数，加速读取大型二进制与 `libstdc++.a`。
2. **4 槽热驱动缓存（4-slot hot driver cache）**：
   - 内核维护 4 个常驻热缓存槽位，缓存近期高频加载的工具链 ELF 映像（如 `g++`、`cc1plus`、`as`、`ld`）。
   - 在多文件工程（如 `make -C /opt/gcc/examples/mix_proj`）连续编译多个 `.c` / `.cpp` 单元时，后续 `execve` 直接命中内存热缓存，避免重复从磁盘读取数十 MiB 的编译器二进制。

---

## 4. 常见问题排查 / Troubleshooting

1. **宿主运行 `compile` 提示 `not ELF64`（例如 Windows MinGW `gcc` 或 `g++`）**：
   Windows 自带 MinGW64 `gcc` / `g++` 的目标三元组为 `x86_64-w64-mingw32`（输出 PE/COFF `.exe`），不能直接链接 WMOS ELF64。请在 WSL / Linux 宿主机安装 `x86_64-linux-musl-gcc` / `x86_64-linux-musl-g++`，或在 WMOS 机内挂载 `dist/wmos-gnu-gcc.img` 后使用 `/opt/gcc/bin/gcc` 与 `/opt/gcc/bin/g++` 编译。
2. **编译产物在 QEMU `qemu64` 中触发 `#UD` 非法指令异常**：
   说明产物中混入了 SSE4 / AVX / AVX2 / BMI 指令。请使用 `tools/wmos_gnu_gcc_toolchain.py verify-elf <file.elf> --arch x86_64 --check-isa` 定位违规指令，并确保编译时通过 `x86_64-wmos-gcc`、`x86_64-wmos-g++`、`wmos.specs` 或完整的 x86-64-v1 基线选项构建。
3. **机内 `gcc` 仍回退到 TinyCC，或 `g++ --version` 提示未挂载 `/opt/gcc`**：
   运行 `gcc --toolchain-status` 检查 `/opt/gcc` 挂载状态；在 VMware 中确认已将 `dist/wmos-gnu-gcc.vmdk` 添加为第二块 SATA 硬盘（`ahci1`）或 NVMe 硬盘，在 QEMU 中确认已通过 `bus=ahci.1` 或 `virtio-blk-pci` 附加 `dist/wmos-gnu-gcc.img`，且虚拟机内存不低于 `512M`（推荐 `1024M`）。
4. **C++20 静态链接或 `cc1plus -O2` 内存不足**：
   编译大型 C++20 模板代码并静态链接 `libstdc++.a` 时，请为 QEMU 或 VMware 虚拟机分配至少 `1024M` 内存，以便内核提供完整的 256 MiB 用户堆空间与 4 槽热驱动缓存。
