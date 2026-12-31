# WMOS v89.0.0 GNU GCC / G++ 开发者指南 / Real GNU GCC & G++ Developer Guide

本文档说明如何在 WMOS v89.0.0 内使用原生 **GNU GCC / G++ 13.3.0（C11 / C++17 / C++20 + `libstdc++` + 异常/RTTI + POSIX `pthread` / `std::thread` 多线程）+ GNU Binutils 2.44**（挂载于 `/opt/gcc`），如何通过内建 **WMOS Code Studio** 执行 `Run` / `F5` 实时编译运行与诊断跳转，如何将静态链接的 C++20 ELF64 产物持久化保存至 **16 MiB 多块组 `/ext4`** 分区，以及如何在宿主机通过 `tools/wmos_gnu_gcc_toolchain.py` 和 `tools/wmos_sdk.py` v89.0.0（支持 `--pthread`）交叉编译应用。

This guide covers native on-device GNU GCC / G++ 13.3.0 (C11, C++17, C++20, `libstdc++`, exceptions, RTTI, and POSIX `pthread` / `std::thread` multithreading) and GNU Binutils 2.44 under `/opt/gcc`, the built-in WMOS Code Studio (`Run` / `F5` live GCC/G++ build and run with diagnostics jump), 16 MiB multi-group `/ext4` persistence for compiled C++ ELF binaries, multi-port SATA AHCI (`ahci1`..`ahci3`), NVMe, and VirtIO-Blk auto-discovery, and host cross-compilation with `tools/wmos_gnu_gcc_toolchain.py` and `tools/wmos_sdk.py` v89.0.0 (`--pthread`).

---

## 1. 机内原生 GNU GCC / G++ 13.3.0 + GNU Binutils 2.44 (`/opt/gcc`)

WMOS 将独立的原生 GNU C/C++ 工具链镜像打包为 `dist/wmos-gnu-gcc.img`（GPT + FAT32，卷标 `WMOSGCC`），启动时自动挂载到系统根目录的 `/opt/gcc`。未挂载该镜像时，WMOS 保留内置 TinyCC（`/disk/bin/tcc.elf`）提供 C99 编译能力；挂载 `dist/wmos-gnu-gcc.img` 后，`gcc`、`g++`、`as`、`ld`、`ar`、`strip`、`objdump` 与 `make` 直接调度 `/opt/gcc` 内的真实 GNU GCC/G++ 13.3.0（含 `cc1`、`cc1plus` 与 `libstdc++.a`）以及 GNU Binutils 2.44。

### 1.1 多端口 SATA AHCI (`ahci1`..`ahci3`) + NVMe + VirtIO-Blk 自动发现 `/opt/gcc`

WMOS v89.0.0 在启动阶段统一扫描全部已接入的块存储通道，自动识别携带 `WMOSGCC` 卷标或 `/opt/gcc/bin/gcc` 的工具链磁盘并挂载至 `/opt/gcc`，无需手工执行挂载命令：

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

也可以将 `dist/wmos-gnu-gcc.img` 直接挂在同一 AHCI 控制器的第二端口（`ahci.1` 对应内核 `ahci1`），与 VMware SATA 双盘拓扑一致：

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

WMOS v89.0.0 在 `/opt/gcc` 中内置完整的 GNU `g++` 13.3.0 驱动、`cc1plus` 前端、C++ 标准库头文件与静态 `libstdc++.a`（含完整 C++ 异常处理 unwind 与 RTTI `dynamic_cast`/`typeid` 运行时）。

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

该命令调用 `/opt/gcc/bin/g++` 与 `cc1plus` 按 C++20 标准编译 `/opt/gcc/examples/cpp20_demo.cpp`，静态链接 `libstdc++.a` 后在 Ring-3 执行并输出运行结果，验证 STL 容器、模板、C++20 语法、`try`/`catch` 异常与 RTTI。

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

`/opt/gcc/examples/mix_proj` 演示由 GNU `gcc` 编译 C11 目标文件、GNU `g++` 编译 C++20 目标文件，再统一通过 `g++` 静态链接 `libstdc++.a` 的跨语言工程流水线。

---

### 1.3 机内真实 POSIX 多线程（C11 `pthread` 与 C++20 `std::thread` / `std::mutex` / `std::condition_variable` / `thread_local`）

