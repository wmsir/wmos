# WMOS Commercial GA 1.0 Hardware Compatibility List (`v45.0.0`)

This document defines the hardware support tiers, verified PCI and USB device matrices, firmware requirements, and diagnostic commands for WMOS Commercial GA 1.0 (`v45.0.0`).

> **Source verification baseline**: All file links, PCI IDs, MMIO base addresses, and CLI commands marked **Verified in source** come directly from the checked-in `v42.0.0` (Milestone 3) codebase in this repository. Capabilities tagged **GA M4 (`v43.0.0`)**, **GA M5 (`v44.0.0`)**, or **GA M6 (`v45.0.0`)** represent Milestone 4 through Milestone 6 modules integrated during the `v45.0.0` GA 1.0 release cycle.

---

## 1. Support tiers

WMOS classifies every target platform and peripheral into one of three support tiers.

| Tier | Label | Definition | Support scope |
| :--- | :--- | :--- | :--- |
| **Tier 1** | CI-Verified Reference Hardware and Virtualization | Exercised on every push in the 7-stage dual-architecture GitHub Actions QEMU pipeline ([scripts/verify-qemu.sh](../scripts/verify-qemu.sh), [.github/workflows/build.yml](../.github/workflows/build.yml)). | Production-certified. Regressions block release promotion. |
| **Tier 2** | Bare-Metal Standard PC and Server Hardware | Driven by class-based PCIe/ACPI/UEFI standards or explicit PCI ID tables matching standard consumer and enterprise motherboards. | Supported for commercial PC, workstation, and appliance deployments. Requires `hwcheck` pass before disk installation. |
| **Tier 3** | Driver Framework and Experimental | Hardware discovery, protocol state machines, cryptographic stacks, or KMS/profile frameworks without bundled proprietary vendor microcode or full 3D shader pipelines. | Supported for OEM BSP porting, lab evaluation, and hardware-assisted bringup. Not covered for plug-and-play consumer RF or 3D gaming. |

---

## 2. CPU, memory, and boot firmware

### 2.1 x86_64 architecture (`wmos-kernel`)

The primary kernel crate ([kernel/Cargo.toml](../kernel/Cargo.toml)) compiles with Rust Stable (`x86_64-unknown-none`, `#![no_std]`, zero `f32`/`f64`, zero nightly extensions, per [rust-toolchain.toml](../rust-toolchain.toml)). All bundled Ring-3 userland executables (`qjs.elf`, `tcc.elf`, `h264dec.elf`, `mp3dec.elf`, `wmos_ffdec.elf`, and POSIX test binaries) target baseline `x86-64-v1` (SSE2 only, verified by an `objdump` ISA gate in [scripts/build-images.sh](../scripts/build-images.sh) that rejects AVX, AVX2, BMI, FMA, LZCNT, POPCNT, and SSE3/SSE4 opcodes).

