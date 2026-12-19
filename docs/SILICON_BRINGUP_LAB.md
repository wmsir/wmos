# WMOS Real Silicon Bring-up & Hardware Certification Lab Runbook / WMOS 真机实硅点亮与硬件认证实验室手册

This runbook specifies the physical hardware certification workflow for WMOS across 20 target machines, covering ACPI DSDT extraction and `aml.rs` replay debugging, Intel and AMD GPU modeset capture, legal `linux-firmware` packaging with `wmos_fw_pack.py`, S3 suspend and resume soak testing, and 72-hour automated PDU power-cut regression testing using `tools/wmos_pdu_burnin.py`.

本手册规定了 WMOS 面向 20 台目标实机的硬件点亮与认证流程，覆盖真实 ACPI DSDT 提取与 `aml.rs` 字节码回放调试、Intel/AMD GPU 模式设置（Modeset）采集、基于 `wmos_fw_pack.py` 的合规 `linux-firmware` 固件打包、S3 休眠唤醒老化测试，以及基于 `tools/wmos_pdu_burnin.py` 的 72 小时全自动 PDU 断电回归测试机架搭建。

---

## 1. Lab Scope & Source Verification Baseline / 实验室范围与源码核验基线

WMOS separates automated CI virtualization from physical bare-metal certification.

- **Tier 1 (CI Virtualization Gate)**: Verified on every push in [scripts/verify-qemu.sh](../scripts/verify-qemu.sh) and [.github/workflows/build.yml](../.github/workflows/build.yml) (QEMU x86_64 BIOS/UEFI + NVMe/AHCI/VirtIO + QEMU aarch64 `virt`).
- **Tier 2 / Tier 3 (Real Silicon Bring-up Lab)**: Verified physically on the 20-machine matrix in Section 2 before commercial release sign-off. See [docs/HCL.md](HCL.md) for verified PCI device tables and [docs/HARDWARE_KIT.md](HARDWARE_KIT.md) for COM2/ESP32-S3 wiring.

| Subsystem / 子系统 | Repository Path / 仓库路径 | Verification Baseline / 基线说明 |
| :--- | :--- | :--- |
| ACPI RSDP/XSDT/MADT/FADT + DSDT `_S5` | [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs) | Verified in-tree (`ACPI_SCRATCH_VIRT = 0xFFFF_B007_0000_0000`, `ACPI_MAX_TABLE_BYTES = 65536`) |
| ACPI AML Bytecode Interpreter | `kernel/src/arch/aml.rs` | Phase-V real-silicon DSDT/SSDT replay module |
| ACPI EC Battery, Backlight & S3 Token | [kernel/src/drivers/acpi_ec.rs](../kernel/src/drivers/acpi_ec.rs) | Verified in-tree (`EC_DATA = 0x62`, `EC_CMD_SC = 0x66`, `S3_TOKEN_MAGIC = 0x574D_5333`) |
| Intel Display Engine KMS (Gen9 to Xe) | [kernel/src/drivers/gpu/intel_kms.rs](../kernel/src/drivers/gpu/intel_kms.rs) | Verified in-tree (`0x8086`, `PIPE_A_CONF = 0x70008`, `PLANE_A_SURF = 0x7019C`) |
| AMD Display Core KMS (GCN4 to RDNA3) | [kernel/src/drivers/gpu/amd_kms.rs](../kernel/src/drivers/gpu/amd_kms.rs) | Verified in-tree (`0x1002`, `MM_CRTC0_CONTROL = 0x6E70`, `MM_GRPH_PRIMARY_SURFACE_ADDRESS = 0x6810`) |
| Unified DRM/KMS & GOP Fallback | [kernel/src/drivers/gpu/mod.rs](../kernel/src/drivers/gpu/mod.rs) | Verified in-tree (`drm status`, `drm modeset`, `drm flip`, `drm selftest`) |
| Wi-Fi `WMOSFW1\0` Firmware Loader | [kernel/src/drivers/wifi.rs](../kernel/src/drivers/wifi.rs) | Verified in-tree (`scan_firmware()` validates 48-byte header + SHA-256) |
| Legal `linux-firmware` Packer | `tools/wmos_fw_pack.py` | Phase-V host packaging utility for local vendor blobs |
| A/B Atomic OTA Metadata & Watchdog | [kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs) | Verified in-tree (`/disk/boot_ab.cfg`, `sysota status/stage/switch/simfail`) |
| Linux `ext4` + JBD2 Journal Driver | [kernel/src/fs/ext4.rs](../kernel/src/fs/ext4.rs) | Verified in-tree (`0xEF53`, `JBD2_MAGIC = 0xC03B_3998`, `e2fsck -fn` clean) |
| Native ARM64 Microkernel (`aarch64`) | [kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs) | Verified in-tree (PL011 `0x0900_0000`, VirtIO-MMIO `0x0A00_0000`, PSCI `0x8400_0008`) |
| Automated PDU Hard-Power-Cut Suite | [tools/wmos_pdu_burnin.py](../tools/wmos_pdu_burnin.py) | Verified in-tree (`WMOSAB01` dual-slot + `WMOSJRN1` journal + Shelly/Tasmota/APC/QEMU) |

---

## 2. 20-Machine Target Certification Matrix / 20 台目标实机认证矩阵

Each certification slot (`LAB-01` through `LAB-20`) represents a distinct silicon generation, firmware family, or mobile/SBC architecture. Every unit must pass its assigned gates (`G1` through `G7`) before entering the certified HCL snapshot.

每个认证机位（`LAB-01` 至 `LAB-20`）覆盖不同的芯片代际、固件实现或 ARM64 移动与单板平台。所有实机必须通过对应认证门禁（`G1` 至 `G7`）方可进入正式 HCL 认证清单。

### 2.1 Certification Gate Definitions / 认证门禁定义