WMOS v89.0.0 在内核与 `/opt/gcc` 原生工具链中提供完整的静态 POSIX 多线程支持。由于 `musl 1.2.5` 将全部 `pthread_*` 实现内置于 `libc.a`，且 `x86_64-linux-musl` GCC 13.3 禁用弱引用存根，机内与宿主机均可直接使用 `-static -pthread` 链接，无需 `-Wl,--whole-archive -lpthread`。

#### 1. 一键编译并运行内置 C11 `pthread` 示例

```sh
gcc --run -O2 -pthread /opt/gcc/examples/pthread_c11.c
```

该示例通过 `pthread_create` 启动 2 个工作线程，用 `pthread_mutex_t` 保护共享 `int total` 并发累加 `1..50`（1275）与 `51..100`（3775），经 `pthread_join` 汇合后输出：

```text
WMOS_GNU_PTHREAD_C11_OK threads=2 total=5050
```

#### 2. 一键编译并运行内置 C++20 `std::thread` + `std::condition_variable` + `thread_local` 示例

```sh
g++ --run -O2 -std=c++20 -pthread /opt/gcc/examples/pthread_cpp20.cpp
```

该示例启动 4 个 `std::thread` 工作线程（`id = 1..4`），每个线程设置独立的 `thread_local int tls_worker_id`，在共享 `std::condition_variable` 上等待主线程 `notify_all()` 唤醒，随后在 `std::mutex` 保护下各累加 `shared_sum` 10,000 次（在第 5,000 次后调用 `std::this_thread::yield()` 触发线程切换），最后回读各自的 `tls_worker_id` 验证每线程 `IA32_FS_BASE` TLS 隔离。正确执行输出：

```text
WMOS_GNU_PTHREAD_CPP20_OK threads=4 sum=40000 cv=ok tls=1,2,3,4
```

#### 3. 常规编译多线程 C11 / C++20 程序

```sh
gcc -O2 -Wall -Wextra -std=gnu11 -pthread /opt/gcc/examples/pthread_c11.c -o /tmp/pthread_c11.elf
/tmp/pthread_c11.elf

g++ -O2 -Wall -Wextra -std=c++20 -pthread /opt/gcc/examples/pthread_cpp20.cpp -o /tmp/pthread_cpp20.elf
/tmp/pthread_cpp20.elf
```

---

### 1.4 内建 WMOS Code Studio（`Run` / `F5` 实时 GCC/G++ 构建运行与诊断跳转）

WMOS v89.0.0 在桌面环境中内置 **WMOS Code Studio**，直接集成 `/opt/gcc` 原生 GNU GCC / G++ 工具链，无需切出桌面即可完成编辑、构建、执行与排错：

1. **打开或新建源码**：在 WMOS Code Studio 中打开 `/opt/gcc/examples/pthread_cpp20.cpp`、`/opt/gcc/examples/cpp20_demo.cpp` 或 `/ext4/` 下的自定义 `.c` / `.cpp` 文件。
2. **实时构建与运行（`Run` 按钮或快捷键 `F5`）**：点击工具栏 **Run** 按钮或按下 **`F5`**，Code Studio 根据文件扩展名自动调度 `/opt/gcc/bin/gcc`（`.c`）或 `/opt/gcc/bin/g++`（`.cpp` / `.cc` / `.cxx`，默认 `-std=c++20 -pthread`）完成编译链接，随后直接运行生成的 Ring-3 ELF64 并将标准输出与退出码显示在底部输出面板。
3. **诊断列表与一键跳转**：当 `gcc` / `g++` 返回编译错误或警告（标准 GNU 格式 `file:line:col: error:` / `warning:`）时，Code Studio 自动解析诊断条目并高亮出错行；点击诊断面板中的对应错误即可直接将编辑器光标定位至目标文件的精确行号与列号。

---

### 1.5 16 MiB 多块组 `/ext4` 持久化保存与执行编译后的 C++ ELF 产物

静态链接 `libstdc++.a` 的 C++20 可执行文件（例如包含 `<iostream>`、`<thread>`、`<condition_variable>` 的程序）体积通常在 `1 MiB` 至数 `MiB` 之间，超过早期单块组小分区的单文件上限。WMOS v89.0.0 将 `/ext4` 持久化卷扩展为 **16 MiB 多块组 `ext4` 文件系统**（`kernel/src/fs/ext4.rs`，支持多块组位图/inode 分配、多区段 Extent 树与 JBD2 日志提交），可直接将编译产出的 C/C++20 ELF64 可执行文件持久化保存到 `/ext4` 并在重启后直接运行：