| Component | Tier | Verified specification and source constants | Source file |
| :--- | :--- | :--- | :--- |
| **x86_64 CPU ISA** | Tier 1 / Tier 2 | Any 64-bit Intel or AMD processor with SSE2 (`x86-64-v1`, 2008-era and newer, including QEMU `qemu64` and Intel/AMD host passthrough). | [scripts/build-images.sh](../scripts/build-images.sh) |
| **SMP multi-core** | Tier 1 / Tier 2 | Up to `MAX_CPUS = 16` logical cores via Limine `MpResponse`, ACPI MADT (`"APIC"`), xAPIC (`0xFEE0_0000` default), and IOAPIC. Per-CPU `PerCpuData` (64-byte aligned), 8-slot lock-free runqueues (`RUNQ_CAP = 8`), APIC timer (Vector `64`), hardware IPI (Vector `65`), and reschedule IPI (`0xF1`) work stealing. CI-verified at 2-core and 4-core SMP. | [kernel/src/arch/smp.rs](../kernel/src/arch/smp.rs), [kernel/src/arch/apic.rs](../kernel/src/arch/apic.rs), [kernel/src/arch/sync.rs](../kernel/src/arch/sync.rs) |
| **CPU security hardening** | Tier 1 / Tier 2 | Enables `IA32_EFER.NXE` (bit 11) and `CR4.SMEP` (bit 20) on BSP and all APs (`init_hardening` / `init_ap_hardening`). Probes `CR4.SMAP` (bit 21, with `stac`/`clac` guards) and `UMIP` (`CPUID.7.0:ECX[2]`). Computes a 28-bit `KASLR` slide (`KASLR_BITS = 28`) seeded from `RDTSC`, `CPUID`, `RDRAND`, and kernel CSPRNG. Enforces Ring-3 `W^X` and CSPRNG `ASLR`. | [kernel/src/arch/cpu.rs](../kernel/src/arch/cpu.rs), [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) |
| **System RAM and VM** | Tier 1 / Tier 2 | Minimum `128 MiB` usable RAM (`hwcheck` pass threshold; `>= 256 MiB` recommended, `>= 1 GiB` for 4K desktop and media). Kernel heap starts at `0xFFFF_A000_0000_0000` (`512` to `32,768` pages, up to `128 MiB`). PMM per-frame `AtomicU16` reference counts back `#PF` CoW `fork()` and demand-paged `mmap`. Disk swap engine uses `/disk/swapfile.bin` (`64 * 4 KiB` SHA-256 verified slots, RAMFS fallback) with LRU reclaim and OOM scoring. | [kernel/src/mem/heap.rs](../kernel/src/mem/heap.rs), [kernel/src/mem/pmm.rs](../kernel/src/mem/pmm.rs), [kernel/src/mem/swap.rs](../kernel/src/mem/swap.rs), [kernel/src/installer.rs](../kernel/src/installer.rs) |
| **Legacy BIOS boot** | Tier 1 / Tier 2 | Limine `v10.x-binary` (`limine-bios.sys`, `limine-bios-cd.bin`) with GPT `ef02` BIOS Boot Partition (LBA `2048..4095`). CI-verified in Stage 1. | [boot/limine.conf](../boot/limine.conf), [scripts/build-images.sh](../scripts/build-images.sh) |
| **UEFI 64-bit / 32-bit boot** | Tier 1 / Tier 2 | Limine `EFI/BOOT/BOOTX64.EFI` and `EFI/BOOT/BOOTIA32.EFI` on GPT `ef00` FAT32 EFI System Partition (LBA `4096+`, `>= 65,525` clusters). CI-verified under OVMF in Stages 2 through 6b. | [scripts/build-images.sh](../scripts/build-images.sh), [kernel/src/installer.rs](../kernel/src/installer.rs) |
| **UEFI Secure Boot (MOK)** | Tier 1 / Tier 2 | PE32/PE32+ Authenticode SHA-256 signing and verification CLI (`--keygen`, `--sign`, `--verify`, `--self-test`) with native `sbsign`/`sbverify`/`openssl` support and detached RFC 8032 Ed25519 `.sbsig.json` MOK manifests. Verified against `limine/BOOTX64.EFI` during image builds. Consumer PCs without enrolled MOK keys must disable Secure Boot in firmware settings. | [tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py), [docs/PC_INSTALL_GUIDE.md](PC_INSTALL_GUIDE.md) |

### 2.2 Native aarch64 architecture (`wmos-kernel-aarch64`)

The native ARM64 microkernel ([kernel-aarch64/Cargo.toml](../kernel-aarch64/Cargo.toml)) compiles for `aarch64-unknown-none` with zero external crate dependencies and ships as `dist/wmos-aarch64.bin` and `dist/wmos-aarch64-avf.tar.gz`.