| Gate ID | Name / 门禁名称 | Pass Criterion / 通过标准 |
| :--- | :--- | :--- |
| `G1` | Cold UEFI / Boot Bring-up | Boots to `wmos>` shell or `wsh-arm64`, prints valid COM1/PL011 log, `hwcheck` passes with 0 critical errors. |
| `G2` | Storage & FS Integrity | `blktest nvme` or `blktest ahci` passes DMA verification; `/disk/` FAT32 and `/ext4/` pass host `e2fsck -fn` with 0 errors. |
| `G3` | Network & TLS 1.3 | Wired RJ45 (`e1000` / `rtl8169` / USB NIC) obtains DHCP lease; optional locally packed `WMOSFW1\0` firmware passes SHA-256 check. |
| `G4` | Display & KMS Modeset | UEFI GOP renders cleanly; `drm status` identifies PCI GPU family; `drm modeset` and `drm flip` complete without hang or visual corruption. |
| `G5` | ACPI DSDT & `aml.rs` Replay | Extracted `DSDT`/`SSDT` replays cleanly in `aml.rs`; `_S5` power-off and `RESET_REG` reboot succeed on physical hardware. |
| `G6` | S3 Suspend/Resume Soak | 100 consecutive S3 suspend/resume cycles (laptops/mini-PCs) with RTC monotonic progress, backlight restoration, and NVMe/NIC recovery. |
| `G7` | 72-Hour PDU Power-Cut Burn-in | 72 hours (or >= 500 hard AC cuts) via `tools/wmos_pdu_burnin.py` with 0 data loss, 100% CRC32/SHA-256 integrity, and 100% clean `fsck`. |

### 2.2 Complete 20-Machine Matrix / 20 台实机完整清单

| Lab ID | Category / 类别 | Reference Model / 参考机型 | CPU / SoC | GPU / Display (`Vendor:Dev`) | NIC / Wireless | Storage & BIOS Prerequisites / 存储与固件前置条件 | Target Artifact / 目标镜像 | Required Gates / 必过门禁 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `LAB-01` | Intel 8th Gen Laptop | Dell XPS 13 9370 | Intel Core i7-8550U (Kaby Lake-R) | Intel Gen9 UHD 620 (`0x8086:0x5917`) | USB-C RJ45 / QCA6174 | NVMe SSD; set SATA Operation = AHCI; disable Secure Boot or enroll MOK | `wmos.img` (x86_64) | `G1-G6` |
| `LAB-02` | Intel 10th Gen Laptop | HP EliteBook 840 G7 | Intel Core i5-10310U (Comet Lake) | Intel Gen9.5 UHD (`0x8086:0x9B41`) | Intel I219-V (`0x0D4F`) / AX201 | NVMe SSD; enable S3 in BIOS if available; capture DSDT + EC offsets | `wmos.img` (x86_64) | `G1-G6` |
| `LAB-03` | Intel 11th Gen Laptop | Dell Latitude 5420 | Intel Core i7-1185G7 (Tiger Lake) | Intel Gen12 Iris Xe (`0x8086:0x9A49`) | Intel I219-LM / AX201 | NVMe SSD; **disable Intel VMD** in UEFI storage settings | `wmos.img` (x86_64) | `G1-G6` |
| `LAB-04` | Intel 12th Gen Laptop | Framework Laptop 13 (12th Gen) | Intel Core i5-1240P (Alder Lake) | Intel Gen12 Iris Xe (`0x8086:0x46A6`) | USB-C RJ45 / Intel AX210 | NVMe SSD; open EC firmware reference for `acpi_ec.rs` battery/backlight calibration | `wmos.img` (x86_64) | `G1-G6` |
| `LAB-05` | Intel 13th Gen Laptop | ASUS Zenbook 14 UX3402 | Intel Core i7-1360P (Raptor Lake) | Intel Gen12 Iris Xe (`0x8086:0xA7A0`) | USB-C RJ45 / Intel AX211 | NVMe SSD; disable VMD; audit I2C-HID touchpad & S0ix FADT flags | `wmos.img` (x86_64) | `G1-G5` |
| `LAB-06` | Intel 14th Gen Laptop | Lenovo ThinkBook 14 G6+ / Yoga | Intel Core Ultra 7 155H (Meteor Lake) | Intel Xe Arc (`0x8086:0x7D55`) | Realtek RTL8168 / Intel BE200 | NVMe SSD; disable VMD; validate `IntelGen::XeArcMeteorBattlemage` KMS probe | `wmos.img` (x86_64) | `G1-G5` |
| `LAB-07` | ThinkPad Fleet | Lenovo ThinkPad T480 | Intel Core i5-8350U (8th Gen) | Intel Gen9 UHD 620 (`0x8086:0x5917`) | Intel I219-LM (`0x15D7`) / AC8265 | NVMe + SATA bay; native Linux S3; dual-battery ACPI EC reference | `wmos.img` (x86_64) | `G1-G7` |
| `LAB-08` | ThinkPad Fleet | Lenovo ThinkPad X1 Carbon Gen 9 | Intel Core i7-1165G7 (11th Gen) | Intel Gen12 Iris Xe (`0x8086:0x9A49`) | USB-C RJ45 / Intel AX201 | NVMe SSD; set BIOS `Sleep State = Linux S3`; TPM 2.0 CRB verified | `wmos.img` (x86_64) | `G1-G6` |
| `LAB-09` | ThinkPad Fleet | Lenovo ThinkPad T14 Gen 3 Intel | Intel Core i5-1235U (12th Gen) | Intel Gen12 Iris Xe (`0x8086:0x46A8`) | Intel I219-LM / Intel AX211 | NVMe SSD; BIOS `Sleep State = Linux S3`; TPM 2.0 CRB; disable VMD | `wmos.img` (x86_64) | `G1-G6` |
| `LAB-10` | ThinkPad Fleet | Lenovo ThinkPad T14 Gen 4 AMD | AMD Ryzen 7 PRO 7840U (Zen 4) | AMD RDNA3 Phoenix (`0x1002:0x15BF`) | Realtek RTL8168 (`0x8168`) / QCNFA765 | NVMe SSD; BIOS `Sleep State = Linux S3`; validate `AmdFamily::Rdna3PhoenixNavi3x` | `wmos.img` (x86_64) | `G1-G6` |
| `LAB-11` | Intel NUC | Intel NUC8i5BEH (Bean Canyon) | Intel Core i5-8259U (8th Gen) | Intel Gen9 Iris Plus 655 (`0x8086:0x3EA5`) | Intel I219-V (`0x15BE`) / AC9560 | Dual AHCI SATA + NVMe; enable `After Power Failure = Power On` | `wmos.img` (x86_64) | `G1-G7` |
| `LAB-12` | Intel NUC | Intel NUC11PAHi5 (Panther Canyon) | Intel Core i5-1135G7 (11th Gen) | Intel Gen12 Iris Xe (`0x8086:0x9A49`) | Intel I225-V + USB RJ45 / AX201 | NVMe SSD; disable VMD; `After Power Failure = Power On`; 72h rack node | `wmos.img` (x86_64) | `G1-G7` |
| `LAB-13` | Intel NUC | Intel NUC13ANHi7 (Arena Canyon) | Intel Core i7-1360P (13th Gen) | Intel Gen12 Iris Xe (`0x8086:0xA7A0`) | Intel I226-V + USB RJ45 / AX211 | NVMe SSD; dual HDMI EDID capture; `After Power Failure = Power On` | `wmos.img` (x86_64) | `G1-G7` |
| `LAB-14` | AMD Ryzen Mini-PC | Minisforum UM560 / Beelink SER5 | AMD Ryzen 5 5560U / 5625U (Zen 3) | AMD Radeon Vega (`0x1002:0x1638`) | Realtek RTL8168 (`0x8168`) / AX200 | NVMe + SATA; set BIOS `Restore on AC Power Loss = Power On` | `wmos.img` (x86_64) | `G1-G7` |
| `LAB-15` | AMD Ryzen Mini-PC | Minisforum UM690 / Beelink SER6 | AMD Ryzen 7 6800H / 6900HX (Zen 3+) | AMD RDNA2 680M (`0x1002:0x1681`) | Realtek RTL8125 (`0x8125`) / RZ608 | NVMe SSD; validate `AmdFamily::Rdna12Navi`; 72h PDU burn-in node | `wmos.img` (x86_64) | `G1-G7` |
| `LAB-16` | AMD Ryzen Mini-PC | Beelink SER7 / SER8 | AMD Ryzen 7 7840HS / 8845HS (Zen 4) | AMD RDNA3 780M (`0x1002:0x15BF`) | Realtek RTL8125 (`0x8125`) / AX200 | NVMe SSD; validate `AmdFamily::Rdna3PhoenixNavi3x`; 72h PDU burn-in node | `wmos.img` (x86_64) | `G1-G7` |
| `LAB-17` | ARM64 SBC | Raspberry Pi 5 (8 GB) | Broadcom BCM2712 (4x Cortex-A76) | HDMI GOP (EDK2 UEFI) / VideoCore VII | RP1 Gigabit Ethernet | microSD + PCIe NVMe HAT; 3-pin JST-SH Debug UART (115200 8N1); Phase-V RPi5 BSP | `wmos-aarch64.bin` / UEFI | `G1, G2, G7` |
| `LAB-18` | ARM64 SBC | Radxa ROCK 5B / Orange Pi 5 Plus | Rockchip RK3588 (4x A76 + 4x A55) | HDMI GOP (EDK2 UEFI) / Mali-G610 | Realtek RTL8125B (PCIe) | PCIe Gen3 NVMe + eMMC; UART2 (`0xFEB50000`, 1.5 Mbps or 115200); Phase-V RK3588 BSP | `wmos-aarch64.bin` / UEFI | `G1, G2, G7` |
| `LAB-19` | Android 14/15 AVF Phone | Google Pixel 8 / Pixel 9 | Google Tensor G3 / G4 (`aarch64`) | AVF VirtIO-GPU / Serial Console | AVF VirtIO-Net | Android 14/15 pKVM enabled; load `dist/wmos-aarch64-avf.tar.gz` at `0x40080000` | `wmos-aarch64-avf.tar.gz` | `G1, G3` |
| `LAB-20` | Android 14/15 AVF Phone | Qualcomm Snapdragon 8 Gen 3 Phone | Snapdragon 8 Gen 3 (`aarch64`) | AVF VirtIO-GPU + Zero-Root VNC `640x960` | AVF / Termux User-Net | Android 14/15 pKVM check + `WMOS-Launcher.apk` (`docs/ANDROID_GUIDE.md`) verification | `wmos-aarch64-avf.tar.gz` + `wmos.img` | `G1, G3, G4` |