```sh
# 直接编译多线程 C++20 可执行文件并持久化到 16 MiB 多块组 /ext4 分区
g++ -O2 -Wall -std=c++20 -pthread /opt/gcc/examples/pthread_cpp20.cpp -o /ext4/pthread_cpp20.elf

# 验证文件落盘并直接从 /ext4 运行
ls -l /ext4/pthread_cpp20.elf
/ext4/pthread_cpp20.elf
```

在虚拟机或实体机重启后，`/ext4/pthread_cpp20.elf` 保持完整可读可执行，可直接通过终端或 WMOS Code Studio 再次运行，无需重新编译。

---

### 1.6 机内 C 工具链与 GNU Binutils 2.44 命令参考

#### 编译并链接 C11 可执行文件 (`gcc -O2 -Wall -std=gnu11`)

```sh
gcc -O2 -Wall -std=gnu11 hello.c -o hello.elf
./hello.elf
```

#### 分阶段编译：生成汇编 (`gcc -S`)、目标文件 (`gcc -c`)、汇编器 (`as`) 与链接器 (`ld`)

```sh
# 1. C 源码转 x86_64 汇编文本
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

## 2. 宿主机 C / C++20 交叉编译 (`tools/wmos_gnu_gcc_toolchain.py` 与 `tools/wmos_sdk.py` v89.0.0)

宿主机开发可使用纯 Python 3 标准库脚本（零第三方依赖）完成 C11 与 C++17/C++20（含 `--pthread` 多线程）交叉编译、ELF64 校验和 `.wapp` 签名打包。

### 2.1 `tools/wmos_gnu_gcc_toolchain.py` v89.0.0 用法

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
- **标准链接顺序**：`crt1.o`、`crti.o`、用户目标文件、`[g++ 自动链接 libstdc++.a]`、`--start-group libwmos.a libc.a libgcc.a --end-group`、`crtn.o`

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
x86_64-wmos-g++ -O2 -Wall -std=c++20 -pthread src/main.cpp -o dist/myapp_cpp20.elf
aarch64-wmos-g++ -O2 -Wall -std=c++20 -pthread src/main.cpp -o dist/myapp_arm64.elf
```

如需指定底层宿主机交叉编译器路径，可设置环境变量 `WMOS_REAL_GCC` 与 `WMOS_REAL_GXX`，或在生成时传入 `--gcc` / `--gxx`。

#### 4. 一键交叉编译 C / C++20（支持 `--pthread`）并校验 ELF64 与基线 ISA (`compile`)

`compile` 子命令支持 `--lang auto|c|cpp` 与 `--pthread`：

- `--lang auto`（默认）：输入文件包含 `.cpp`、`.cc` 或 `.cxx` 时自动切换为 C++ 模式，默认 `--std` 为 `c++20`，调用 `g++` 并以 `-static -no-pie` 静态链接；纯 C 输入默认 `--std` 为 `gnu11`。
- `--lang cpp`：强制以 C++ 模式编译（默认 `-std=c++20`，可用 `--std c++17` 覆盖），以 `g++` + `-static -no-pie` 链接。
- `--lang c`：强制以 C 模式编译（默认 `-std=gnu11`）。
- `--pthread`：自动向 C/C++ 编译和链接参数注入 `-pthread`（并去重避免与 `--extra-flag -pthread` 重复），支持 C11 `pthread` 与 C++20 `std::thread` / `std::mutex` / `std::condition_variable`。

```bash
# C11 多线程交叉编译并校验 x86-64-v1 指令卫生
python3 tools/wmos_gnu_gcc_toolchain.py compile \
	--arch x86_64 \
	--lang c \
	--opt O2 \
	--std gnu11 \
	--pthread \
	--check-isa \
	src/pthread_c11.c \
	-o dist/pthread_c11.elf

# C++20 多线程交叉编译（自动识别 .cpp 并启用 -std=c++20 -pthread + g++ -static -no-pie）
python3 tools/wmos_gnu_gcc_toolchain.py compile \
	--arch x86_64 \
	--lang auto \
	--opt O2 \
	--pthread \
	--check-isa \
	src/pthread_cpp20.cpp \
	-o dist/pthread_cpp20.elf

# 显式指定 aarch64 C++17 编译
python3 tools/wmos_gnu_gcc_toolchain.py compile \
	--arch aarch64 \
	--lang cpp \
	--std c++17 \
	--pthread \
	src/main.cxx \
	-o dist/myapp_arm64.elf
```