| Platform / subsystem | Tier | Verified specification and source constants | Source file |
| :--- | :--- | :--- | :--- |
| **QEMU `virt` (`cortex-a72`)** | Tier 1 | EL1 bringup (`CPACR_EL1.FPEN = 0b11`, 64 KiB stack), PL011 UART (`0x0900_0000`), ARM Generic Timer (`CNTFRQ_EL0`/`CNTVCT_EL0`), 32-slot VirtIO-MMIO probe (`0x0A00_0000`, stride `0x200`, magic `0x7472_6976`), pure-Rust SHA-256, `wsh-arm64` shell, and PSCI `SYSTEM_OFF` (`0x8400_0008` via `hvc #0`). CI-verified in Stage 7. | [kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs), [kernel-aarch64/src/sha256.rs](../kernel-aarch64/src/sha256.rs) |
| **Android 13 to 15 AVF / pKVM** | Tier 2 | Raw flat binary `wmos-aarch64.bin` and ELF64 `wmos-aarch64.elf` loaded at `0x40080000` for Android Virtualization Framework (AVF) and pKVM guests; paired with `WMOS-Launcher.apk` dual-architecture launcher. | [.github/workflows/build.yml](../.github/workflows/build.yml), [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md) |
| **ARM64 VirtIO-GPU-MMIO graphical shell** | Tier 3 (GA M4 `v43.0.0`) | `640x480` VirtIO-GPU-MMIO framebuffer console and graphical shell bringup over VirtIO-MMIO transport. Integrated in Milestone 4 (`v43.0.0`). | [kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs) |

---

## 3. Storage controllers and filesystems

Storage controllers are unified under [kernel/src/drivers/block.rs](../kernel/src/drivers/block.rs) (`BlockBus`: `Ahci`, `Nvme`, `VirtioBlk`, `Usb`) with automatic GPT/FAT32 root discovery and `blktest <ahci|nvme|virtio|usb>` DMA verification.

### 3.1 Storage controllers

| Controller | Tier | PCI / USB match criteria | Key driver details and firmware notes | Source file |
| :--- | :--- | :--- | :--- | :--- |
| **AHCI SATA** | Tier 1 / Tier 2 | PCI `class=0x01, subclass=0x06, prog_if=0x01` (generic standard AHCI) | ABAR BAR5 mapped at `0xFFFF_B000_0000_0000`. Supports ATA `IDENTIFY` (`0xEC`), `READ_DMA_EXT` (`0x25`), `WRITE_DMA_EXT` (`0x35`), and `FLUSH_CACHE_EXT` (`0xEA`). BIOS storage mode must be `AHCI` (disable Intel RST/RAID). | [kernel/src/drivers/ahci.rs](../kernel/src/drivers/ahci.rs) |
| **NVMe 1.4 PCIe SSD** | Tier 1 / Tier 2 | PCI `class=0x01, subclass=0x08, prog_if=0x02` (generic standard NVMe) | BAR0 MMIO at `0xFFFF_B004_0000_0000`. Admin SQ/CQ + I/O Queue Pair #1 (`MAX_Q_DEPTH = 64`), Namespace 1 (`NSID=1`), synchronous DMA `READ` (`0x02`), `WRITE` (`0x01`), `FLUSH` (`0x00`). CI-verified in Stages 2, 6, and 6b (blank NVMe self-install and detached UEFI cold boot). Disable Intel VMD in BIOS on 11th-gen+ Intel laptops. | [kernel/src/drivers/nvme.rs](../kernel/src/drivers/nvme.rs) |
| **VirtIO 1.0 Block** | Tier 1 | PCI `0x1AF4:0x1001` (transitional) and `0x1AF4:0x1042` (modern) | MMIO at `0xFFFF_B005_0000_0000`. Split Virtqueue Q0 (depth 64), negotiates `VIRTIO_BLK_F_FLUSH` (`1 << 9`). CI-verified in Stage 4 (KVM/Cloud VirtIO-only boot with zero AHCI). | [kernel/src/drivers/virtio_blk.rs](../kernel/src/drivers/virtio_blk.rs) |
| **xHCI USB 3.0 Mass Storage** | Tier 1 / Tier 2 | PCI `class=0x0C, subclass=0x03, prog_if=0x30`; USB Class `0x08` (BOT/SCSI) | Bulk-Only Transport (CBW `"USBC"` `0x4342_5355`, Data, CSW) + SCSI `INQUIRY`, `READ CAPACITY(10)`, `READ(10)`, `WRITE(10)`. Auto-mounts FAT32 USB drives at `/usb/` with `usb eject` and `usb mount`. | [kernel/src/drivers/xhci.rs](../kernel/src/drivers/xhci.rs) |

