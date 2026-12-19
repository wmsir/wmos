# WMOS Commercial GA 1.0 (`v45.0.0`) Release Certification and Enterprise Deployment Dossier

This dossier certifies the architecture, security posture, verification gates, known engineering boundaries, and deployment procedures for **WMOS Commercial GA 1.0 (`v45.0.0`)**.

> **Integration traceability**: Capabilities from Milestone 1 (`v40.0.0`) through Milestone 3 (`v42.0.0`) link directly to verified source files in this repository. Capabilities marked **GA M4 (`v43.0.0`)**, **GA M5 (`v44.0.0`)**, and **GA M6 (`v45.0.0`)** reflect concurrent Milestone 4 through Milestone 6 integration deliverables completing the `v45.0.0` GA 1.0 release train.

Companion GA documents:

- Hardware compatibility matrix: [docs/HCL.md](HCL.md)
- Open-source SBOM and license compliance: [docs/THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)
- System design specification: [docs/DESIGN.md](DESIGN.md)
- Code-level milestone history: [docs/CHANGELOG.md](CHANGELOG.md)
- Commercial licensing terms: [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md)

---

## 1. Executive summary of Commercial Milestones (`M1` through `M6`)

WMOS GA 1.0 (`v45.0.0`) completes a six-milestone commercial engineering program built on a dual-architecture (`x86_64` and `aarch64`), 100% Rust Stable `#![no_std]` microkernel with zero floating-point operations in Ring 0 and pure `x86-64-v1` (SSE2-only) hardware-isolated Ring-3 userland.