> **Hardware Honesty Boundary / 硬件边界说明**: Consumer PCIe Wi-Fi cards (`LAB-01` through `LAB-16`) require vendor-licensed microcode packaged locally by the lab operator (Section 4.2). Machines `LAB-17` (Raspberry Pi 5) and `LAB-18` (RK3588) target the native `kernel-aarch64` bare-metal/EDK2 bring-up path; machines `LAB-19` and `LAB-20` validate native Android AVF/pKVM guest execution alongside the zero-root launcher documented in [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md).

---

## 3. Real ACPI DSDT Extraction & `aml.rs` Replay Debugging / 真实 ACPI DSDT 提取与 `aml.rs` 字节码回放调试

Real OEM laptops and mini-PCs ship complex ACPI tables (`DSDT` plus 4 to 20 `SSDT` tables) that differ significantly from QEMU's minimal ACPI tables. Always capture the target machine's ACPI corpus before booting WMOS on bare metal.

真实量产笔记本与迷你主机的 ACPI 表（`DSDT` 加 4 至 20 张 `SSDT`）远比 QEMU 虚拟固件复杂。在每台实机首次引导 WMOS 之前，必须先提取并归档完整 ACPI 表样本。

### 3.1 Extracting ACPI Tables from Target Silicon / 从实机提取 ACPI 表

#### Linux Live USB (Recommended / 推荐)

Boot Ubuntu or Debian Live USB on the target machine (`LAB-XX`) and archive all raw binary tables:

在目标实机（`LAB-XX`）上启动 Linux Live USB，直接导出原始二进制 ACPI 表：

