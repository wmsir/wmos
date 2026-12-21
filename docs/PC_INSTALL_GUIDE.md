# WMOS v62.0.0 物理 Windows PC 实机启动与硬盘安装指南 (`PC_INSTALL_GUIDE.md`)

本指南说明如何把 **WMOS v62.0.0** 写入 U 盘，在你几年前的闲置/旧 Windows 电脑上**直接实机裸机启动（UEFI 64-bit / Legacy BIOS）**，并使用内置安装器或跨平台 GUI 向导将 WMOS **永久安装到电脑内置 SATA/NVMe 硬盘**并独立冷启动。

> 如需在**安卓手机**上零 Root 启动 WMOS（原生竖屏 iOS 18 灵动岛桌面），请阅读配套文档：[docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md)。

---

## 1. 旧 Windows PC 硬件兼容性清单（实机驱动支持矩阵）

| 硬件子系统 | WMOS v27.0.0 内核原生支持 | 说明与边界 |
| :--- | :--- | :--- |
| **处理器 (CPU)** | Intel / AMD 64 位 `x86_64`（含老款 SSE2 处理器）+ 多核 SMP | 全部 Ring-3 工具（QuickJS/TinyCC/FFmpeg/MP3）均按纯 `x86-64-v1` (SSE2) 编译，兼容 2008 年以来的老旧 CPU |
| **内存 (RAM)** | 最低 `256 MiB`，建议 `>= 1 GiB` | 内核自动识别 Limine 内存图并管理大内存页帧 |
| **显卡 / 显示屏** | UEFI GOP / VBE 线性帧缓冲（Intel 核显 / AMD / NVIDIA 通用） | 无需专用 GPU 闭源驱动；自动按屏幕分辨率适配 `macOS Sequoia` / `iPadOS 18` / `iOS 18` |
| **硬盘控制器** | **SATA AHCI**（主板常规硬盘/SSD）+ **PCIe NVMe 1.4**（M.2 SSD）+ **VirtIO-Blk** | BIOS 中硬盘模式须为 **AHCI**（不要选 Intel RST / Optane RAID） |
| **键盘 / 鼠标** | **USB 3.0/2.0 xHCI HID 键盘与鼠标（实时轮询）** + **PS/2 笔记本内置键盘/触控板** | v27.0.0 新增完整 xHCI USB HID Boot 协议中断 IN 轮询，支持现代无 PS/2 接口的 PC 外接 USB 键鼠 |
| **有线网卡 (RJ45)** | **Intel e1000 / e1000e** (`I217/I218/I219 Gen 10–14/I225/I226 2.5GbE/82577/82579/I210/I211`) + **Realtek RTL8168/8111/8169/8136/8125/8126/Killer E2600** + **Realtek RTL8139** + **AMD PCnet32** + **VirtIO-Net** | 覆盖绝大多数台式机/笔记本主板板载千兆及 2.5GbE 网口，开机自动 `dhcp` 获取 IP、TLS 1.3/1.2 HTTPS、Chrome 与 QQ |
| **声卡音频** | **Intel HDA** + **AC97**（48 kHz 立体声 PCM DMA） | 支持原生 MP3 播放、视频伴音与控制中心音量调节 |
| **无线网卡 (Wi-Fi)** | **暂未内置裸机 Wi-Fi 固件驱动**（`hwcheck` 会诚实检测并提示 PCI Wi-Fi 型号） | 裸机环境下请使用 **RJ45 有线网线**连接路由器；若仅用于体验也可在 Windows 上通过 QEMU/VirtualBox/VMware 桥接 Wi-Fi |

---

## 2. 第一步：在 Windows 上制作 WMOS 启动 U 盘

准备一个 **容量 >= 128 MB（常见 4GB~64GB 均可）的空 U 盘**（制作过程会清空该 U 盘上的所有数据，请先备份 U 盘文件）。

### 方式 A0（图形界面一键向导，v62.0.0 推荐）：`tools/wmos_install_wizard.ps1` / `tools/wmos_installer_gui.py`

