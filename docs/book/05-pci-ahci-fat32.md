# 第 5 章：PCI 枚举、AHCI SATA DMA 与 FAT32 持久化

## 1. 学习目标

本章揭示操作系统如何跨越内存边界与持久存储硬件对话：通过 `0xCF8`/`0xCFC` 枚举 PCI 总线设备、映射 AHCI HBA 寄存器并用 DMA 引擎读写 SATA 扇区，最后实现兼容标准 GPT 与 FAT32 的 `/disk/<8.3>` 持久化文件系统。

---

## 2. 架构原理：MMIO 映射、DMA 缓冲与写保护策略

1. **PCI 配置空间访问**：x86_64 通过写 `PCI_CONFIG_ADDR (0xCF8)`（`0x8000_0000 | bus << 16 | dev << 11 | func << 8 | reg`）并读写 `PCI_CONFIG_DATA (0xCFC)` 读取设备 `Vendor ID`、`BAR0`/`BAR5` 与中断号。
2. **AHCI DMA 数据流**：
   - AHCI 控制器直接访问**物理内存地址**；因此驱动从 PMM 分配 2 帧物理页（`ctrl_phys` 存放命令头/接收 FIS/命令表，`dma_phys` 作为 4 KiB 数据中转区），内核通过 `dma_phys + hhdm_offset()` 读写其中字节。
3. **写保护安全边界**：为防止误操作破坏引导文件，[kernel/src/fs/mod.rs](../../kernel/src/fs/mod.rs) 限制仅根目录 `/disk/<8.3>` 可写可删，拒绝写入 `/disk/boot/` 与 `/disk/EFI/` 子目录。

---

## 3. 核心源码导读

### 3.1 PCI 枚举与 AHCI SATA 驱动（`pci.rs`、`ahci.rs`）

- **[kernel/src/drivers/pci.rs](../../kernel/src/drivers/pci.rs)**：扫描总线 `0..=7`、设备 `0..32` 与多功能设备（检查 `header_type & 0x80`），解析 `class_code`/`subclass`/`prog_if` 及 `bar0`/`bar5`，内置 Intel/QEMU/VirtIO/VMware/VirtualBox 厂商映射。
- **[kernel/src/drivers/ahci.rs](../../kernel/src/drivers/ahci.rs)**：
  - 匹配 `class_code == 0x01 && subclass == 0x06 && prog_if == 0x01`（SATA AHCI）控制器，开启 PCI `Memory Space + Bus Master DMA` (`0x06`)；
  - 将 `bar5 & !0xF` 映射至 `AHCI_MMIO_VIRT = 0xFFFF_B000_0000_0000`（`2` 页 `8 KiB`，带 `WRITE_THROUGH | CACHE_DISABLE`）；
  - 定位 `det == 3 && ipm == 1 && PX_SIG == 0x0000_0101` 的活动 SATA 端口，下发 `ATA_CMD_IDENTIFY (0xEC)` 获取扇区数与型号；
  - 以最多 8 扇区（4 KiB）分片执行 `READ_DMA_EXT (0x25)`、`WRITE_DMA_EXT (0x35)` 与 `FLUSH_CACHE_EXT (0xEA)` 刷盘：

```rust
const AHCI_MMIO_VIRT: u64 = 0xFFFF_B000_0000_0000;
const ATA_CMD_IDENTIFY: u8 = 0xEC;
const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
const ATA_CMD_FLUSH_CACHE_EXT: u8 = 0xEA;
```

### 3.2 GPT + FAT32 读写与 RAMFS 统一层（`fat32.rs`、`fs/mod.rs`）

- **[kernel/src/fs/fat32.rs](../../kernel/src/fs/fat32.rs)**：校验 `LBA 1` GPT `"EFI PART"` 与 EFI System Partition GUID，解析 FAT32 BPB 与 `0x0F` LFN + 8.3 目录项；`write_root_file` 同步更新全部 `num_fats` 份 FAT 表并分配/回收簇链，`delete_root_file` 写入 `0xE5` 删除标记。
- **[kernel/src/fs/mod.rs](../../kernel/src/fs/mod.rs)**：将内存 `RAMFS`（`readme.txt`、`motd.txt`、`notes.txt`）与 `/disk/` 挂载统一到 `ls`、`cat`、`write`、`append`、`touch`、`rm`、`stat` 接口下；同时在 `v6.0.0` 中新增 `DISK_READONLY` 只读锁开关。

```rust
fn split_disk_root(norm: &str) -> Result<&str, &'static str> {
    let Some(rest) = norm.strip_prefix("disk/") else {
        return Err("Protected disk subdirectory (root /disk/<8.3> only)");
    };
    if rest.is_empty() || rest.contains('/') {
        return Err("Protected disk subdirectory (root /disk/<8.3> only)");
    }
    Ok(rest)
}
```

---

## 4. 动手实验（磁盘巡检与冷重启持久化）

挂载 `wmos.img` 启动 WMOS 后，执行以下命令验证硬件枚举与断电持久性：

```text
wmos> lspci
wmos> disks
wmos> ls /disk
wmos> cat /disk/boot/limine/limine.conf
wmos> write /disk/persist.txt hello-v6
wmos> stat /disk/persist.txt
wmos> reboot
```

重启完成后再次运行 `cat /disk/persist.txt`，应立即读出 `hello-v6`；若尝试 `write /disk/boot/test.txt x` 则会被子目录写保护拦截返回 `Protected disk subdirectory`。

---

## 5. 自测思考题

1. 为什么在 `ahci.rs` 写入完数据扇区后还要额外发送一次 `ATA_CMD_FLUSH_CACHE_EXT (0xEA)`？
2. 为什么 AHCI DMA 命令表（PRDT）中填写的必须是物理地址 `dma_phys` 而非 HHDM 虚拟地址？
3. `split_disk_root` 函数是如何保护 `/disk/boot/` 和 `/disk/EFI/` 引导分区文件不被覆盖的？