```bash
LAB_ID="LAB-07-thinkpad-t480"
OUT_DIR="./acpi_corpus/${LAB_ID}"
mkdir -p "${OUT_DIR}"

# 1. Direct kernel sysfs copy (lossless raw AML binaries)
sudo cp /sys/firmware/acpi/tables/DSDT "${OUT_DIR}/dsdt.dat"
sudo cp /sys/firmware/acpi/tables/FACP "${OUT_DIR}/fadt.dat"
sudo cp /sys/firmware/acpi/tables/APIC "${OUT_DIR}/madt.dat"
sudo cp /sys/firmware/acpi/tables/SSDT* "${OUT_DIR}/" 2>/dev/null || true
sudo chown -R "$(id -u):$(id -g)" "${OUT_DIR}"

# 2. Complete ACPICA dump + human-readable ASL disassembly
sudo acpidump -b -o "${OUT_DIR}/acpidump.txt"
(cd "${OUT_DIR}" && iasl -d dsdt.dat)

# 3. Record table sizes and SHA-256 manifest
ls -lh "${OUT_DIR}"/*.dat
sha256sum "${OUT_DIR}"/*.dat > "${OUT_DIR}/SHA256SUMS"
```

#### Windows Host Fallback / Windows 宿主机备选

On machines running preinstalled Windows before dual-booting WMOS, download the ACPICA Windows utilities and run in an elevated PowerShell session:

在尚未安装 Linux 的预装 Windows 实机上，以管理员权限执行 ACPICA 工具：

```powershell
$OutDir = ".\acpi_corpus\LAB-03-latitude-5420"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Push-Location $OutDir
acpidump.exe -b
iasl.exe -d dsdt.dat
Get-ChildItem *.dat | Select-Object Name, Length
Pop-Location
```

### 3.2 Inspecting Live WMOS Boot Output / 核验 WMOS 实机启动串口输出

Connect a 115200 8N1 serial console (or inspect the `acpi` command in the WMOS shell) and confirm the FADT and MADT descriptors parsed by [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs):

连接 115200 8N1 串口（或在 WMOS 终端执行 `acpi` 命令），对照 [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs) 解析出的字段：

```text
# Expected COM1 serial boot line from kernel/src/main.rs:
[wmos] acpi fadt ok pm1a=0x1804 slp5=5 s5=true reset=0xcf9

# Interactive shell check (kernel/src/shell.rs):
wmos> acpi
ACPI FADT Power: PM1a_CNT=0x1804 PM1b_CNT=0x0 _S5=true (SLP_TYPa=5) DSDT=0x7a9c4000 RESET=0xcf9 (space=1, val=0x6)
```

Cross-check the values against your extracted `fadt.dat` and `dsdt.dsl`:

1. Confirm `PM1a_CNT` matches `FADT` offset `64` (`PM1a Control Block`).
2. Confirm `DSDT` physical address matches `X_DSDT` (offset `140`, 64-bit) when non-zero, falling back to 32-bit `DSDT` (offset `40`).
3. Confirm `SLP_TYPa` matches the first integer inside `Name (_S5, Package (0x04) { ... })` in `dsdt.dsl`.
4. Confirm `RESET` (`space=1` means System I/O, `0xCF9` or OEM port; `space=0` means System Memory MMIO).

### 3.3 `aml.rs` Offline Replay Debugging Workflow / `aml.rs` 离线字节码回放调试流程

Before flashing a kernel change to a laptop, replay the captured `dsdt.dat` and `ssdt*.dat` tables against the WMOS AML interpreter (`kernel/src/arch/aml.rs`) on the development workstation:

在将内核改动刷入实机前，先在开发主机上用采集到的真实 `dsdt.dat` 与 `ssdt*.dat` 针对 `kernel/src/arch/aml.rs` 执行确定性离线回放测试：

1. **Check DSDT table length against the transient mapping window**:
   In [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs), `ACPI_MAX_TABLE_BYTES` is `65536` bytes (16 pages mapped through `ACPI_SCRATCH_VIRT = 0xFFFF_B007_0000_0000`). Many modern ThinkPad and Intel 11th to 14th Gen OEM `DSDT` binaries are 128 KiB to 512 KiB. Check `stat -c %s dsdt.dat` first. If `len > 65536`, verify that the multi-window paged reader in `acpi.rs` / `aml.rs` streams the full table instead of returning `None`.
2. **Trace target control methods and packages in `aml.rs`**:
   Feed `dsdt.dat` (followed by `ssdt*.dat`) into the `aml.rs` host test harness or QEMU replay fixture and verify resolution of:
   - `\_S5` and `\_S3` sleep packages (`SLP_TYPa`, `SLP_TYPb`)
   - `\_SB.PCI0._CRS` (PCI root bridge I/O and MMIO apertures)
   - `\_SB.PCI0._PRT` (PCI IRQ routing table for APIC GSI overrides)
   - Embedded Controller `OperationRegion (ECOR, EmbeddedControl, ...)` base ports (`0x62` / `0x66`) and battery methods (`_BIF` / `_BIX` / `_BST`)
3. **Compare parsed AML output against `iasl -d` ground truth**:
   ```bash
   # Locate _S3, _S5, and EmbeddedControl regions in disassembled OEM ASL
   grep -nE "Name \(_S[35]|OperationRegion.*EmbeddedControl|_PRT" acpi_corpus/LAB-07-thinkpad-t480/dsdt.dsl
   ```
4. **Common Real-Silicon ACPI Quirks & Fixes / 常见实机 ACPI 怪癖排查表**:

| Observed Symptom / 现象 | Root Cause in OEM Firmware / 固件根因 | Action / 处置方法 |
| :--- | :--- | :--- |
| `acpi` reports `_S5=false` on real laptop | `DSDT` length exceeds `65536` bytes, or `_S5` lives in `SSDT` or inside an `If (CondRefOf(...))` block | Inspect `dsdt.dsl`; raise/chunk ACPI table map window and evaluate `aml.rs` conditional scope |
| `shutdown` hangs instead of powering off | `FADT` sets `PM1b_CNT_BLK` or requires `SLP_TYPa` shifted `<< 10` with `SLP_EN (1 << 13)` on both PM1a and PM1b | Verify `PM1a_CNT_BLK` and `PM1b_CNT_BLK` in `fadt.dat`; check `acpi::shutdown()` port writes |
| `reboot` hangs on Intel 11th+ Gen | `RESET_REG` uses `space=0` (MMIO) or `space=2` (PCI Config) rather than `space=1` (I/O) | Check `fadt.dat` `Reset Register` Generic Address Structure; fall back to PCI `0xCF9` (`0x06`) |
| `ec status` shows `present=false` (`0xFF`) | OEM routes EC through non-default ports declared in `ECDT` / `_CRS`, or laptop uses ACPI S0ix without legacy `0x62/0x66` | Check `ECDT` table (`acpidump`) and `PNP0C09` `_CRS` in `dsdt.dsl` |
| Missing `_S3` package on Intel 12th to 14th Gen | Firmware defaults to Windows Modern Standby (`S0ix`, `FADT` flag `LOW_POWER_S0_IDLE_CAPABLE` bit 21) | Switch BIOS to `Linux S3` if supported (`LAB-08/09/10`); otherwise mark machine `S0ix-only` (skip `G6`) |

