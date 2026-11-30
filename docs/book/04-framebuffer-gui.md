# 第 4 章：无浮点纯整数双缓冲桌面与 6 窗口图形子系统

## 1. 学习目标

本章介绍如何在禁用 SSE/x87 浮点的纯整数 `#![no_std]` 内核中，构建不闪烁的 RAM 双缓冲图形引擎、8x8 点阵字体渲染器、3 套动态主题色板以及包含 6 个交互式窗口的完整桌面环境。

---

## 2. 架构原理：双缓冲消除撕裂与纯整数光栅化

1. **为什么必须采用 RAM 双缓冲？**
   - 直接向显存 MMIO 逐像素绘制窗体和背景渐变会导致肉眼可见的闪烁与卡顿（尤其是虚拟机或高分辨率帧缓冲）。
   - [kernel/src/gfx/fb.rs](../../kernel/src/gfx/fb.rs) 在堆上分配 `backbuffer: Option<Vec<u32>>`（像素上限 `MAX_BACKBUFFER_PIXELS = 3_000_000`），所有矩形填充、直线、文字与窗口先在高速内核堆中合成，再通过 `present_rect()` / `present_all()` 一次性按 32 位 `write_volatile` 刷入显存。
2. **纯整数颜色渐变与光栅化**：
   - 背景垂直渐变与进度条宽度按整数线性插值计算（大数乘积使用 `u128` 防止中间溢出）；
   - 直线绘制采用纯整数 Bresenham 算法，杜绝任何 `f32`/`f64` 指令触发 `#NM`（Device Not Available）异常。

---

## 3. 核心源码导读

### 3.1 帧缓冲与显存同步（`kernel/src/gfx/fb.rs`）

`Framebuffer` 同时支持 `32bpp` 与 `24bpp` 线性帧缓冲，并在写入显存时根据地址对齐选择最快的写入路径：

```rust
match bpp {
    32 => {
        if (p as usize) & 3 == 0 {
            p.cast::<u32>().write_volatile(raw);
        } else {
            let bytes = raw.to_le_bytes();
            p.add(0).write_volatile(bytes[0]);
            p.add(1).write_volatile(bytes[1]);
            p.add(2).write_volatile(bytes[2]);
            p.add(3).write_volatile(bytes[3]);
        }
    }
    24 => { /* 逐字节写 B/G/R */ }
    _ => {}
}
```

### 3.2 颜色打包、主题与点阵字体（`color.rs`、`font.rs`）

- **[kernel/src/gfx/color.rs](../../kernel/src/gfx/color.rs)**：根据 Limine 提供的 RGBX/BGRX 掩码偏移打包 32 位像素值，并定义 `Theme::{Dark, Ocean, Amber}` 三套 `ThemePalette`（实时控制壁纸渐变、任务栏 Accent 颜色与活跃窗口边框）。
- **[kernel/src/gfx/font.rs](../../kernel/src/gfx/font.rs)**：内置 `0x20..=0x7E` 共 95 个标准 ASCII 字符的 `8x8` 点阵字模，单字节位掩码即可完成零依赖文本渲染。

### 3.3 窗口组件与桌面合成器（`ui.rs`、`desktop.rs`）

- **[kernel/src/gfx/ui.rs](../../kernel/src/gfx/ui.rs)**：实现定长零分配栈缓冲 `StackBuf<N>`、`Window` 标题栏与按钮命中区 `WindowButton`、`draw_progress_bar` 以及保存/恢复底层像素的 `CursorLayer` 鼠标光标层。
- **[kernel/src/gfx/desktop.rs](../../kernel/src/gfx/desktop.rs)**：维护 `DesktopState` 下的 **6 个窗口**：
  - `0: System Info`、`1: WMOS Terminal`、`2: WMOS Paint`、`3: WMOS Notepad`、`4: WMOS Files`、`5: WMOS IoT Hub`；
  - 动态防遮挡任务栏标签（`Info`/`Term`/`Paint`/`Note`/`Files`/`IoT`），以及 10 项 Start 菜单（含主题切换、`Kiosk Signage` 入口、重启与关机）。

### 3.4 内置桌面应用（`kernel/src/gfx/apps.rs`）

- `PaintApp`：基于 `fb::draw_line` Bresenham 算法的鼠标自由绘板，支持多色画笔与清空；
- `NotepadApp`：支持 RAMFS 与根目录 `/disk/<8.3>` 读取及保存的纯文本编辑器；
- `FilesApp`：同时展示 `[RAM ]` 与 `[DISK]` 文件列表，清晰区分 `FAT32 RW` 与 `Protected`；
- `IotApp` (`WMOS IoT Hub`)：集成 `[DHCP]`、`[Refresh]`、4 设备状态徽章、`[Toggle]` 与 `[Temp]` 快捷控制。

---

## 4. 动手实验（主题切换与桌面多应用联动）

在 `WMOS Terminal` 中依次执行以下命令并观察桌面实时变化：

```text
wmos> theme ocean
wmos> theme amber
wmos> theme dark
wmos> open paint
wmos> open notepad notes.txt
wmos> open files
wmos> open iot
```

也可以直接点击左下角 **WMOS Start** 菜单切换主题，并用鼠标拖拽各窗口标题栏观察脏矩形局部刷新效果；在 `dist/qemu-uefi.log` 中可看到 `[wmos] fb double-buffer ok` 与 `[wmos] desktop rendered`。

---

## 5. 自测思考题

1. 在 `Framebuffer::present_rect` 中，为什么尽量对齐到 32 位边界使用 `u32` `write_volatile` 写入显存？
2. `CursorLayer` 如何保证鼠标指针在桌面上移动时不会擦除下方窗口或文字？
3. 若分辨率超过 `MAX_BACKBUFFER_PIXELS`（3,000,000 像素），`Framebuffer` 会如何优雅降级？