### 3.2 Filesystems and storage encryption

| Storage layer | Tier | Verified specification and limits | Source file |
| :--- | :--- | :--- | :--- |
| **FAT32 + VFAT LFN (`/disk/`, `/usb/`)** | Tier 1 / Tier 2 | GPT (`EFI PART` with IEEE 802.3 CRC32), MBR, and superfloppy layouts. Up to 4-level nested subdirectories, VFAT `0x0F` long filenames, multi-cluster directory growth, and read-only guard on `/disk/EFI` and `/disk/boot` (A/B OTA updates `limine.conf` via controlled `write_bootloader_cfg`). Installer requires target disk `>= 40 MiB` (`81,920` sectors) and caps formatted ESP at `256 MiB` (`524,288` sectors). | [kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs), [kernel/src/installer.rs](../kernel/src/installer.rs) |
| **Linux `ext4` with JBD2 (`/ext4/`)** | Tier 1 / Tier 2 | Superblock magic `0xEF53`, CRC-16 `GDT_CSUM` (`0x0010`), 256-byte `i_extra_isize` inodes, Extent Trees (`EXT4_EXTENTS_FL` `0x0008_0000`, magic `0xF30A`), nested directories, multi-extent files up to `512 KiB` (`MAX_EXT4_FILE_BYTES`), `unlink`, `rename`, and Inode 8 JBD2 journal (`0xC03B_3998`) Descriptor (`1`) / Commit (`2`) transactions. Verified in CI with Linux `e2fsck -fn` (0 errors) and `debugfs`. | [kernel/src/fs/ext4.rs](../kernel/src/fs/ext4.rs) |
| **Sector-level FDE (`WMOSFDE1`)** | Tier 1 / Tier 2 | Transparent authenticated encryption volume at `/disk/fde_vault.img`. 64-byte `WMOSFDE1` header + 64 sealed 528-byte sector slots (`512 B` plaintext + `16 B` Poly1305 tag). PBKDF2-HMAC-SHA256 (`1,024` iterations) + per-sector 96-bit nonce (`salt[0..4] || le64(sector_index)`) + RFC 8439 ChaCha20-Poly1305 AEAD with sector index bound as AAD. Zero plaintext written to disk. | [kernel/src/drivers/fde.rs](../kernel/src/drivers/fde.rs) |

---

## 4. Display and GPU

| Display backend | Tier | PCI ID / mechanism | Capabilities and verified boundaries | Source file |
| :--- | :--- | :--- | :--- | :--- |
| **UEFI GOP / Limine linear framebuffer** | Tier 1 / Tier 2 | Firmware-provided linear RGB32 framebuffer (Intel, AMD, NVIDIA, QEMU `bochs-display`, OVMF GOP, VBE) | Double-buffered up to full UHD 4K (`3840x2160`) and DCI 4K (`4096x2160`, `MAX_BACKBUFFER_PIXELS = 8_847_360`). Auto-selects UI form factor via `UiPluginId::detect_for_display`: portrait or narrow (`h > w || w <= 640`, CI-verified at `640x960`) enters iOS 18; tablet enters iPadOS 18; wide desktop enters macOS Sequoia. | [kernel/src/gfx/fb.rs](../kernel/src/gfx/fb.rs), [kernel/src/gfx/plugin.rs](../kernel/src/gfx/plugin.rs) |
| **VirtIO-GPU 1.0 Modern PCI (2D + Hardware Cursor)** | Tier 1 | PCI `0x1AF4:0x1050` | MMIO at `0xFFFF_B008_0000_0000`. Contiguous `320x200` DMA scanout surface (`64` frames, `B8G8R8X8_UNORM`) with dirty-rect `TRANSFER_TO_HOST_2D` + `RESOURCE_FLUSH` (`gpu blit`), plus Queue 1 (`cursorq`) `64x64` BGRA hardware cursor (`UPDATE_CURSOR` / `MOVE_CURSOR`, `gpu cursor`). Probes `VIRTIO_GPU_F_VIRGL` (`1 << 0`). CI-verified in Stage 4. | [kernel/src/drivers/virtio_gpu.rs](../kernel/src/drivers/virtio_gpu.rs) |
| **VirtIO-GPU Virgl 3D framework** | Tier 3 (GA M4 `v43.0.0`) | PCI `0x1AF4:0x1050` with `VIRTIO_GPU_F_VIRGL` | Feature detection exists in `v42.0.0`; 3D context creation and Virgl command submission framework is integrated in Milestone 4 (`v43.0.0`). | [kernel/src/drivers/virtio_gpu.rs](../kernel/src/drivers/virtio_gpu.rs) |
| **Intel Gen9 to Xe & AMD GCN4 to RDNA3 KMS probe matrix** | Tier 3 (GA M4 `v43.0.0`) | Intel `0x8086` (Gen9 Skylake through Xe/Arc) and AMD `0x1002` (GCN4 Polaris through RDNA3) PCI display controllers | DRM/KMS mode-setting probe and EDID 1.4 display introspection integrated in Milestone 4 (`v43.0.0`). On bare-metal PCs, UEFI GOP linear framebuffer remains the default zero-dependency display path for Intel, AMD, and NVIDIA GPUs. | Planned M4 (`v43.0.0`) DRM/KMS integration |
| **ARM64 VirtIO-GPU-MMIO (`640x480`)** | Tier 3 (GA M4 `v43.0.0`) | VirtIO-MMIO device ID `16` at `0x0A00_0000` bus | Native `aarch64` `640x480` framebuffer rendering over VirtIO-MMIO integrated in Milestone 4 (`v43.0.0`). | [kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs) |

