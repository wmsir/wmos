# 从零用 Rust 写一个能控物联网与工业设备的 64 位操作系统（WMOS 实战指南）

本套 11 章实战教程基于真实可编译、已通过 GitHub Actions QEMU BIOS/UEFI 全自动校验的 **WMOS (`v7.0.0`)** 源码编写。书中涉及的每一个内核文件路径、内存虚拟地址、寄存器常量、串口输出标记与终端命令均可直接在仓库源码中核验。

---

## 课程总览与章节目录

| 章节 | 文件 | 核心主题 | 对应内核与外设模块 |
| :--- | :--- | :--- | :--- |
| 第 1 章 | [01-boot-and-ci.md](01-boot-and-ci.md) | Limine 高半核引导、COM1 串口与自动化 CI | `boot/limine.conf`, `kernel/linker-x86_64.ld`, `kernel/src/main.rs`, `arch/serial.rs` |
| 第 2 章 | [02-gdt-idt-pic.md](02-gdt-idt-pic.md) | 7 项 64 位 GDT/TSS、IDT 异常隔离、PIC 与时钟 | `kernel/src/arch/{gdt.rs,idt.rs,pic.rs,pit.rs,rtc.rs}` |
| 第 3 章 | [03-pmm-vmm-heap.md](03-pmm-vmm-heap.md) | 物理页帧位图、四级页表虚拟内存与内核堆 | `kernel/src/mem/{pmm.rs,vmm.rs,heap.rs}` |
| 第 4 章 | [04-framebuffer-gui.md](04-framebuffer-gui.md) | 无浮点纯整数双缓冲桌面与 6 窗口图形子系统 | `kernel/src/gfx/{fb.rs,color.rs,font.rs,ui.rs,apps.rs,desktop.rs}` |
| 第 5 章 | [05-pci-ahci-fat32.md](05-pci-ahci-fat32.md) | PCI 枚举、AHCI SATA DMA 与 FAT32 持久化 | `kernel/src/drivers/{pci.rs,ahci.rs}`, `kernel/src/fs/{mod.rs,fat32.rs}` |
| 第 6 章 | [06-scheduler-and-wdt.md](06-scheduler-and-wdt.md) | 汇编上下文切换、任务优先级与看门狗自愈 | `kernel/src/task/mod.rs`, `kernel/src/main.rs` |
| 第 7 章 | [07-e1000-tcp-mqtt-modbus.md](07-e1000-tcp-mqtt-modbus.md) | Intel e1000 DMA、DHCP/TCP/HTTP/MQTT 与 Modbus/TCP | `kernel/src/drivers/e1000.rs`, `kernel/src/net/{mod.rs,tcp.rs}` |
| 第 8 章 | [08-ring3-syscall-elf.md](08-ring3-syscall-elf.md) | `SYSCALL`/`SYSRET` ABI、独立页表与 ELF64 加载器 | `kernel/src/arch/syscall.rs`, `kernel/src/user/elf.rs`, `user/hello.S` |
| 第 9 章 | [09-esp32-hardware-lab.md](09-esp32-hardware-lab.md) | COM2 (`0x2F8`) MCU 驱动、IoT 总线与 ESP32-S3 实机联调 | `kernel/src/iot/mod.rs`, `firmware/esp32_wmos_node/esp32_wmos_node.ino` |
| 第 10 章 | [10-iot-ota-kiosk.md](10-iot-ota-kiosk.md) | SHA-256 验签 OTA、Fleet 标牌同步与 Kiosk 只读终端 | `kernel/src/crypto/sha256.rs`, `ota/mod.rs`, `iot/fleet.rs`, `gfx/kiosk.rs` |
| 第 11 章 | [11-appliance-license-and-ai-sandbox.md](11-appliance-license-and-ai-sandbox.md) | 专用设备离线授权、AI Agent 沙箱与嵌入式 HTTP API | `kernel/src/license/mod.rs`, `sandbox/mod.rs`, `net/httpd.rs`, `tools/wmos_agent_sdk.py` |

---

## 实验环境准备

1. **工具链要求**：Rust `stable` + `x86_64-unknown-none`（见 [rust-toolchain.toml](../../rust-toolchain.toml)）与 Python 3（运行 [tools/wmos_agent_sdk.py](../../tools/wmos_agent_sdk.py)）。
2. **本地内核编译**：必须在 `kernel/` 目录内运行以加载 `kernel/.cargo/config.toml`：
   ```bash
   rustup target add x86_64-unknown-none
   (cd kernel && cargo build --release)
   ```
3. **QEMU 与实机资料**：镜像打包与验证参见 [scripts/build-images.sh](../../scripts/build-images.sh) 与 [scripts/verify-qemu.sh](../../scripts/verify-qemu.sh)，硬件实验室接线与商业指南参见 [docs/HARDWARE_KIT.md](../HARDWARE_KIT.md) 与 [docs/APPLIANCE_AND_SANDBOX.md](../APPLIANCE_AND_SANDBOX.md)。