---

## 4. GPU Modeset Capture, Legal Firmware Packaging & S3 Soak / GPU 模式采集、合规固件打包与 S3 老化测试

### 4.1 Intel & AMD GPU Modeset Capture / Intel 与 AMD 显卡模式设置采集

WMOS boots every bare-metal PC safely on UEFI GOP linear framebuffer ([kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs), double-buffered up to 4K `4096x2160`) and probes native Intel (`0x8086`) and AMD (`0x1002`) display engines through [kernel/src/drivers/gpu/mod.rs](../kernel/src/drivers/gpu/mod.rs).

#### Step 1: Capture Reference GPU State on Linux / 在 Linux 下采集基准寄存器与 EDID

Run this capture script on the target machine before booting WMOS to record exact PCI BARs, EDID 1.4 bytes, and display pipe state:

```bash
LAB_ID="LAB-16-ser8-7840hs"
GPU_DIR="./gpu_captures/${LAB_ID}"
mkdir -p "${GPU_DIR}"

# 1. Record PCI Vendor:Device IDs, Class 0x03, and BAR0/BAR2/BAR5 addresses
lspci -nnvv -d ::0300 > "${GPU_DIR}/lspci_vga.txt"

# 2. Dump raw EDID 1.4 blobs for every connected display connector
for edid in /sys/class/drm/card*-*/edid; do
	[ -s "${edid}" ] || continue
	conn="$(basename "$(dirname "${edid}")")"
	cp "${edid}" "${GPU_DIR}/${conn}.edid"
	edid-decode "${GPU_DIR}/${conn}.edid" > "${GPU_DIR}/${conn}.edid.txt" 2>&1 || true
done

# 3. Intel Display Engine reference registers (requires intel-gpu-tools on Intel DUTs)
if lspci -n -d 8086::0300 | grep -q 8086; then
	sudo intel_reg read 0x70008 0x70180 0x70188 0x7019c 0x05100 > "${GPU_DIR}/intel_pipe_a.txt" 2>&1 || true
fi

# 4. AMD Display Core reference registers (requires umr on AMD DUTs)
if lspci -n -d 1002::0300 | grep -q 1002; then
	sudo umr --enumerate > "${GPU_DIR}/amd_umr_enum.txt" 2>&1 || true
fi
```

#### Step 2: Verify WMOS Live DRM/KMS Probe & Register Plan / 核验 WMOS 实机 DRM/KMS 输出

Boot WMOS on the same machine and run the built-in shell diagnostics:

```text
wmos> lspci
wmos> drm status
wmos> drm selftest
wmos> drm modeset 1920 1080 60
wmos> drm flip
```

Verify the reported register parameters against the in-tree KMS planners:

| GPU Vendor / 厂商 | Source Module / 源码模块 | Key MMIO Offsets / 关键寄存器偏移 | Alignment Invariants / 对齐约束 |
| :--- | :--- | :--- | :--- |
| **Intel (`0x8086`)** | [kernel/src/drivers/gpu/intel_kms.rs](../kernel/src/drivers/gpu/intel_kms.rs) | `PIPE_A_CONF = 0x70008`, `PLANE_A_CTL = 0x70180`, `PLANE_A_STRIDE = 0x70188`, `PLANE_A_SURF = 0x7019C`, `GMBUS0 = 0x05100` | `INTEL_STRIDE_ALIGN = 64` bytes; `INTEL_SURF_ALIGN = 4096` bytes; BAR0 = MMIO, BAR2 = GMADR |
| **AMD (`0x1002`)** | [kernel/src/drivers/gpu/amd_kms.rs](../kernel/src/drivers/gpu/amd_kms.rs) | `MM_CRTC0_CONTROL = 0x6E70`, `MM_GRPH_PRIMARY_SURFACE_ADDRESS = 0x6810`, `MM_GRPH_PITCH = 0x6820`, `MM_GRPH_UPDATE = 0x6844` | `AMD_PITCH_ALIGN_BYTES = 256` bytes; `AMD_SURF_ALIGN_BYTES = 4096` bytes; BAR0 = VRAM, BAR5 (or BAR2) = MMIO |

Capture a photograph or HDMI capture-card screenshot after `drm modeset` and `drm flip` to verify zero horizontal stride tearing and zero color channel inversion (`XRGB8888` vs `BGRX8888`).

---

### 4.2 Legal `linux-firmware` Packaging via `wmos_fw_pack.py` / 使用 `wmos_fw_pack.py` 进行合规 `linux-firmware` 固件打包

#### Legal Compliance Policy / 法律与许可合规边界

WMOS does **not** store or redistribute closed-source vendor RF or GPU microcode blobs (`.ucode`, `.pnvm`, `rtw88*.bin`, `rtw89*.bin`, `amdgpu/*.bin`, `i915/*.bin`) inside the open-source Git repository. Lab operators must:

1. Obtain firmware files locally from the upstream `linux-firmware` repository (`https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git`) or the host Linux distribution's `/lib/firmware/` tree.
2. Verify each blob's redistribution notice in `linux-firmware/WHENCE` and archive the matching `LICENCE.*` file beside the lab USB image.
3. Package the local blob into WMOS's SHA-256-verified `WMOSFW1\0` TLV container using `tools/wmos_fw_pack.py` and copy it directly onto the test disk's `/disk/firmware/` directory (never commit generated `.fw` binaries containing proprietary blobs to Git).