---

## 5. Networking, wireless, and Bluetooth

### 5.1 Wired Ethernet controllers

Wired NICs are selected in priority order by [kernel/src/drivers/nic.rs](../kernel/src/drivers/nic.rs): `e1000` -> `rtl8169` -> `rtl8139` -> `virtio-net`.

| Driver | Tier | PCI Vendor ID | Verified PCI Device IDs in source | Notes | Source file |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Intel e1000 / e1000e** | Tier 1 / Tier 2 | `0x8086` (`class=0x02, subclass=0x00`) | `0x100E`, `0x10D3`, `0x100F`, `0x1004`, `0x10EA`, `0x10EF`, `0x1502`, `0x1503`, `0x1533`, `0x1539`, `0x153A`, `0x153B`, `0x1559`, `0x155A`, `0x156F`, `0x1570`, `0x15B7`, `0x15B8`, `0x15BC`, `0x15BD`, `0x15D7`, `0x15D8`, `0x15E3`, `0x0D4E`, `0x0D4F` | Covers QEMU `e1000` (82540EM) / `e1000e` (82574L) and bare-metal Intel 82577, 82579, I210, I211, I217, I218, and I219 motherboard NICs. MMIO at `0xFFFF_B001_0000_0000`, 16-slot RX/TX rings. CI-verified in Stages 1 to 3 and Stage 5. | [kernel/src/drivers/e1000.rs](../kernel/src/drivers/e1000.rs) |
| **Realtek RTL8168 / 8111 / 8169 / 8136 / 8125** | Tier 2 | `0x10EC` | `0x8168`, `0x8169`, `0x8136`, `0x8167`, `0x8161`, `0x8162`, `0x8125` | Covers mainstream consumer x86_64 desktop and laptop RJ45 controllers. MMIO at `0xFFFF_B00A_0000_0000` (probes BAR 2, 0, 1, 4), 16-descriptor RX/TX rings. | [kernel/src/drivers/rtl8169.rs](../kernel/src/drivers/rtl8169.rs) |
| **Realtek RTL8139** | Tier 1 / Tier 2 | `0x10EC` | `0x8139` | I/O BAR0, 12 KiB contiguous RX DMA ring. CI-verified with QEMU `-device rtl8139` DHCP/ICMP in Stage 6 and Stage 6b. | [kernel/src/drivers/rtl8139.rs](../kernel/src/drivers/rtl8139.rs) |
| **VirtIO 1.0 Net** | Tier 1 | `0x1AF4` | `0x1000` (transitional), `0x1041` (modern) | MMIO at `0xFFFF_B006_0000_0000`, 12-byte `virtio_net_hdr_v1`, Split Virtqueue `rxq=0` / `txq=1`, negotiates `VIRTIO_NET_F_MAC` and `VIRTIO_NET_F_STATUS`. CI-verified in Stage 4 for AWS, GCP, Alibaba Cloud, and KVM. | [kernel/src/drivers/virtio_net.rs](../kernel/src/drivers/virtio_net.rs) |