| Milestone | Version | Theme | Key deliverables and verification anchors |
| :--- | :--- | :--- | :--- |
| **M1** | `v40.0.0` | Production Boot, Storage Reliability, WebPKI & FDE | A/B atomic OTA with Limine `default_entry` switch and 3-strike automatic rollback ([kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs)); full Linux `ext4` nested dirs, 512 KiB multi-extent files, `unlink`/`rename`, and JBD2 transactions passing `e2fsck -fn` ([kernel/src/fs/ext4.rs](../kernel/src/fs/ext4.rs)); 112+ Mozilla NSS Root CAs with CRL revocation ([kernel/src/crypto/ca.rs](../kernel/src/crypto/ca.rs)); `WMOSDUMP1` crash minidump + 16 KiB black-box serial buffer ([kernel/src/arch/crash.rs](../kernel/src/arch/crash.rs)); `WMOSFDE1` sector-level ChaCha20-Poly1305 encrypted volume ([kernel/src/drivers/fde.rs](../kernel/src/drivers/fde.rs)). Verified in CI Run `#50485397370`. |
| **M2** | `v41.0.0` | True SMP Concurrency, CoW `fork()`, Pthreads, Signals & Swap | Fine-grained `TicketSpinLock`/`RwSpinLock` + lock-hierarchy deadlock detector + `PerCpuData` + IPI `0xF1` cross-core work stealing ([kernel/src/arch/sync.rs](../kernel/src/arch/sync.rs), [kernel/src/arch/smp.rs](../kernel/src/arch/smp.rs)); PMM frame `AtomicU16` reference counts + hardware `#PF` Copy-on-Write `fork()` ([kernel/src/mem/pmm.rs](../kernel/src/mem/pmm.rs), [user/fork_test.c](../user/fork_test.c)); 64-bucket kernel Futex + `<pthread.h>` ([kernel/src/user/futex.rs](../kernel/src/user/futex.rs), [user/sdk/include/pthread.h](../user/sdk/include/pthread.h)); POSIX `rt_sigaction`/`kill`/`rt_sigreturn` + `PtyPair` ([kernel/src/user/signal.rs](../kernel/src/user/signal.rs)); SHA-256 verified `/disk/swapfile.bin` swap engine + LRU reclaim + OOM scorer ([kernel/src/mem/swap.rs](../kernel/src/mem/swap.rs)); FAT32 multi-cluster directory growth fix ([kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs)). Verified in CI Run `#50491107278`. |
| **M3** | `v42.0.0` | CJK Typography, Modern Networking & Platform Security | Dual-slot CJK TrueType `cmap` Format 12 + 64-bit affine composite glyphs ([kernel/src/gfx/ttf.rs](../kernel/src/gfx/ttf.rs)); dictionary-grade Ziranma Shuangpin, fuzzy pinyin, and self-learning IME ([kernel/src/gfx/ime.rs](../kernel/src/gfx/ime.rs)); 32-slot async `AF_INET` socket table + TCP Window Scale/SACK/16-segment OOO reassembly ([kernel/src/net/sock.rs](../kernel/src/net/sock.rs), [kernel/src/net/tcp.rs](../kernel/src/net/tcp.rs)); IPv6 SLAAC/NDP ([kernel/src/net/ipv6.rs](../kernel/src/net/ipv6.rs)); HTTP/2 HPACK + `CONNECT` proxy ([kernel/src/net/http2.rs](../kernel/src/net/http2.rs)); kernel WireGuard VPN `wg0` ([kernel/src/net/wireguard.rs](../kernel/src/net/wireguard.rs)); TPM 2.0 TIS/CRB + 24-PCR `vtpm-sha256` + Ed25519 Quote ([kernel/src/drivers/tpm2.rs](../kernel/src/drivers/tpm2.rs)); UEFI Secure Boot MOK signing CLI ([tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py)); `CR4.SMAP` + 28-bit KASLR ([kernel/src/arch/cpu.rs](../kernel/src/arch/cpu.rs)); persistent POSIX `chmod`/`chown` audit ([kernel/src/auth/mod.rs](../kernel/src/auth/mod.rs)). |
| **M4** | `v43.0.0` | Hardware Ecosystem & Native ARM64 Graphical Shell (`GA integration`) | DRM/KMS probe for Intel Gen9 to Xe and AMD GCN4 to RDNA3 + EDID 1.4 + PCIe MSI-X + Virgl 3D framework; Intel `iwlwifi` (AX200 to AX211/AC9260/AC8265) and Realtek `rtw88`/`rtw89` hardware transport + WPA3-SAE Dragonfly; Bluetooth L2CAP/HID/A2DP profiles; I2C-HID touchpad gestures, UVC camera, ACPI EC, A/V PTS sync, and mDNS/IPP printing; native `aarch64` VirtIO-GPU-MMIO `640x480` graphical shell. |
| **M5** | `v44.0.0` | Developer Ecosystem, Web Standards & Two-Tier App PKI (`GA integration`) | Browser WebSocket, CSS Flexbox/Grid, and WebGL-subset pipeline; `/proc` and `/sys` pseudo-filesystems + Wayland-compatible compositor bridge; expanded Ring-3 Developer SDK, remote GDB stub, UI Toolkit, and Linux ABI stress coverage; two-tier Ed25519 `.wapp` PKI (Root CA -> Developer Intermediate -> App Signature) and crash-recovery supervision. |
| **M6** | `v45.0.0` | Commercial GA 1.0 Release & Enterprise Fleet (`GA integration`) | Dual-boot GPT installer and graphical Out-of-Box Experience (OOBE); Enterprise MDM and Canary OTA fleet orchestration server; kernel and host fuzz, memory-leak, and soak stress certification suite; Commercial GA 1.0 HCL ([docs/HCL.md](HCL.md)), Legal SBOM ([docs/THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)), and Release Certification Dossier (this document). |

---

## 2. Architecture and security posture summary

WMOS implements defense-in-depth across boot firmware, CPU privilege boundaries, storage encryption, network cryptography, application signing, and fleet management.

### 2.1 Boot chain, measured boot, and atomic OTA recovery