如需传入额外编译或链接参数，可重复使用 `--extra-flag`（例如 `--extra-flag -Wall --extra-flag -Iinclude`）。当宿主机 `gcc` 或 `g++` 目标为 Windows PE/COFF 或 macOS Mach-O 时，该命令会明确报错并拒绝产出无效 `.elf` 文件。

#### 5. 独立 ELF64 与 x86-64-v1 校验器 (`verify-elf`)

```bash
python3 tools/wmos_gnu_gcc_toolchain.py verify-elf dist/pthread_cpp20.elf --arch x86_64 --check-isa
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

自检验证 `x86_64` / `aarch64` specs 生成、`x86_64-wmos-gcc` + `x86_64-wmos-g++` 与 `aarch64-wmos-gcc` + `aarch64-wmos-g++` 包装脚本、C++20 `--lang cpp` 与 `--pthread`（`std::thread` / `std::mutex`）编译参数规划、ELF64 与 ISA 校验、以及 `gcc` / `g++` 探测，成功时输出 `WMOS_GNU_GCC_TOOLCHAIN_SELFTEST_PASS` 并返回退出码 `0`。

---

### 2.2 使用 `tools/wmos_sdk.py` v89.0.0 编译 C / C++20（支持 `--pthread`）并打包 `.wapp` 应用

WMOS SDK v89.0.0 在 `build` 子命令中支持 `--compiler auto|gcc|g++|tcc` 与 `--pthread`，并在 `wmos.toml` 的 `entry` 指向 `.cpp`、`.cc` 或 `.cxx` 源文件时自动启用 C++20 (`g++`) 构建路径：

| 参数值 | 编译策略 |
| :--- | :--- |
| `--compiler auto`（默认） | 若 `entry` 为 `.cpp`/`.cc`/`.cxx`，自动选用 ELF64 `g++`（优先 `x86_64-linux-musl-g++` / `x86_64-wmos-g++`）按 `-std=c++20` + x86-64-v1 基线参数静态构建；若为 `.c`，优先选用 musl GNU GCC 与其他 ELF64 GNU GCC，其次尝试 `tcc`；无 ELF64 交叉编译器时在宿主机执行语法检查并生成合规 ELF64 占位产物以完成 `.wapp` 签名流程 |
| `--compiler gcc` | 若 `entry` 为 `.cpp`/`.cc`/`.cxx` 则自动转交 ELF64 GNU `g++`（C++20）；否则使用 ELF64 GNU `gcc` + x86-64-v1 基线参数编译 |
| `--compiler g++` | 强制使用 GNU `g++` 按 `-std=c++20` + x86-64-v1 基线参数与 `-static -no-pie` 编译链接（无 ELF64 交叉 `g++` 时调用宿主 `g++` / `clang++` 执行 C++20 语法检查并回退） |
| `--compiler tcc` | 指定使用 TinyCC 编译 C 源码（无 ELF64 `tcc` 时自动执行语法检查并回退） |
| `--pthread` | 将 `-pthread` 透传至 GNU `gcc`（切换 `-std=gnu11` 链接 musl `libc.a` 线程库）与 GNU `g++`（`-std=c++20 -pthread` 链接 `libstdc++.a` + `libc.a`） |

完整工作流示例：

```bash
# 查看 SDK v89.0.0 元数据、--pthread 支持、Code Studio 与 16 MiB /ext4 配置
python3 tools/wmos_sdk.py info

# 1. 初始化应用工程（可将 wmos.toml 的 entry 改为 main.cpp 使用 C++20）
python3 tools/wmos_sdk.py init demo_app --runtime elf --out build/demo_app

# 2. 使用 GNU GCC 或 GNU G++（含 --pthread）构建 ELF64
python3 tools/wmos_sdk.py build build/demo_app --compiler gcc --pthread
python3 tools/wmos_sdk.py build build/demo_cpp20 --compiler g++ --pthread