#### `WMOSFW1\0` Binary Container Specification / `WMOSFW1\0` 二进制容器格式

Verified directly against `scan_firmware()` in [kernel/src/drivers/wifi.rs](../kernel/src/drivers/wifi.rs):

| Offset (bytes) | Size | Field / 字段 | Description / 说明 |
| :--- | :--- | :--- | :--- |
| `0..8` | 8 B | `magic` | Exact ASCII magic `b"WMOSFW1\0"` |
| `8..12` | 4 B | `hdr_len` | Little-endian `u32` byte length of UTF-8 key-value metadata (`vendor=...\nversion=...\n`) |
| `12..16` | 4 B | `pay_len` | Little-endian `u32` byte length of raw vendor microcode payload |
| `16..48` | 32 B | `expected_sha256` | Raw FIPS 180-4 SHA-256 digest of `payload` (constant-time compared via `ct_eq`) |
| `48..(48+hdr_len)` | `hdr_len` | `metadata` | UTF-8 lines declaring `vendor=<id>`, `version=<ver>`, `license=<WHENCE ref>` |
| `(48+hdr_len)..EOF` | `pay_len` | `payload` | Raw vendor firmware binary extracted from local `linux-firmware` |

#### Packaging & On-Target Verification Procedure / 打包与实机核验步骤

```bash
# 1. Inspect upstream license notice for Intel AX210 / Realtek rtw89 locally
grep -A 6 "iwlwifi-ty-a0-gf-a0-89.ucode" /usr/share/doc/linux-firmware/WHENCE 2>/dev/null || true

# 2. Pack local firmware into WMOSFW1 container (Phase-V tools/wmos_fw_pack.py)
python3 tools/wmos_fw_pack.py pack \
	--input /lib/firmware/iwlwifi-ty-a0-gf-a0-89.ucode \
	--vendor intel-iwlwifi \
	--version ty-a0-gf-a0-89 \
	--license LICENCE.iwlwifi_firmware \
	--output ./staged_fw/wmos-iwlwifi-ax210.fw

# 3. Verify container header + SHA-256 digest before copying to test media
python3 tools/wmos_fw_pack.py verify --input ./staged_fw/wmos-iwlwifi-ax210.fw

# 4. Copy onto the FAT32 ESP /disk/firmware/ directory of the lab USB or NVMe disk
sudo mount /dev/sdX2 /mnt/wmos_disk
sudo mkdir -p /mnt/wmos_disk/firmware
sudo cp ./staged_fw/wmos-iwlwifi-ax210.fw /mnt/wmos_disk/firmware/
sudo cp /lib/firmware/LICENCE.iwlwifi_firmware /mnt/wmos_disk/firmware/
sync && sudo umount /mnt/wmos_disk
```

Boot WMOS on the DUT and confirm `wifi` reports `verified=true` and the matching 8-byte SHA-256 prefix from `scan_firmware()`.

---

### 4.3 S3 Suspend/Resume Soak Testing / S3 休眠唤醒老化测试

WMOS implements ACPI Embedded Controller telemetry and S3 state-token preservation in [kernel/src/drivers/acpi_ec.rs](../kernel/src/drivers/acpi_ec.rs) (`S3_TOKEN_MAGIC = 0x574D_5333`, saving 8259 PIC masks `0x21`/`0xA1`, PIT ticks, CMOS RTC Unix timestamp, and panel backlight level `EC_REG_BACKLIGHT = 0x20`).

#### BIOS & Pre-Flight Configuration / 固件前置配置

1. On ThinkPad laptops (`LAB-07`, `LAB-08`, `LAB-09`, `LAB-10`), enter UEFI Setup -> **Config -> Power -> Sleep State** and select **Linux S3** (not Windows and Linux / Modern Standby S0ix).
2. Confirm `DSDT` contains `_S3` (`grep "_S3" dsdt.dsl`).
3. Confirm `ec status` and `ec s3test` succeed before starting the multi-cycle soak:
   ```text
   wmos> ec status
   wmos> ec backlight 60
   wmos> ec s3test
   # Expected COM1 serial marker (kernel/src/drivers/acpi_ec.rs):
   [wmos] acpi_ec ok hw=true bat_pct=... ac=true bl=72 s3_count=1
   [wmos] ec ok present=true bl=...% s3_ok=true
   ```

#### 100-Cycle & 1,000-Cycle Soak Protocol / 100 次与 1,000 次老化协议

Run automated suspend/resume loops using either CMOS RTC wakealarm (programmed 15 seconds ahead of each S3 entry) or an external ESP32-S3 wake pulse wired via COM2 (`0x2F8`) or Wake-on-LAN magic packet from the lab controller host:

1. Record baseline telemetry: `acpi`, `ec status`, `power`, `blktest nvme`, and `uptime`.
2. Enter S3 sleep with a 15-second wake timer; verify system power draw on the smart PDU drops below 2.5 W (confirming true S3 DRAM self-refresh rather than busy-wait idle).
3. Wake the DUT and verify all 6 post-resume invariants within 5 seconds:
   - `complete_s3_resume()` accepts the `S3ResumeToken` once and rejects replay.
   - `s3_count` increments by exactly 1 and panel backlight returns to the pre-suspend level.
   - CMOS RTC advances monotonically by approximately 15 seconds (no backward jump or stuck clock).
   - 8259 PIC masks (`0x21`, `0xA1`) and APIC timer ticks resume normally (`uptime` advances).
   - Storage DMA (`blktest nvme` or `blktest ahci`) succeeds with zero timeout.
   - Network link (`e1000` / `rtl8169`) recovers and answers ICMP ping from the lab controller.
4. **Soak Gate (`G6`)**: 100 consecutive cycles with 0 hangs, 0 panics, and 0 missed wakes for laptop bring-up sign-off; 1,000 cycles for Commercial GA release candidate validation.

---

## 5. 72-Hour Automated PDU Power-Cut Regression Rack / 72 小时全自动 PDU 断电回归测试机架