| Control | Implementation mechanism | Verified artifact / command |
| :--- | :--- | :--- |
| **UEFI Secure Boot (MOK)** | PE32/PE32+ Authenticode SHA-256 digest calculation skipping `CheckSum` and `IMAGE_DIRECTORY_ENTRY_SECURITY`, wrapped with `sbsign`/`sbverify`/`openssl` and detached RFC 8032 Ed25519 `.sbsig.json` manifests. Exercised on `limine/BOOTX64.EFI` on every build. | [tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py), [scripts/build-images.sh](../scripts/build-images.sh) |
| **TPM 2.0 measured boot and attestation** | Probes physical TCG PC Client TPM 2.0 or `swtpm` over TIS/CRB MMIO at `0xFED4_0000` (`TPM2_Startup`, `TPM2_GetRandom`, `TPM2_PCR_Read`, `TPM2_PCR_Extend`), with automatic fallback to an in-kernel 24-PCR SHA-256 `vtpm-sha256` bank and RFC 8032 Ed25519 attestation quotes (`WMOS-TPM2-QUOTE1`). | [kernel/src/drivers/tpm2.rs](../kernel/src/drivers/tpm2.rs), `tpm` |
| **A/B atomic OTA with 3-strike rollback** | Downloads payload, `.sha256`, and Ed25519 `.sig`; verifies FIPS 180-4 SHA-256 and RFC 8032 Ed25519 before writing `/disk/ota/wmos-slot-{a,b}.bin`; sets `boot_tries = 3` and `confirmed = false` in `/disk/boot_ab.cfg`; atomically rewrites `/disk/boot/limine/limine.conf` (`default_entry: 1` or `2`). If an updated slot fails to call `sysota confirm` within 3 boots, `apply_boot_watchdog_locked` automatically flips back to the last known-good slot and re-syncs `limine.conf`. | [kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs), `sysota status\|stage\|switch\|confirm\|rollback\|simfail` |
| **Crash black-box and minidump** | Captures `RIP`, `RSP`, `RBP`, `CR2`, `CR3`, `RFLAGS`, up to 8 frame-pointer unwind frames, CMOS RTC timestamp, and the last 4 KiB of the 16 KiB lock-free serial ring buffer to `/disk/crash/last.dmp` (`WMOSDUMP1`), automatically detected on next cold boot. | [kernel/src/arch/crash.rs](../kernel/src/arch/crash.rs), `crash` |

### 2.2 CPU, memory, and privilege isolation

- **Hardware execution guards**: Enables `IA32_EFER.NXE` (non-executable data pages) and `CR4.SMEP` (supervisor execution prevention) on BSP and all AP cores; probes `CR4.SMAP` (with explicit `stac`/`clac` user-copy guards) and `UMIP`; applies 28-bit `KASLR` (`KASLR_BITS = 28`) seeded from `RDTSC`, `CPUID`, `RDRAND`, and CSPRNG; enforces Ring-3 `W^X` and CSPRNG `ASLR` ([kernel/src/arch/cpu.rs](../kernel/src/arch/cpu.rs), [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs)).
- **Ring-3 process and codec isolation**: Userland programs (including QuickJS `qjs.elf`, TinyCC `tcc.elf`, `h264dec.elf`, `mp3dec.elf`, and optional FFmpeg `wmos_ffdec.elf`) run in separate CR3 page tables with hardware PIT 20 ms preemptive scheduling, full `FXSAVE`/`FXRSTOR` SSE context isolation, and syscall quota enforcement (`SandboxPolicy` in [kernel/src/user/elf.rs](../kernel/src/user/elf.rs)).
- **Transparent sector encryption (FDE)**: `WMOSFDE1` encrypts 512-byte sectors on `/disk/fde_vault.img` using PBKDF2-HMAC-SHA256 (`1,024` iterations) and per-sector RFC 8439 ChaCha20-Poly1305 AEAD (`528` bytes sealed per sector) with the sector index bound as AAD to block sector-swap tampering ([kernel/src/drivers/fde.rs](../kernel/src/drivers/fde.rs)).

### 2.3 Cryptography, WebPKI, TCC, and App Store PKI