# 3. 打包并使用 RFC 8032 Ed25519 签名生成 .wapp
python3 tools/wmos_sdk.py pack build/demo_cpp20 --out dist/demo_cpp20.wapp

# 4. 校验 .wapp 签名与 ELF64 载荷
python3 tools/wmos_sdk.py verify dist/demo_cpp20.wapp

# 5. 运行 SDK 全套自检（含 C、C++20、--pthread 与 Wasm）
python3 tools/wmos_sdk.py --self-test
```

---

## 3. 支撑真实 GNU GCC / G++ 与 POSIX 多线程的 WMOS v89.0.0 内核与存储机制

真实 GNU GCC / G++ 是由驱动进程（`gcc` / `g++`）动态调度前端优化器（`cc1` / `cc1plus`）、汇编器（`as`）、`collect2` 与链接器（`ld`）组成的多进程流水线，而编译产出的多线程程序依赖共享地址空间线程创建、独立 TLS 与用户态同步原语。WMOS v89.0.0 在 `kernel/src/arch/syscall.rs`、`kernel/src/user/elf.rs`、`kernel/src/user/futex.rs`、`kernel/src/user/r3sched.rs`、`kernel/src/drivers/ahci.rs`、`kernel/src/fs/fat32.rs` 与 `kernel/src/fs/ext4.rs` 中提供完整支撑。

### 3.1 内核 Linux x86_64 ABI 与 POSIX 线程能力

| 内核能力 | 对应系统调用 / 模块 | 作用 |
| :--- | :--- | :--- |
| **进程派生与程序替换** | `vfork`、`posix_spawn`、`execve`、`wait4` | `gcc` / `g++` 主驱动依次拉起 `cc1` / `cc1plus`、`as`、`collect2`、`ld`，经 `wait4` 回收子进程退出码，同时不破坏父进程地址空间与参数缓冲。 |
| **POSIX 共享地址空间线程与 TLS** | `clone`（`CLONE_VM` / `CLONE_THREAD` / `CLONE_SETTLS` / `CLONE_CHILD_CLEARTID`）、`arch_prctl`、`IA32_FS_BASE`、`kernel/src/user/r3sched.rs` | 为每个 `pthread` / `std::thread` 分配独立用户栈与 `IA32_FS_BASE` TLS 段基址，共享同一 `CR3` 页表并由抢占式调度器保存恢复 GPR、`FXSAVE` 与 `IA32_FS_BASE`，保证 `thread_local` 互不串扰。 |
| **用户态锁与条件变量等待队列** | `futex`（`FUTEX_WAIT` / `FUTEX_WAKE` / `FUTEX_PRIVATE_FLAG`）、`sched_yield`、`kernel/src/user/futex.rs` | 以 `(cr3_phys, uaddr)` 为键管理等待桶，支撑 musl `pthread_mutex_t`、`pthread_join` 与 `libstdc++` `std::mutex`、`std::condition_variable` 阻塞等待与 `notify_all()` 唤醒。 |
| **共享管道与 `O_CLOEXEC`** | `pipe`、`pipe2`、`dup`、`dup2`、`fcntl(F_SETFD, FD_CLOEXEC)` | 支撑 `gcc -pipe` / `g++ -pipe` 将汇编输出流式送给 `as`，并捕获编译诊断供终端与 Code Studio 解析；`O_CLOEXEC` 防止读端因多余写端未关闭而死等 EOF。 |
| **确定性唯一 `st_ino`** | `stat`、`fstat`、`newfstatat`、`statx`（路径 64 位 FNV-1a 哈希） | 保障 `cc1` / `cc1plus` `#pragma once` 与 C++ 标准头文件去重正确工作，防止头文件被错误跳过。 |
| **自定位路径 `/proc/self/exe`** | `readlink`、`readlinkat` | 让可重定位 `/opt/gcc/bin/gcc` 与 `/opt/gcc/bin/g++` 动态推导 `../libexec/gcc/.../13.3.0/`、`../include/c++/13.3.0` 与 `../lib/libstdc++.a`。 |
| **2 MiB 用户栈与 256 MiB 动态堆** | `USER_STACK_PAGES`（2 MiB）、按需 `mmap` / `brk`（256 MiB） | 满足 `cc1plus -O2` 模板实例化递归深度与 `ld` 静态链接 `libstdc++.a` / `libc.a` 内存需求。 |