### 5.2 Wireless (802.11 Wi-Fi) and Bluetooth

| Subsystem | Tier | Hardware probe and protocol coverage | Honest firmware boundary | Source file |
| :--- | :--- | :--- | :--- | :--- |
| **802.11 PCIe Wi-Fi probe & MAC/WPA2 stack** | Tier 3 | Scans PCI `class=0x02, subclass=0x80` and identifies vendors `0x8086` (`Intel Wireless (iwlwifi)`), `0x10EC` (`Realtek Wireless (rtw88/89)`), `0x168C`/`0x17CB` (`Qualcomm Atheros`), `0x14E4` (`Broadcom`), and `0x14C3` (`MediaTek`). Implements pure-Rust IEEE 802.11i WPA2-PSK (SHA-1, HMAC-SHA1, PBKDF2-HMAC-SHA1 4,096 rounds, PRF-384 PTK, EAPOL-Key MIC), 6-state IEEE 802.11 MAC state machine (`Idle` to `Connected`), and SHA-256 `WMOSFW1\0` firmware loader (`/disk/firmware/wmos-wifi-ref.fw`). | **Proprietary RF microcode blobs are not bundled.** Consumer PCIe Wi-Fi chipsets require closed-source vendor firmware (`.ucode`, `.pnvm`, `rtw*.bin`) that cannot be redistributed inside WMOS under open terms. Use RJ45 wired Ethernet on bare-metal PCs, or provision OEM-licensed firmware into `/disk/firmware/`. | [kernel/src/drivers/wifi.rs](../kernel/src/drivers/wifi.rs), [kernel/src/installer.rs](../kernel/src/installer.rs) |
| **Intel `iwlwifi` (AX200 to AX211 / AC9260 / AC8265), Realtek `rtw88`/`rtw89` & WPA3-SAE** | Tier 3 (GA M4 `v43.0.0`) | Hardware register transport matrix for Intel AX200/AX201/AX210/AX211/AC9260/AC8265 and Realtek `rtw88`/`rtw89` families plus WPA3-SAE Dragonfly handshake integrated in Milestone 4 (`v43.0.0`). | Same vendor binary firmware boundary applies for physical RF transmission. | [kernel/src/drivers/wifi.rs](../kernel/src/drivers/wifi.rs) (M4 expansion) |
| **USB Bluetooth HCI & BLE** | Tier 3 | Probes USB Bluetooth HCI adapters on xHCI (`class=0xE0, subclass=0x01, protocol=0x01`). Implements Bluetooth Core Spec v5.x HCI command framing (`HCI_Reset` `0x0C03`, `HCI_Read_BD_ADDR` `0x1009`, `HCI_LE_Set_Scan_Enable` `0x200C`) and `HCI_LE_Advertising_Report` (`0x3E/0x02`) BLE beacon decoding. L2CAP, HID, and A2DP profile frameworks integrate in Milestone 4 (`v43.0.0`). | Requires standard USB HCI dongle or internal xHCI-attached Bluetooth radio. | [kernel/src/drivers/bt.rs](../kernel/src/drivers/bt.rs) |

### 5.3 Kernel network protocol stack (hardware-independent)

All wired NICs share the same pure-Rust `#![no_std]` network stack:

- **IPv4 and TCP**: DHCP, ARP, ICMP, UDP, RFC-1035 DNS, RFC 5681 congestion control, RFC 7323 Window Scale, RFC 2018 SACK, 16-segment out-of-order reassembly, and 32-slot non-blocking `AF_INET` socket table ([kernel/src/net/tcp.rs](../kernel/src/net/tcp.rs), [kernel/src/net/sock.rs](../kernel/src/net/sock.rs)).
- **IPv6**: RFC 8200 (`EtherType 0x86DD`), ICMPv6 (`58`), RFC 4861 NDP/SLAAC EUI-64, and 32-entry NDP cache ([kernel/src/net/ipv6.rs](../kernel/src/net/ipv6.rs)).
- **TLS 1.3 and HTTP/2**: RFC 8446 TLS 1.3 (`X25519`, `ChaCha20-Poly1305`, `AES-128-GCM`, RSA-2048/4096, NIST P-256 ECDSA, Ed25519) with 112+ Mozilla NSS Root CAs and CRL enforcement; RFC 7540 HTTP/2 binary framing, RFC 7541 HPACK static codec, and HTTP/HTTPS `CONNECT` proxy ([kernel/src/net/tls.rs](../kernel/src/net/tls.rs), [kernel/src/net/http2.rs](../kernel/src/net/http2.rs), [kernel/src/crypto/ca.rs](../kernel/src/crypto/ca.rs)).
- **WireGuard VPN (`wg0`)**: UDP `51820`, RFC 7693 BLAKE2s-256/128, `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s`, Type 4 ChaCha20-Poly1305 transport, and 64-bit sliding anti-replay window ([kernel/src/net/wireguard.rs](../kernel/src/net/wireguard.rs)).

---

## 6. Input, audio, security, and platform peripherals

| Peripheral | Tier | Hardware interface / constants | Verified capabilities | Source file |
| :--- | :--- | :--- | :--- | :--- |
| **PS/2 Keyboard and Mouse** | Tier 1 / Tier 2 | 8042 controller (`0x60`/`0x64`), IRQ1 (keyboard) and IRQ12 (mouse) | Standard PC keyboards and built-in laptop PS/2 touchpads. CI-verified across all x86_64 stages. | [kernel/src/drivers/ps2.rs](../kernel/src/drivers/ps2.rs), [kernel/src/drivers/keyboard.rs](../kernel/src/drivers/keyboard.rs), [kernel/src/drivers/mouse.rs](../kernel/src/drivers/mouse.rs) |
| **xHCI USB 3.0 HID Keyboard and Mouse** | Tier 1 / Tier 2 | PCI `class=0x0C, subclass=0x03, prog_if=0x30` (MMIO `0xFFFF_B008_0000_0000`) | Boot Protocol Keyboard and Mouse Interrupt IN Transfer Rings across Low (1.5 Mbps), Full (12 Mbps), High (480 Mbps), Super (5 Gbps), and Super+ (10 Gbps) ports. CI-verified in Stage 6. Legacy EHCI/UHCI-only motherboards require BIOS Legacy USB PS/2 Emulation. | [kernel/src/drivers/xhci.rs](../kernel/src/drivers/xhci.rs) |
| **I2C-HID Touchpad & UVC Camera** | Tier 3 (GA M4 `v43.0.0`) | I2C-HID multi-touch descriptor framework and USB Video Class (`0x0E`) capture pipeline | Multi-touch gesture decoding and UVC frame capture integrated in Milestone 4 (`v43.0.0`). `xhci.rs` already enumerates USB Video class `0x0E` devices in `lsusb`. | [kernel/src/drivers/xhci.rs](../kernel/src/drivers/xhci.rs) (M4 expansion) |
| **Intel HD Audio** | Tier 1 / Tier 2 | PCI `class=0x04, subclass=0x03` (MMIO `0xFFFF_B009_0000_0000`) | CORB/RIRB verb transport, AFG/DAC/Pin discovery, 48 kHz 16-bit stereo BDL DMA (`4 * 4 KiB` pages), timer-driven continuous streaming DMA, and 4-channel saturating software PCM mixer (`[MixChannel; 4]`). CI-verified with QEMU `intel-hda` + `hda-duplex`. | [kernel/src/drivers/audio.rs](../kernel/src/drivers/audio.rs) |
| **AC97 PCI Audio** | Tier 2 | PCI `class=0x04, subclass=0x01` | Fallback audio backend (`AudioBackend::Ac97`, 48 kHz stereo PCM buffer path) when no Intel HDA controller is present. | [kernel/src/drivers/audio.rs](../kernel/src/drivers/audio.rs) |
| **ACPI FADT, MADT, CPUID Power & EC** | Tier 1 / Tier 2 | RSDP/RSDT/XSDT mapped transiently via `0xFFFF_B007_0000_0000`; CPUID `0x06` & `0x16` | Parses MADT (`"APIC"`) for SMP/IOAPIC, FADT (`"FACP"`) `PM1a_CNT_BLK`/`RESET_REG`, and DSDT `_S5` for bare-metal soft power-off and reboot. Reads DTS/Turbo/HWP and base/max MHz with `perf`/`balanced`/`eco` profiles. ACPI Embedded Controller (EC) battery/thermal telemetry integrates in Milestone 4 (`v43.0.0`). | [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs), [kernel/src/arch/power.rs](../kernel/src/arch/power.rs) |
| **TPM 2.0 (TIS / CRB) and vTPM** | Tier 1 / Tier 2 | TCG PC Client Locality 0 MMIO `0xFED4_0000` (mapped `0xFFFF_B00B_0000_0000`) | Probes hardware TPM 2.0 or `swtpm` over TIS FIFO and CRB (`TPM2_Startup` `0x0144`, `TPM2_GetRandom` `0x017B`, `TPM2_PCR_Read` `0x017E`, `TPM2_PCR_Extend` `0x0182`, `TPM_ALG_SHA256` `0x000B`). Falls back seamlessly to in-kernel 24-PCR `vtpm-sha256` with RFC 8032 Ed25519 attestation quotes (`WMOS-TPM2-QUOTE1`). | [kernel/src/drivers/tpm2.rs](../kernel/src/drivers/tpm2.rs) |
| **Dual UART (COM1 / COM2)** | Tier 1 / Tier 2 | Legacy ISA `0x3F8` (COM1) and `0x2F8` (COM2, `115200 8N1`) | COM1 streams kernel diagnostics and feeds the 16 KiB lock-free crash black-box ring buffer. COM2 connects external MCUs (such as ESP32-S3 via CP2102/CH340G USB-TTL; see [docs/HARDWARE_KIT.md](HARDWARE_KIT.md)). | [kernel/src/arch/serial.rs](../kernel/src/arch/serial.rs), [kernel/src/arch/crash.rs](../kernel/src/arch/crash.rs) |