Real flash controllers (NVMe and AHCI SSDs) can tear sectors, drop volatile write caches, or reorder metadata writes when AC power disappears mid-commit. The 72-hour burn-in rack exercises continuous abrupt AC power loss using [tools/wmos_pdu_burnin.py](../tools/wmos_pdu_burnin.py).

真实 NVMe 与 AHCI 固态硬盘在突发断电时可能出现扇区撕裂、缓存丢失或元数据乱序落盘。72 小时断电回归机架通过 [tools/wmos_pdu_burnin.py](../tools/wmos_pdu_burnin.py) 自动化施加硬断电并校验零数据丢失。

### 5.1 Rack Wiring & Electrical Topology / 机架布线与供电拓扑

```text
+-------------------------------------------------------------------+
|  UPS Battery Backup (1500 VA)  <-- Protects Controller Host ONLY  |
|  +-------------------------------------------------------------+  |
|  |  Burn-in Controller Host (Linux / Windows, Python 3 stdlib) |  |
|  |  Runs: tools/wmos_pdu_burnin.py                             |  |
|  |  - Mgmt NIC (192.168.50.2/24)                               |  |
|  |  - 8-Port USB-RS232 / CP2102 COM1 Serial Concentrator       |  |
|  +-----------------+-------------------------------+-----------+  |
+--------------------|-------------------------------|--------------+
                     | Ethernet (VLAN 50)            | 115200 8N1 COM1 Logs
                     v                               |
      +------------------------------+               |
      |  Switched Smart PDU (Wall AC)|               |
      |  Shelly Pro 4PM / Tasmota /  |               |
      |  APC AP7900B (192.168.50.10) |               |
      +--+-------+-------+--------+--+               |
         | Out 0 | Out 1 | Out 2  | Out 3            |
         | AC    | AC    | AC     | AC               v
         v       v       v        v         +--------------------+
      [LAB-11] [LAB-12] [LAB-15] [LAB-16]   | Serial Log Archive |
      NUC8i5   NUC11    UM690    SER8       | per-DUT .log + JSON|
```

#### Electrical Safety & BIOS Pre-Flight Checklist / 电气安全与 BIOS 预检清单

- **Never place DUT smart PDU outlets behind the same UPS battery** as the controller host, or verify the PDU cuts downstream AC cleanly; the controller host itself MUST stay on UPS so burn-in logs never truncate on building power sags.
- **Load budget**: Keep total concurrent DUT power under 80% of the smart PDU breaker rating (for a 15 A / 120 V circuit, maximum 1,440 W continuous; for 10 A / 230 V, maximum 1,840 W continuous). Mini-PCs draw 15 to 65 W each; stagger power-on across outlets by 2 seconds to avoid inrush current spikes.
- **Laptop DUT note (`LAB-07` ThinkPad)**: Remove or disconnect the internal battery (or disable internal battery in BIOS during rack test) when testing AC hard power loss; otherwise the laptop silently transitions to battery when the PDU relay opens.
- **BIOS AC Recovery**: Set **Restore on AC Power Loss = Power On** (Intel NUC: **After Power Failure = Power On**). Disable Fast Boot and Intel VMD.
- **Minimum OFF dwell time**: Hold physical relays OFF for at least **6 to 10 seconds** (`--off-delay 8`) so ATX/DC-brick bulk capacitors fully discharge before power returns.

### 5.2 `WMOSAB01` Dual-Slot Binary Layout & Crash-Injection Modes / 双槽位二进制结构与故障注入模式

[tools/wmos_pdu_burnin.py](../tools/wmos_pdu_burnin.py) maintains a byte-exact dual-slot `WMOSAB01` superblock and `WMOSJRN1` write-ahead journal ring that mirrors WMOS's A/B atomic OTA architecture ([kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs)) and JBD2 crash recovery discipline ([kernel/src/fs/ext4.rs](../kernel/src/fs/ext4.rs)):

| Disk Region / 区域 | Sectors (512 B) | Byte Offset | Magic / Format | Purpose / 作用 |
| :--- | :--- | :--- | :--- | :--- |
| Slot A Superblock | Sector `0` | `0x0000..0x0200` | `WMOSAB01` (128 B header) | Generation counter, flags (`VALID`, `CONFIRMED`, `WRITING`), IEEE CRC32 (header + payload), FIPS 180-4 SHA-256 |
| Slot B Superblock | Sector `1` | `0x0200..0x0400` | `WMOSAB01` (128 B header) | Alternating commit target; never overwrites active committed slot |
| Transaction Journal Ring | Sectors `2..17` | `0x0400..0x2400` | `WMOSJRN1` (16 x 512 B) | `INTENT` -> `COMMITTED` / `ABORTED` write-ahead records with per-entry CRC32 |
| Slot A Payload Region | Sectors `18..136` | `0x2400..0x11200` | Canonical JSON + `boot_ab.cfg` | Embedded WMOS A/B config + state payload verified by CRC32 & SHA-256 |
| Slot B Payload Region | Sectors `137..255` | `0x11200..0x20000` | Canonical JSON + `boot_ab.cfg` | Alternating inactive payload region |

The harness rotates deterministically through 6 crash-injection modes on every run:

1. `tear_mid_payload`: Power cuts after 16% to 83% of payload sectors reach disk, injecting trailing `0x00`/`0xFF`/noise flash tear bytes.
2. `tear_mid_superblock`: Payload completes, then power cuts mid-way through updating the inactive superblock sector, breaking `header_crc32`.
3. `tear_journal_uncommitted`: Journal `INTENT` and `FLAG_SLOT_WRITING` flush, then power cuts before payload completion.
4. `tear_sector_bitflip`: Power loss induces a single-bit flash programming error inside the inactive payload even if the superblock flushes; caught by both CRC32 and SHA-256.
5. `tear_reorder_mismatch`: Simulates controller write-reordering where the superblock lands before payload data; caught by CRC32 + SHA-256 mismatch.
6. `clean_commit_hard_cut`: Full atomic superblock and journal commit finishes, then power cuts immediately; verifies the new generation persists intact with zero spurious rollback.

### 5.3 Running `tools/wmos_pdu_burnin.py` / 运行自动化断电压测工具

#### 1. CI / Host Deterministic Self-Test (25 Cycles + All Controllers / 25 轮自检)