### 3.2 FAT32 `O(log N)` 头文件索引、4 槽热驱动缓存与 16 MiB 多块组 `/ext4`

1. **FAT32 `O(log N)` 排序头文件索引与 `64 KiB` 突发读取**（`kernel/src/fs/fat32.rs`）：
   - 卷内索引上限为 `4,096` 个文件（`MAX_FAT_FILES = 4096`），目录深度 `16` 层（`MAX_DIR_DEPTH = 16`），单文件读取上限 `96 MiB`，完整覆盖 `/opt/gcc/include/c++/13.3.0` 与 `cc1plus` 映像。
   - `file_index` / `dir_index` 二分查找将路径探测降至 `O(log N)`，连续簇链合并为 `64 KiB` 突发 DMA 读取（`MAX_READ_BURST_SECTORS = 128`）。
2. **4 槽热驱动缓存**（`kernel/src/user/gnu_gcc.rs`）：
   - `HOT_BIN_CACHE_SLOTS = 4`（单文件上限 `4 MiB`），在多文件 `make` 构建或 Code Studio 连续 `F5` 迭代中直接从内存命中 `gcc`、`g++`、`as`、`ld` 等驱动，同时对 24 至 30 MiB 的 `cc1` / `cc1plus` 前端执行后立即释放内存。
3. **16 MiB 多块组 `/ext4` 持久化卷**（`kernel/src/fs/ext4.rs`）：
   - 支持多块组空间分配与 JBD2 日志提交，可稳定保存和直接执行编译生成的数 MiB 静态链接 C++20 多线程 ELF64 二进制，重启不丢失。

---

## 4. 常见问题排查 / Troubleshooting

1. **宿主运行 `compile` 提示 `not ELF64`（例如 Windows MinGW `gcc` 或 `g++`）**：
   Windows 自带 MinGW64 `gcc` / `g++` 的目标三元组为 `x86_64-w64-mingw32`（输出 PE/COFF `.exe`），不能直接链接 WMOS ELF64。请在 WSL / Linux 宿主机安装 `x86_64-linux-musl-gcc` / `x86_64-linux-musl-g++`，或在 WMOS 机内挂载 `dist/wmos-gnu-gcc.img` 后使用 `/opt/gcc/bin/gcc` 与 `/opt/gcc/bin/g++` 编译。
2. **编译产物在 QEMU `qemu64` 中触发 `#UD` 非法指令异常**：
   说明产物中混入了 SSE4 / AVX / AVX2 / BMI 指令。请使用 `tools/wmos_gnu_gcc_toolchain.py verify-elf <file.elf> --arch x86_64 --check-isa` 定位违规指令，并确保编译时通过 `x86_64-wmos-gcc`、`x86_64-wmos-g++`、`wmos.specs` 或完整的 x86-64-v1 基线选项构建。`scripts/build-gnu-gcc.sh` 的宿主机冒烟门禁对 `smoke.elf`、`cpp20_smoke.elf`、`mix_smoke.elf`、`pthread_c11_smoke.elf` 与 `pthread_cpp20_smoke.elf` 均强制零非 x86-64-v1 指令。
3. **机内 `gcc` 仍回退到 TinyCC，或 `g++ --version` 提示未挂载 `/opt/gcc`**：
   运行 `gcc --toolchain-status` 检查 `/opt/gcc` 挂载状态；在 VMware 中确认已将 `dist/wmos-gnu-gcc.vmdk` 添加为第二块 SATA 硬盘（`ahci1`）或 NVMe 硬盘，在 QEMU 中确认已通过 `bus=ahci.1` 或 `virtio-blk-pci` 附加 `dist/wmos-gnu-gcc.img`，且虚拟机内存不低于 `512M`（推荐 `1024M`）。
4. **多线程 C++20 静态链接或 `cc1plus -O2` 内存不足**：
   编译大型 C++20 模板代码并静态链接 `libstdc++.a` 时，请为 QEMU 或 VMware 虚拟机分配至少 `1024M` 内存，并将输出路径指定到 `/tmp/` 或持久化 16 MiB `/ext4/` 目录（例如 `-o /ext4/app.elf`）。