---

## 7. Hardware readiness verification commands

Run these commands inside the WMOS shell (`wmos>`) before deploying on new bare-metal PCs, servers, or virtual machines:

```text
hwcheck                  # 6-point bare-metal audit (CPU/SMP, RAM, GOP, Storage, USB HID, NIC + Wi-Fi note)
lscpu                    # CPUID hardening flags, ACPI MADT cores, per-core APIC/IPI/work-stealing counters
lspci                    # Enumerate all PCIe devices with Vendor:Device IDs and class codes
lsusb                    # Inspect xHCI controller version, speeds, HID report counts, and USB MSC drives
blktest ahci             # Live DMA read/verify test on AHCI SATA controller
blktest nvme             # Live DMA read/verify test on NVMe 1.4 controller
blktest virtio           # Live DMA read/verify test on VirtIO 1.0 Block controller
blktest usb              # Live BOT/SCSI read/verify test on USB 3.0 Mass Storage drive
gpu info                 # Inspect VirtIO-GPU 2D scanout, cursor queue, and Virgl 3D capability bit
audio info               # Inspect Intel HDA / AC97 codec ID, DAC/Pin NIDs, and sample rate
audio mixtest            # Self-test 4-channel 48 kHz 16-bit saturating PCM software mixer
tpm                      # Inspect TPM 2.0 TIS/CRB or vTPM backend, 24 SHA-256 PCRs, and Ed25519 quote
acpi                     # Display parsed ACPI MADT and FADT PM1a/_S5/RESET_REG descriptors
power                    # Inspect CPUID 0x06/0x16 thermal/HWP telemetry and active power profile
```

For step-by-step USB flashing and bare-metal disk installation, see [docs/PC_INSTALL_GUIDE.md](PC_INSTALL_GUIDE.md). For Android mobile deployment, see [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md).
