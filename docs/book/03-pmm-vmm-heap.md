# 第 3 章：物理页帧位图、四级页表虚拟内存与内核堆

## 1. 学习目标

本章深入 WMOS 的三级内存管理架构：基于 4 KiB 位图的物理内存管理器（PMM）、借助 Limine HHDM 操作的四级页表虚拟内存管理器（VMM 与 `UserAddressSpace`），以及位于 `0xFFFF_A000_0000_0000` 的合并式全局内核堆（Heap）。

---

## 2. 架构原理：从物理帧到四级页表与内核堆

```text
[物理内存 0x10_0000 .. 4 GiB] <--- PMM 128 KiB 位图管理 (4 KiB/帧)
        |
        +---> HHDM 直映区 (0xffff_8000_0000_0000) -> VMM 直接读写页表与 DMA 帧
        +---> VMM 自检区 (0xffff_9000_0000_0000) -> 映射/写入魔数/解映射测试
        +---> 内核堆区   (0xffff_a000_0000_0000) -> 2 MiB .. 16 MiB 自由链表
        +---> MMIO 映射  (0xffff_b000_0000_0000+) -> AHCI / e1000 非缓存寄存器
```

1. **HHDM 的威力**：Limine 在启动时把物理内存线性映射到 `hhdm_offset()`（默认 `0xffff_8000_0000_0000`），使得内核无需频繁构建临时页表映射就能直接读写任意物理页表帧。
2. **MMIO 缓存属性**：外设寄存器（AHCI、e1000）必须附带 `WRITE_THROUGH | CACHE_DISABLE` 页表标志，否则 CPU L1/L2 缓存会吞掉设备寄存器的状态更新。

---

## 3. 核心源码导读

### 3.1 物理页帧分配器 PMM（`kernel/src/mem/pmm.rs`）

[kernel/src/mem/pmm.rs](../../kernel/src/mem/pmm.rs) 使用受 `IrqGuard`（关中断 + 自旋锁）保护的静态位图 `[u64; 16384]`：
- `BITMAP_WORDS = 16384`，总计 `128 KiB`，每个比特代表 1 个 `4 KiB` 页帧，最多管理 `1_048_576` 帧（最高 `4 GiB`）；
- 保留 `MIN_USABLE_PHYS = 0x10_0000`（1 MiB）以下传统实模式/BIOS 区域；
- 解析 Limine `MemoryMapResponse`，仅将 `EntryType::USABLE` 区间对应比特清零标记为空闲；
- 导出 `alloc_frame()`、`free_frame()` 与 `stats() -> PmmStats`（`total_frames`、`used_frames`、`free_frames`）。

### 3.2 四级页表 VMM 与进程隔离（`kernel/src/mem/vmm.rs`）

[kernel/src/mem/vmm.rs](../../kernel/src/mem/vmm.rs) 依据虚拟地址的 `9+9+9+9+12` 拆分实现 `PML4 -> PDPT -> PD -> PT` 4 级页表遍历与按需分配：

```rust
const fn indices(virt: u64) -> [usize; 4] {
    [
        ((virt >> 39) & 0x1FF) as usize,
        ((virt >> 30) & 0x1FF) as usize,
        ((virt >> 21) & 0x1FF) as usize,
        ((virt >> 12) & 0x1FF) as usize,
    ]
}
```

- 定义核心页标志：`PRESENT (1 << 0)`、`WRITABLE (1 << 1)`、`USER_ACCESSIBLE (1 << 2)`、`WRITE_THROUGH (1 << 3)`、`CACHE_DISABLE (1 << 4)` 与 `NO_EXECUTE (1 << 63)`；
- `self_test()` 在 `TEST_BASE = 0xffff_9000_0000_0000` 动态映射一页，写入校验魔数 `0x574D_4F53_CAFE_BABE` 并读回验证后解除映射并执行 `invlpg`；
- `UserAddressSpace::create_user_space()` 为每个 Ring-3 进程分配独立 PML4：低半部 `0..256` 项清零隔离，高半部 `256..512` 项复制内核映射以支撑中断与 `syscall` 切换；`Drop` 时自动归还所有 `owned_frames` 至 PMM。

### 3.3 全局内核堆（`kernel/src/mem/heap.rs`）

[kernel/src/mem/heap.rs](../../kernel/src/mem/heap.rs) 在 `HEAP_START = 0xFFFF_A000_0000_0000` 映射 `MIN_PAGES = 512`（2 MiB）至 `MAX_PAGES = 4096`（16 MiB）虚拟页：
- 通过按地址升序排列的 `FreeNode { size, next }` 单向链表管理空闲块；
- 每次分配在用户指针前嵌入 `AllocHeader { start, size }` 记录原始块边界以支持任意对齐要求；
- 释放时自动检查与前驱、后继空闲块是否地址连续并合并，消除长期运行后的堆碎片，支撑 `Box`、`Vec`、`String`、`BTreeMap` 与双缓冲显存。

---

## 4. 动手实验（内存统计与压测观察）

启动 WMOS，在终端检查物理页帧、内核堆与系统摘要：

```text
wmos> mem
wmos> info
wmos> write ramcheck.txt memory-allocator-ok
wmos> cat ramcheck.txt
wmos> rm ramcheck.txt
```

在 `dist/qemu-uefi.log` 中对比启动时打印的 `[wmos] pmm ok free=<n> total=<n> frames`、`[wmos] vmm self-test ok`、`[wmos] heap ok size=<kib> KiB` 与 `[wmos] heap self-test ok`。

---

## 5. 自测思考题

1. 为什么 PMM 位图在内核中仅占 `128 KiB` 就能管理高达 `4 GiB` 的物理内存？
2. `UserAddressSpace` 为什么要复制内核 PML4 的 `256..512` 项而不直接全部清零？
3. 在 `kernel/src/mem/heap.rs` 中，`AllocHeader` 记录原始 `start` 与 `size` 解决了什么对齐分配问题？