```bash
python3 -m py_compile tools/wmos_pdu_burnin.py
python3 tools/wmos_pdu_burnin.py --self-test
```

Expected pass line: `WMOS_PDU_BURNIN_SELFTEST_PASS` (exit code `0`, `cycles=25/25`, `integrity=25/25`, `fsck_clean=25/25`, `data_loss=0`, plus negative tamper rejection, 4 HTTP PDU vendor profiles, and QEMU hard-kill verification).

#### 2. Host Simulated Burn-in with Persistent Disk Image & JSON Report / 宿主机模拟压测

```bash
python3 tools/wmos_pdu_burnin.py run \
	--cycles 500 \
	--mode sim \
	--image ./burnin_sim.img \
	--report-json ./reports/sim_500_cycles.json

# Independently inspect the resulting WMOSAB01 disk image
python3 tools/wmos_pdu_burnin.py inspect --image ./burnin_sim.img --json
```

#### 3. Virtual QEMU Mid-I/O `SIGKILL` Burn-in / QEMU 虚拟化强杀断电压测

```bash
python3 tools/wmos_pdu_burnin.py run \
	--cycles 200 \
	--mode qemu \
	--qemu-bin qemu-system-x86_64 \
	--image dist/wmos.img \
	--ovmf /usr/share/OVMF/OVMF_CODE_4M.fd \
	--ram-mb 256 \
	--cpus 2 \
	--boot-marker "[wmos]" \
	--boot-timeout 30 \
	--kill-delay 2.5 \
	--report-json ./reports/qemu_200_sigkill.json
```

#### 4. Real 72-Hour Rack Smart-PDU Burn-in / 72 小时真实机架 PDU 压测

**Shelly Gen2 / Pro 4PM (`--pdu-vendor shelly`)**:

```bash
python3 tools/wmos_pdu_burnin.py run \
	--cycles 5000 \
	--mode http-pdu \
	--pdu-vendor shelly \
	--pdu-url http://192.168.50.10 \
	--outlet 0 \
	--off-delay 8 \
	--boot-wait 35 \
	--duration-hours 72 \
	--image ./lab_images/lab11_nuc8.img \
	--report-json ./reports/lab11_nuc8_72h.json
```

**Tasmota Smart Plug / Strip (`--pdu-vendor tasmota`, `--outlet 0` maps to `Power1`)**:

```bash
python3 tools/wmos_pdu_burnin.py run \
	--cycles 5000 \
	--mode http-pdu \
	--pdu-vendor tasmota \
	--pdu-url http://192.168.50.11 \
	--outlet 0 \
	--pdu-user admin \
	--pdu-pass "${TASMOTA_PASS}" \
	--off-delay 8 \
	--boot-wait 35 \
	--duration-hours 72 \
	--report-json ./reports/lab15_um690_72h.json
```

**APC Switched Rack PDU REST API (`--pdu-vendor apc`)**:

```bash
python3 tools/wmos_pdu_burnin.py run \
	--cycles 5000 \
	--mode http-pdu \
	--pdu-vendor apc \
	--pdu-url https://192.168.50.12 \
	--outlet 3 \
	--pdu-token "${APC_API_TOKEN}" \
	--insecure-tls \
	--off-delay 10 \
	--boot-wait 40 \
	--duration-hours 72 \
	--report-json ./reports/lab16_ser8_72h.json
```

### 5.4 JSON Report Telemetry & Release Sign-Off Gates / JSON 报告指标与发布签核门禁

Every run emits a structured JSON report containing:

- `passed`: Boolean aggregate verdict (`true` requires zero failures and zero data loss).
- `reboot_count`, `power_cuts_injected`, `mid_write_tears_injected`, `rollbacks_verified`, `clean_commits_persisted`.
- `fsck_clean_passes`, `fsck_failures`, `crc32_checks_passed`, `sha256_checks_passed`, `integrity_passes`, `data_loss_events`.
- `elapsed_seconds`, `mtbf_cycles`, `mtbf_hours`, and `mtbf_censored_zero_failures` (when `failure_count == 0`, MTBF is reported honestly as right-censored lower bound `>= cycles_completed` and `>= elapsed_hours`).
- `cycles[]`: Full per-cycle audit trail (fault mode, active slot before/after, generation before/after, CRC32 hex, SHA-256 prefix, idempotent double-fsck result, power-off/on latencies).

| Metric / 指标 | 72-Hour Release Gate (`G7`) / 72 小时放行红线 |
| :--- | :--- |
| `data_loss_events` | **Must equal `0`** |
| `integrity_passes / cycles_completed` | **100%** (every cycle verified by CRC32 + SHA-256) |
| `fsck_clean_passes / cycles_completed` | **100%** (including idempotent second `fsck` pass) |
| `ext4` host cross-check (`e2fsck -fn`) | **0 errors** after final power-off |
| `mtbf_censored_zero_failures` | **`true`** across >= 72.0 hours continuous wall-clock soak |

---

## 6. Lab Failure Triage & Certification Sign-Off Bundle / 实验室故障分诊与认证签核归档包

When any machine fails a gate (`G1` through `G7`), collect this mandatory evidence bundle before filing an issue or advancing the test slot:

任意实机在 `G1` 至 `G7` 门禁失败时，必须在提单前完整归档以下证据包：

1. **Serial console capture**: Raw COM1 (`115200 8N1`) or ARM64 PL011 boot and panic log including `hwcheck`, `acpi`, `drm status`, `ec status`, and `sysota status` outputs.
2. **Firmware corpus**: `dsdt.dat`, `fadt.dat`, `madt.dat`, `ssdt*.dat`, and `SHA256SUMS` from Section 3.1.
3. **Display capture**: `lspci_vga.txt`, raw `.edid` binary, and photo or HDMI capture of screen state at failure.
4. **Burn-in report**: Full JSON output from `tools/wmos_pdu_burnin.py --report-json` and `inspect --json` output on the exact disk image (plus host `e2fsck -fn` transcript if `/ext4/` was mounted).
5. **Hardware identity**: Exact BIOS/UEFI version string, SSD model and firmware revision, RAM size, and PDU outlet ID.