在 Windows 上直接运行 `tools/wmos_install_wizard.ps1`（自动检测 Python + `tkinter` 并请求 UAC 提权，无 `tkinter` 时回退到命令行 `tools/wmos_flash_usb.ps1`），打开 **4 标签深色图形安装向导**（硬件兼容性探测、安全 USB 制盘、无损双系统分区与回滚、离线 Linux Chrome MicroVM 磁盘构建）。

```powershell
powershell -ExecutionPolicy Bypass -File .\tools\wmos_install_wizard.ps1
```

### 方式 A（命令行安全脚本）：使用仓库自带安全脚本 `tools/wmos_flash_usb.ps1`

该脚本内置**强安全防误刷机制**：仅列出 `BusType=USB` 且非系统启动盘的可移动 U 盘，彻底屏蔽所有电脑内置 C/D 盘，并自动验证 `wmos.img` 的 GPT 签名与 `SHA256SUMS.txt` 校验和。

1. 从 [GitHub Releases](https://github.com/wmsir/wmos/releases/latest) 下载 `wmos.img` 与 `SHA256SUMS.txt`（或直接加 `-Download` 让脚本自动下载）。
2. 先查看识别到的安全 USB 盘号（无需管理员权限）：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ListOnly
   ```
3. **右键「Windows PowerShell」->「以管理员身份运行」**，执行写入：
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ImagePath .\wmos.img
   ```
   按提示输入目标 USB 磁盘编号，核对品牌与容量后输入大写 `YES` 回车，等待进度条到达 100% 且回读校验通过即可安全拔出 U 盘。

### 方式 B：使用 Rufus / balenaEtcher（图形界面）

- **balenaEtcher**：选择 `wmos.img` -> 选择目标 U 盘 -> 点击 `Flash!`。
- **Rufus**：选择 `wmos.img` -> 若弹窗询问写入模式，务必选择 **「以 DD 镜像模式写入 (DD Image mode)」**。

---

## 3. 第二步：在旧 Windows 电脑 BIOS/UEFI 中设置并从 U 盘启动

将制作好的 WMOS 启动 U 盘插入旧电脑主板 USB 口（推荐直接插主板后置 USB 口），插上网线（如需联网），开机并在亮屏瞬间连续按对应按键进入 BIOS/UEFI 设置：

| 电脑品牌 | 进入 BIOS/UEFI 键 | 一次性启动菜单 (Boot Menu) 键 |
| :--- | :--- | :--- |
| **联想 ThinkPad / 小新 / 拯救者** | `F1` / `F2` / `Fn+F2` | `F12` |
| **戴尔 Dell** | `F2` | `F12` |
| **惠普 HP** | `F10` / `Esc` | `F9` |
| **华硕 ASUS / 微星 MSI / 技嘉** | `Del` / `F2` | `F8` / `F11` / `F12` |
| **小米 / 华为 / 神舟 / 机械革命** | `F2` | `F12` / `F7` |

在 BIOS/UEFI 中检查以下 **2 项关键开关**：

1. **关闭 `Secure Boot`（安全启动 -> Disabled）**：WMOS 使用开源 Limine UEFI 引导器，未签名微软商用证书，必须关闭 Secure Boot 才能放行。
2. **硬盘模式设为 `AHCI`**（在 Storage / SATA Configuration 中确认不是 `Intel RST / RAID / VMD`）。
3. 保存设置（`F10`）重启，按 Boot Menu 快捷键选择 **`UEFI: <你的U盘名称>`**（老机器无 UEFI 时选普通 USB-HDD Legacy 项）。

片刻后 Limine 引导界面自动加载 WMOS 内核，进入 **macOS Sequoia 桌面**（可按 `F2` 或点击控制中心随时切换 `iPadOS 18` / `iOS 18` / 经典任务栏）。

---

## 4. 第三步：硬件自检（`hwcheck`）与实机安装到本机硬盘（`install`）

> ⚠️ **数据备份警告**：`install <disk> --yes` 会**重新划分目标硬盘的 GPT 分区表并格式化 EFI 分区，清空该硬盘上原有 Windows 或全部数据**！请仅在已备份数据或专门用于实验的旧电脑/空闲硬盘上执行！

1. 点击桌面 Dock 上的 **「终端 (Term)」** 图标（或按 `F1` 打开 Spotlight 搜索 `term`）。
2. 运行硬件就绪度全面体检：
   ```bash
   hwcheck
   ```
   你会看到类似输出，逐项检查 CPU 多核、内存、GOP 显示、SATA/NVMe 硬盘、USB HID 键鼠、Intel/Realtek 有线网卡、Wi-Fi 提示与声卡状态：
   ```text
   [PASS] CPU/SMP   : x86_64 4/4 cores online (BSP APIC #0, APIC+IOAPIC)
   [PASS] Memory    : 4096 MiB usable
   [PASS] Display   : 1920x1080x32bpp linear framebuffer (auto UI: macOS Sequoia / desktop)
   [PASS] Storage   : 2 controller(s) active (boot=ahci)
          - ahci       USB Flash / Boot Source (64 MiB, fat32=true, active-source)
          - nvme       Samsung PM981 NVMe SSD (244198 MiB, fat32=false, install-target-ready)
   [PASS] Input/USB : xHCI 1.00 (2 dev) + USB HID kbd=1 mouse=1 + PS/2
   [PASS] Network   : Wired NIC driver=rtl8169 mac=xx:xx:xx:xx:xx:xx
   ```
3. 查看可安装的目标硬盘列表：
   ```bash
   install list
   ```
   （若联网测试，可先运行 `dhcp` 和 `ping 223.5.5.5` 或 `ping 1.1.1.1` 验证有线网卡连通性。）
4. 执行实机安装（以下示例安装到本机 `nvme` 固态硬盘；如果是 SATA 硬盘请把 `nvme` 换成 `ahci`）：
   ```bash
   install nvme --yes
   ```
   安装器会自动完成以下真实裸机写入流程：
   - 写入标准 **Protective MBR (LBA 0)** 与带完整 **IEEE 802.3 CRC32** 校验的 **主/备 GPT 分区表**；
   - 创建 `ef02` BIOS Boot 分区（同步复制 Limine BIOS 引导阶段）与 `ef00` **FAT32 EFI 系统分区（`>= 65,525` 簇，严格符合 UEFI 2.10 与 EDK2 规范）**；
   - 完整拷贝 `/EFI/BOOT/BOOTX64.EFI`、`/EFI/BOOT/BOOTIA32.EFI`、`/boot/wmos-kernel`、`/boot/limine/*`、`/bin/*`（QuickJS / TinyCC / MP3 / H.264）、`/plugins/wmos_ffdec.elf`、`/sdk/*` 与 `/Media/*`，并写入安装回执 `/wmos-installed.txt`。
5. 看到 `WMOS v27.0.0 installed cleanly to nvme ...` 后：
   - 拔出安装 U 盘；
   - 在终端执行 `reboot`；
   - 旧电脑将直接从内置硬盘 **UEFI 独立冷启动进入 WMOS**！进入后可执行 `cat /disk/wmos-installed.txt` 查看本次实机安装回执。

---

## 5. 常见问题排查 (FAQ)

- **Q：U 盘启动黑屏或提示 `Secure Boot Violation`？**
  - 请进入 BIOS 关闭 `Secure Boot`，并优先选择 `UEFI:` 开头的 U 盘启动项。
- **Q：进入桌面后鼠标或键盘没反应？**
  - 请检查外接键盘/鼠标是否插在主板原生 USB 口，运行 `lsusb` 查看 xHCI 控制器与 HID 键盘/鼠标报告计数；若主板使用老式 EHCI/UHCI（USB 2.0/1.1 非 xHCI）控制器，请在 BIOS 开启 **Legacy USB Support / PS/2 Emulation**。
- **Q：找不到内置 M.2 NVMe 硬盘？**
  - 许多 11 代及以上 Intel 笔记本默认开启了 **Intel VMD (Volume Management Device)**，请在 BIOS 高级设置中将 `VMD Controller` 关闭（Disabled），使 NVMe 控制器直接以标准 PCIe `01:08:02` 设备暴露给操作系统。
- **Q：不想动旧电脑原有 Windows 系统，能先无损体验吗？**
  - 可以！只需从 U 盘直接体验（不要执行 `install` 命令），或者在 Windows 里直接用 VirtualBox / VMware / QEMU 加载 Releases 里的 `wmos.vmdk` / `wmos.vhd` / `wmos.iso`。