- **WebPKI Root CA store and CRL**: Extracts all authoritative Mozilla NSS Root CAs from `ca-certificates` into `/disk/certs/roots.idx` and `/disk/certs/roots.pem` (112+ roots verified in CI) alongside 4 compiled-in anchors (`ISRG Root X1`, `DigiCert Global Root G2`, `GTS Root R1`, `GlobalSign Root CA`), custom enterprise roots (`/disk/ca_roots.cfg`), RTC expiry checks, and persistent CRL revocation blocking (`/disk/ca_crl.cfg`) ([kernel/src/crypto/ca.rs](../kernel/src/crypto/ca.rs)).
- **TLS 1.3 and WireGuard VPN**: Pure-Rust RFC 8446 TLS 1.3 supporting RSA-2048/4096 (PKCS#1 v1.5 and RSASSA-PSS-SHA256), NIST P-256 ECDSA-SHA256, and RFC 8032 Ed25519 certificate chains ([kernel/src/net/tls.rs](../kernel/src/net/tls.rs)); pure-Rust kernel WireGuard VPN (`wg0`, `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s`, 64-bit sliding anti-replay window in [kernel/src/net/wireguard.rs](../kernel/src/net/wireguard.rs)).
- **Kernel TCC enforcement, Keychain, and POSIX permissions**:
  - TCC capability checks (`files`, `network`, `audio`, `usb`, `clipboard`, `gui`) persisted in `/disk/tcc.cfg` execute inside the Ring-0 `syscall` dispatch path (`open`, `unlink`, `rename`, `win_open`, `clipboard`) and return `-EACCES (-13)` to unauthorized Ring-3 processes ([kernel/src/auth/keychain.rs](../kernel/src/auth/keychain.rs), [kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs)).
  - System Keychain stores credentials encrypted at rest in `/disk/keychain.enc` using ChaCha20-Poly1305.
  - Multi-user PBKDF2-HMAC-SHA256 authentication (`/disk/users.cfg`), RBAC, lock screen, and persistent POSIX `rwx` permissions (`/disk/perms.cfg`, `chmod`/`chown`) record RTC-stamped entries in the audit log ([kernel/src/auth/mod.rs](../kernel/src/auth/mod.rs)).
- **Two-tier Ed25519 `.wapp` PKI**: Builds on the `WMOSWAPP` Ed25519-signed ELF64/Wasm bundle format ([kernel/src/pkg/wapp.rs](../kernel/src/pkg/wapp.rs)) with Milestone 5 (`v44.0.0`) Root CA -> Developer Intermediate Certificate -> App Signature verification and revocation checks.
- **Enterprise MDM and Canary OTA**: Extends the zero-trust constant-time HMAC-SHA256 `:8080` control plane ([kernel/src/net/httpd.rs](../kernel/src/net/httpd.rs)), hardware-bound offline licensing ([kernel/src/license/mod.rs](../kernel/src/license/mod.rs)), and A/B `sysota` engine ([kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs)) with Milestone 6 (`v45.0.0`) fleet policy enrollment, staged canary rings, and automated rollback orchestration.

---

## 3. Quality assurance and 7-stage dual-architecture CI matrix

Every commit and release tag runs through GitHub Actions ([.github/workflows/build.yml](../.github/workflows/build.yml)), [scripts/build-images.sh](../scripts/build-images.sh), and [scripts/verify-qemu.sh](../scripts/verify-qemu.sh).

### 3.1 Static and build-time quality gates

| Gate | Command / enforcement | Pass criterion |
| :--- | :--- | :--- |
| **Dual-arch Rust Stable compilation** | `(cd kernel && cargo build --release)` and `(cd kernel-aarch64 && cargo build --release)` | `0` errors, `0` warnings, `#![no_std]`, zero `f32`/`f64`, zero nightly attributes |
| **Pure `x86-64-v1` userland ISA check** | `objdump -d` filter in [scripts/build-images.sh](../scripts/build-images.sh) on every Ring-3 `.elf` and `.so` | `0` AVX/AVX2/FMA/BMI/LZCNT/POPCNT/SSE3/SSE4 instructions |
| **Shell LF line-ending hygiene** | LF check on `scripts/*.sh` (`.gitattributes` `*.sh text eol=lf`) | `0` CR (`\r`) bytes across all shell scripts |
| **Python tooling syntax & MOK self-test** | `python3 -m py_compile tools/*.py` and `python3 tools/wmos_secureboot_sign.py --self-test` + live sign/verify of `limine/BOOTX64.EFI` | Exit code `0`, valid Authenticode SHA-256 digest and Ed25519 signature |
| **Host `e2fsck` & `mtools` filesystem audits** | `e2fsck -fn` on guest-mutated `ext4` image; `mtools` verification of FAT32 VFAT LFN, `users.cfg`, `ca_roots.cfg`, `cookies.cfg`, `boot_ab.cfg`, `keychain.enc` | `0` `ext4` filesystem errors; zero plaintext leakage in encrypted vaults |

### 3.2 7-stage dual-architecture QEMU verification matrix

| CI Stage | QEMU target & hardware configuration | Verified scope |
| :--- | :--- | :--- |
| **Stage 1** | `qemu-system-x86_64` Legacy BIOS (`wmos.iso`) | Hybrid BIOS Limine boot, 43+ core kernel boot markers, zero PANIC/EXCEPTION. |
| **Stage 2** | `qemu-system-x86_64` UEFI OVMF Boot #1 (4-core SMP, AHCI + NVMe + `ext4` disk, `e1000`, `intel-hda`, `qemu-xhci`) | SMP 4-core work stealing & lock stats, CoW `fork()`, Pthread/Futex, POSIX signals/PTY, Swap/OOM, CJK TTF & IME, Async Socket/IPv6/HTTP2/WireGuard, TPM 2.0/SMAP/KASLR, A/B `sysota` + 3-strike rollback, `ext4`/JBD2 + `e2fsck -fn`, 112+ Mozilla NSS CAs + CRL, `WMOSDUMP1` crash dump, `WMOSFDE1` FDE, TLS 1.3 (Ed25519/RSA/P-256), QuickJS, TinyCC C99 `make`, `h264dec`/`mp3dec`/`wmos_ffdec`, TCC `-EACCES`, `.wapp`, QQ E2EE, Cloud Sync, IoT Hub (HTTP/DNS/Telnet/MQTT/Modbus/Fleet). |
| **Stage 3** | `qemu-system-x86_64` UEFI OVMF Boot #2 (cold reboot + `hostfwd :18080->:8080`) | Cold-reboot persistence of FAT32 LFN, `users.cfg`, `ca_roots.cfg`, `license.key`, crash dump detection, zero-trust HMAC-SHA256 `:8080` API (`401` deny / HMAC allow), and [tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py) `--smoke-test`. |
| **Stage 4** | `qemu-system-x86_64` Cloud/KVM VirtIO-only (2-core SMP, `virtio-blk`, `virtio-net`, `virtio-gpu-pci`, zero AHCI/e1000) | Cloud VM FAT32 root boot over VirtIO-Blk, DHCP/ICMP over VirtIO-Net, VirtIO-GPU 2D `blit` and Queue 1 hardware `cursor`. |
| **Stage 5** | `qemu-system-x86_64` Native Portrait Mobile (`bochs-display 640x960` UEFI GOP) | Auto-detection of phone form factor (`h > w`), iOS 18 Dynamic Island, SpringBoard, touch soft keyboard, and mobile screenshot capture. |
| **Stage 6 & 6b** | `qemu-system-x86_64` Bare-Metal PC (`qemu-xhci` USB HID Kbd/Mouse, `rtl8139`, blank NVMe disk -> detached cold boot) | Live xHCI USB HID polling, Realtek RTL8139 DHCP/ping, `hwcheck 6/6`, real GPT+FAT32 self-install to blank NVMe (`install nvme --yes`), followed by Stage 6b UEFI cold boot solely from the newly installed NVMe disk and `/disk/wmos-installed.txt` verification. |
| **Stage 7** | `qemu-system-aarch64 -M virt -cpu cortex-a72 -m 128M` (`wmos-aarch64.elf`) | Native ARM64 EL1 boot, PL011 UART, ARM Generic Timer, VirtIO-MMIO bus scan, SHA-256 self-test, interactive `wsh-arm64` commands, and ARM PSCI `SYSTEM_OFF`. |

### 3.3 Independent 4-screen visual QA and M6 fuzz/leak stress certification

- **4-Screen Visual Audit**: Every release generates four live UEFI framebuffer PNG captures (`dist/boot-preview.png` macOS Sequoia, `dist/ipados-preview.png` iPadOS 18 Split View, `dist/ios-preview.png` iOS 18 portrait Dynamic Island, `dist/kiosk-preview.png` Turnkey Kiosk) audited for missing CJK/Latin glyphs, clipped layouts, stale version strings, and compositor artifacts before receiving `VERDICT: SHIP`.
- **Fuzz, Leak, and Soak Stress Certification (`GA M6 v45.0.0`)**: Milestone 6 integrates deterministic kernel/host parser fuzzing (ELF64, X.509/DER, `ext4`/FAT32 metadata, HTTP/2/IPv6/WireGuard frames, `.wapp` manifests), heap/PMM frame-leak balance assertions across repeated process spawn/fork/mmap/swap cycles, and multi-core SMP lock contention soak runs.

---

## 4. Known honest boundaries and post-GA enterprise roadmap

WMOS Commercial GA 1.0 states its technical boundaries transparently so procurement and engineering teams deploy it only where it is fit for purpose.

### 4.1 Known boundaries at GA 1.0 (`v45.0.0`)

1. **Consumer bare-metal PCIe Wi-Fi binary firmware blobs**: WMOS includes PCI Wi-Fi device discovery, IEEE 802.11 MAC/WPA2-PSK/WPA3-SAE cryptographic stacks, and a SHA-256 firmware loader (`/disk/firmware/`), but **does not redistribute closed-source vendor microcode blobs** (`.ucode`, `.pnvm`, `rtw*.bin` from `linux-firmware`). Bare-metal PC deployments without OEM-licensed firmware should connect via RJ45 wired Ethernet (Intel e1000/e1000e or Realtek RTL8168/8111/8169/8125/8139).
2. **Full Chromium / Blink / V8 web ecosystem**: WMOS ships a compact pure-Rust HTML/CSS/Canvas browser paired with hardware-isolated Ring-3 QuickJS ES2023 and WebAssembly 1.0 MVP. It is **not** Google Chromium/Blink/V8 and does not execute unmodified 300+ MiB desktop Linux/Windows/macOS Chromium binaries that require hundreds of glibc, GPU Skia, and desktop daemon interfaces. Complex single-page enterprise SaaS suites requiring full Blink/DOM Level 4 parity should run via remote thin-client / VDI session or wait for the post-GA web runtime roadmap.
3. **Consumer 3D GPU shader acceleration**: Bare-metal Intel, AMD, and NVIDIA GPUs render reliably over UEFI GOP linear framebuffers up to 4K UHD, and KVM guests support VirtIO-GPU 2D Blit/Cursor plus Virgl 3D framework bringup. Native bare-metal OpenGL/Vulkan/DirectX shader compilers for desktop 3D gaming or CAD are outside the GA 1.0 scope.
4. **Consumer UEFI Secure Boot out-of-the-box**: WMOS provides complete MOK/DB Authenticode signing (`tools/wmos_secureboot_sign.py`) for enterprises enrolling their own keys in UEFI firmware. Retail PCs locked solely to the Microsoft UEFI Third-Party CA require disabling Secure Boot or enrolling the enterprise MOK certificate.

### 4.2 Post-GA enterprise roadmap (`v46.0+`)

- **Microsoft UEFI Third-Party CA shim submission**: Signed first-stage `shim` for zero-configuration Secure Boot on retail Windows hardware.
- **Hardware-accelerated Virgl/Vulkan guest graphics**: Full 3D command-stream rendering for Cloud VDI and ARM64/x86_64 hypervisors.
- **ARM64 SMP multi-core desktop parity**: Expanding `kernel-aarch64` from EL1 VirtIO-GPU-MMIO shell to full multi-core desktop and Ring-3 ELF64 parity on Apple Silicon KVM, Raspberry Pi 5, and ARM64 cloud instances.
- **Formal cryptographic and compliance audits**: Independent third-party audit of the pure-Rust TLS 1.3, WireGuard, Ed25519, and FDE implementations toward FIPS 140-3 readiness.

---

## 5. Quick-start deployment checklists

### 5.1 Bare-metal PC USB installation

Full guide: [docs/PC_INSTALL_GUIDE.md](PC_INSTALL_GUIDE.md).

1. Download `wmos.img` and `SHA256SUMS.txt` from the GA release artifacts and verify SHA-256 checksums.
2. Flash a removable USB drive (`>= 128 MiB`) using the built-in safe flasher on Windows:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ListOnly
   powershell -ExecutionPolicy Bypass -File .\tools\wmos_flash_usb.ps1 -ImagePath .\wmos.img
   ```
3. In PC UEFI/BIOS firmware: set storage mode to **AHCI** (disable Intel RST/RAID/VMD) and either disable **Secure Boot** or enroll your MOK certificate signed via [tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py).
4. Boot from the USB drive, open Terminal, and audit hardware before touching the internal disk:
   ```text
   hwcheck
   install list
   dhcp
   ```
5. Back up existing data on the target disk, then run `install nvme --yes` (or `install ahci --yes`), remove the USB drive, run `reboot`, and confirm `/disk/wmos-installed.txt` after cold boot.

### 5.2 Android mobile deployment (zero-root APK and AVF/pKVM)

Full guide: [docs/ANDROID_GUIDE.md](ANDROID_GUIDE.md).

1. **Zero-root x86_64 real-kernel mobile mode (Android 8 to 15)**: Install `dist/WMOS-Launcher.apk`, Termux (F-Droid), and AVNC (or Termux:X11). Run [tools/android/wmos_android_launcher.sh](../tools/android/wmos_android_launcher.sh) with `--download --profile phone` (`640x960` portrait `bochs-display`) and connect to `127.0.0.1:5901` to enter iOS 18 Dynamic Island mode.
2. **Native ARM64 AVF / pKVM mode (Android 13 to 15)**: Extract `dist/wmos-aarch64-avf.tar.gz` (`wmos-aarch64.bin` / `wmos-aarch64.elf`, load address `0x40080000`) and boot via AVF/pKVM or `qemu-system-aarch64 -M virt -cpu cortex-a72 -m 128M -nographic -kernel wmos-aarch64.elf`.

### 5.3 Cloud KVM / AWS / GCP / Alibaba Cloud deployment

1. Select the matching hypervisor disk artifact from the release (`dist/wmos.qcow2` for KVM/OpenStack/Proxmox, `dist/wmos.vmdk` for VMware/ESXi, `dist/wmos.vhd` for Hyper-V/Azure, or raw `dist/wmos.img`).
2. Attach a VirtIO 1.0 Block disk (`0x1AF4:0x1001`/`0x1042`), a VirtIO 1.0 Net interface (`0x1AF4:0x1000`/`0x1041`), optional `virtio-gpu-pci` (`0x1AF4:0x1050`), UEFI OVMF firmware, `>= 256 MiB` RAM, and `2` to `16` vCPUs.
3. Local KVM reference smoke test:
   ```bash
   qemu-system-x86_64 -M q35 -smp 4 -m 512M \
     -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
     -drive if=none,id=vd0,file=dist/wmos.qcow2,format=qcow2 \
     -device virtio-blk-pci,drive=vd0 \
     -netdev user,id=n0,hostfwd=tcp:127.0.0.1:18080-:8080 \
     -device virtio-net-pci,netdev=n0 \
     -device virtio-gpu-pci -serial stdio
   ```
4. Verify boot markers (`[wmos] disk fat32 ok ... bus=virtio-blk`, `[wmos] virtio-net ok`, `[wmos] virtio-gpu ok`), then run `dhcp` and `tpm`.

### 5.4 Enterprise MDM fleet and locked appliance deployment

Reference guides: [docs/APPLIANCE_AND_SANDBOX.md](APPLIANCE_AND_SANDBOX.md) and [docs/COMMERCIAL.md](COMMERCIAL.md).

1. **Provision identity and hardware trust**: Activate the device license (`license activate <WMOS-ENT-...>`), verify TPM 2.0 / vTPM PCR quote (`tpm`), and initialize encrypted storage (`fde init <passphrase>`).
2. **Lock control plane and trust anchors**: Import your enterprise Root CA (`ca add` or `ca load-pem`), pin the Ed25519 OTA signing key (`ota pubkey <64-hex>`, `ota strict on`), and enforce HMAC-SHA256 authentication on `:8080` (`httpd token <secret>`, `httpd auth on`).
3. **Configure appliance role and read-only storage guard**: Select the operational mode (`appliance mode thinclient|router|nas|sandbox|desktop`), lock `/disk/` against runtime tampering (`kiosk ro on`), and validate remote automation with [tools/wmos_agent_sdk.py](../tools/wmos_agent_sdk.py) `--auth-token`.
4. **Canary OTA rollout procedure**: Stage signed updates to Ring 0 canary nodes (`sysota stage <url>` -> `sysota switch` -> `reboot`), validate health telemetry and crash-free boot (`crash`), execute `sysota confirm` (or allow the 3-strike watchdog to roll back automatically on failure), and promote progressively across production rings via the M6 Enterprise MDM Fleet controller.
