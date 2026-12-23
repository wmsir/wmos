# WMOS Third-Party Notices and Software Bill of Materials (SBOM)

This document lists every open-source and third-party software component compiled, linked, or bundled into WMOS Commercial GA 1.0 (`v45.0.0`) disk images (`dist/wmos.img`, `dist/wmos.iso`, `dist/wmos.qcow2`, `dist/wmos.vmdk`, `dist/wmos.vhd`, `dist/wmos-aarch64.bin`, and `dist/WMOS-Launcher.apk`).

Every entry below is verified directly against [scripts/build-images.sh](../scripts/build-images.sh), [kernel/Cargo.toml](../kernel/Cargo.toml), [kernel/Cargo.lock](../kernel/Cargo.lock), [kernel-aarch64/Cargo.toml](../kernel-aarch64/Cargo.toml), and [.github/workflows/build.yml](../.github/workflows/build.yml).

---

## 1. First-party WMOS components

The WMOS microkernels, userland SDK, host companion utilities, and Android launcher are original first-party software copyrighted by FWPT.CN (`wmsir`).

| Component | Path | Implementation | License |
| :--- | :--- | :--- | :--- |
| **`wmos-kernel` (`x86_64`)** | [kernel/](../kernel/) | Original Rust Stable (`#![no_std]`, `edition = "2021"`). Uses only the `limine` boot protocol crate (`0.5.0`) and its transitive `bitflags` (`2.13.2`) crate. Zero C code, zero GPL/LGPL code in Ring 0. | Dual-licensed: [LICENSE](../LICENSE) (`PolyForm-Noncommercial-1.0.0`) or [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md) |
| **`wmos-kernel-aarch64` (`aarch64`)** | [kernel-aarch64/](../kernel-aarch64/) | 100% original Rust Stable (`#![no_std]`, zero external crates). | Dual-licensed: [LICENSE](../LICENSE) or [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md) |
| **WMOS C99 SDK & wrappers** | [user/](../user/) | Original `crt0.S`, `libwmos.c`, 19 SDK headers under `user/sdk/include/`, Ring-3 demos, and wrapper entrypoints (`wmos_qjs.c`, `wmos_mp4dec.c`, `wmos_mp3dec.c`, `wmos_ffdec.c`). | Dual-licensed: [LICENSE](../LICENSE) or [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md) |
| **Android Launcher & Host Tools** | [android/wmos-launcher/](../android/wmos-launcher/), [tools/](../tools/) | Original Java/Android SDK launcher (`WMOS-Launcher.apk`), Python 3 stdlib tools (`wmos_secureboot_sign.py`, `wmos_agent_sdk.py`, `wmos_chat_relay.py`, `wmos_superdevice.py`, `wmos_cloud_sync.py`), and PowerShell USB flasher (`wmos_flash_usb.ps1`). | Dual-licensed: [LICENSE](../LICENSE) or [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md) |

---

## 2. Shipped third-party Software Bill of Materials (SBOM)

The table below covers every third-party component present in distributed WMOS binary artifacts.

| Component | Version / Ref | Upstream Source | SPDX License | Execution Layer / Isolation | Shipped Image Path(s) |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Limine Bootloader** | `v10.x-binary` | `https://github.com/limine-bootloader/limine.git` | `BSD-2-Clause` | Pre-kernel firmware bootloader | `/boot/limine/limine-bios.sys`, `limine-bios-cd.bin`, `limine-uefi-cd.bin`, `/EFI/BOOT/BOOTX64.EFI`, `/EFI/BOOT/BOOTIA32.EFI` |
| **`limine` Rust crate** | `0.5.0` | `https://crates.io/crates/limine` | `MIT OR Apache-2.0` | Ring-0 static Rust crate (`wmos-kernel` only) | Compiled into `/boot/wmos-kernel` |
| **`bitflags` Rust crate** | `2.13.2` | `https://crates.io/crates/bitflags` | `MIT OR Apache-2.0` | Ring-0 static Rust crate (transitive via `limine`) | Compiled into `/boot/wmos-kernel` |
| **musl libc** | `v1.2.5` | `https://github.com/kraj/musl.git` (mirror of `https://musl.libc.org/`) | `MIT` | Ring-3 static C library (`x86-64-v1` SSE2-only) | Statically linked into Ring-3 ELF64 binaries under `/bin/` and `/plugins/` |
| **Fabrice Bellard QuickJS** | `master` (ES2023) | `https://github.com/bellard/quickjs.git` | `MIT` | Isolated Ring-3 ELF64 process | `/bin/qjs.elf` |
| **TinyCC (`tcc`)** | `mob` | `https://github.com/TinyCC/tinycc.git` | `LGPL-2.1-or-later` | Isolated Ring-3 ELF64 compiler & runtime library | `/bin/tcc.elf`, `/sdk/libtcc1.a`, `/sdk/include/stdarg.h` |
| **h264bsd** | `master` | `https://github.com/oneam/h264bsd.git` | `BSD-3-Clause` / `Apache-2.0` | Isolated Ring-3 ELF64 process | `/bin/h264dec.elf` |
| **minimp3** | `master` | `https://github.com/lieff/minimp3.git` | `CC0-1.0` | Isolated Ring-3 ELF64 process | `/bin/mp3dec.elf` |
| **FFmpeg Codec Plugin** | `n7.1` | `https://github.com/FFmpeg/FFmpeg.git` | `LGPL-2.1-or-later` (default build; see Section 3.1) | Optional isolated Ring-3 ELF64 plugin process | `/plugins/wmos_ffdec.elf` (installed by user into `/disk/lib/codecs/wmos_ffdec.elf`) |
| **DejaVu Sans** (primary) | Host `fonts-dejavu-core` | `https://dejavu-fonts.github.io/` | Bitstream Vera / DejaVu License (permissive) | Read-only data asset | `/fonts/system.ttf` |
| **Liberation Sans / FreeSans** (fallback only) | Host font fallback | `https://github.com/liberationfonts/liberation-fonts` / GNU FreeFont | `OFL-1.1` (Liberation) or `GPL-3.0-or-later WITH Font-exception-2.0` (FreeSans) | Read-only data asset (used only if `DejaVuSans.ttf` is absent on build host) | `/fonts/system.ttf` |
| **Mozilla NSS Root CA Certificates** | Host `ca-certificates` | `https://hg.mozilla.org/releases/mozilla-release/` (`certdata.txt` via Ubuntu `ca-certificates`) | `MPL-2.0` | Read-only data asset (SHA-256 trust index and PEM subset) | `/certs/roots.idx`, `/certs/roots.pem` |

---

## 3. Architectural license boundaries and OEM compliance guidance

WMOS separates copyleft or weak-copyleft userland tools from the Ring-0 microkernel through strict hardware memory isolation and POSIX process boundaries.

### 3.1 FFmpeg Ring-3 codec plugin (`wmos_ffdec.elf`)

1. **Exact build configuration**: In [scripts/build-images.sh](../scripts/build-images.sh), FFmpeg `n7.1` is configured with `--disable-everything`, `--disable-programs`, `--disable-asm`, and an explicit decode-only allowlist (`libavformat`, `libavcodec`, `libswscale`, `libswresample`, `libavutil`). Neither `--enable-gpl` nor `--enable-nonfree` is passed. Under these flags, the resulting FFmpeg libraries are licensed under **LGPL-2.1-or-later** (`https://spdx.org/licenses/LGPL-2.1-or-later.html`). If a downstream integrator enables GPL encoders/filters (`--enable-gpl`), the resulting `wmos_ffdec.elf` binary becomes subject to **GPL-2.0-or-later** (or **GPL-3.0-or-later** with `--enable-version3`).
2. **Strict Ring-3 process isolation boundary**:
   - `wmos-kernel` and `wmos-kernel-aarch64` contain **zero** FFmpeg source code, headers, or static symbols.
   - `wmos_ffdec.elf` executes exclusively in unprivileged Ring-3 user space with its own isolated CR3 page table (`UserAddressSpace`).
   - The kernel media manager ([kernel/src/gfx/codec.rs](../kernel/src/gfx/codec.rs)) spawns `/disk/lib/codecs/wmos_ffdec.elf` as an independent child process using standard command-line arguments (`--version`, `--codecs`, `--probe`, `--decode`) and exchanges decoded RGB24 video frames and 16-bit PCM audio through a plain `WMV2` file format.
   - This separation keeps the WMOS kernel and GUI strictly outside the derivative-work scope of LGPL/GPL under standard process-boundary separation.
3. **Commercial OEM redistribution options for LGPL-2.1 compliance**:
   - **Option A (Recommended for closed appliances)**: Omit `/plugins/wmos_ffdec.elf` from the factory image. Out-of-the-box playback still supports H.264 Baseline MP4 (`h264dec.elf`), MP3 (`mp3dec.elf`), MJPEG AVI/MP4, WAV, GIF, JPEG, PNG, BMP, TGA, and PPM. End users can install `wmos_ffdec.elf` on demand via `codec pull <url>` or `codec install-file`.
   - **Option B (Bundled plugin with LGPL-2.1 Section 6 compliance)**: Retain `/plugins/wmos_ffdec.elf` in the image and distribute (a) a copy of the LGPL-2.1 license text, (b) the corresponding FFmpeg `n7.1` source archive or written offer, and (c) the `user/wmos_ffdec.c` wrapper source (or relinkable object files) plus [scripts/build-images.sh](../scripts/build-images.sh) so recipients can rebuild and replace `/disk/plugins/wmos_ffdec.elf` with a modified FFmpeg build.
4. **Multimedia patent notice**: Open-source software licenses for FFmpeg and `h264bsd` do not grant third-party patent licenses for patented video or audio standards (including H.264/AVC, H.265/HEVC, and AAC). Commercial distributors shipping media decoders into jurisdictions where software/codec patents apply must evaluate patent licensing obligations independently or strip restricted decoders from the `--enable-decoder=` list in [scripts/build-images.sh](../scripts/build-images.sh).

### 3.2 TinyCC (`tcc.elf` and `libtcc1.a`)

1. **Isolation**: `/disk/bin/tcc.elf` runs exclusively as an isolated Ring-3 compiler executable spawned by [kernel/src/user/cc.rs](../kernel/src/user/cc.rs). Neither `tcc` nor `libtcc1.a` is ever linked into `wmos-kernel`.
2. **Compliance**: TinyCC is distributed under **LGPL-2.1-or-later** (`https://spdx.org/licenses/LGPL-2.1-or-later.html`). Commercial distributors shipping `/bin/tcc.elf` and `/sdk/libtcc1.a` must include the LGPL-2.1 license text, preserve TinyCC copyright notices, and provide corresponding source access for the exact `TinyCC/tinycc` `mob` revision built in [scripts/build-images.sh](../scripts/build-images.sh). C programs compiled by end users with `tcc.elf` link against `/sdk/libtcc1.a` under TinyCC's runtime exception and are not forced under LGPL.
3. **Minimal appliance stripping**: Appliances that do not require on-device C99 compilation may omit `/bin/tcc.elf` and `/sdk/` without affecting kernel boot or desktop operation.

### 3.3 Permissive components (Limine, QuickJS, musl, h264bsd, minimp3, Rust crates)

- **Limine (`BSD-2-Clause`)**: Retain upstream copyright notices and BSD-2-Clause disclaimer in binary distributions (`https://spdx.org/licenses/BSD-2-Clause.html`).
- **QuickJS (`MIT`)**: Retain Fabrice Bellard and Charlie Gordon copyright notices and MIT license terms (`https://spdx.org/licenses/MIT.html`).
- **musl libc (`MIT`)**: Retain Rich Felker and musl contributors copyright notice (`COPYRIGHT`) and MIT license terms (`https://spdx.org/licenses/MIT.html`).
- **h264bsd (`BSD-3-Clause` / `Apache-2.0`)**: Retain copyright notices from Google Inc., Hantro Products Oy, and `oneam/h264bsd` (`https://spdx.org/licenses/BSD-3-Clause.html`, `https://spdx.org/licenses/Apache-2.0.html`).
- **minimp3 (`CC0-1.0`)**: Dedicated to the public domain under CC0 1.0 Universal (`https://spdx.org/licenses/CC0-1.0.html`). Attribution to `lieff/minimp3` is provided here as a courtesy.
- **`limine` (`0.5.0`) and `bitflags` (`2.13.2`) Rust crates**: Dual-licensed under `MIT OR Apache-2.0` (`https://spdx.org/licenses/Apache-2.0.html`). Retain copyright notices in documentation accompanying binary distributions.

### 3.4 Fonts and root CA certificates

- **DejaVu Sans (`/fonts/system.ttf`)**: GitHub Actions installs `fonts-dejavu-core` ([.github/workflows/build.yml](../.github/workflows/build.yml)), so official builds always bundle `DejaVuSans.ttf`. The DejaVu / Bitstream Vera license permits free commercial redistribution and modification provided copyright notices are preserved and modified fonts do not reuse the reserved Bitstream Vera or DejaVu names. If building locally on a host lacking `DejaVuSans.ttf`, verify which fallback font [scripts/build-images.sh](../scripts/build-images.sh) copied (`LiberationSans-Regular.ttf` uses `OFL-1.1`; `FreeSans.ttf` uses `GPL-3.0-or-later WITH Font-exception-2.0`).
- **Mozilla NSS Root CA Certificates (`/certs/roots.idx`, `/certs/roots.pem`)**: Derived from Mozilla NSS `certdata.txt` packaged by Debian/Ubuntu `ca-certificates` under **MPL-2.0** (`https://spdx.org/licenses/MPL-2.0.html`). MPL-2.0 is file-scoped; bundling the certificate index and PEM data does not extend copyleft to WMOS kernel or userland source files. Keep Mozilla NSS source availability information in distribution notices.

### 3.5 Optical Photography Wallpapers & Media Assets (`kernel/assets/`, `v65.0.0`)

All bundled desktop wallpapers, album covers, and sample photographs in `kernel/assets/` (and derived `/disk/Media/photo_pro.webp`, `/disk/Media/prog_photo.jpg`) are mastered from **CC0 1.0 Universal** or **NASA Public Domain** optical photography with zero copyleft or commercial distribution restrictions:

| Asset Path | Derived Resolution | Upstream Source | License |
| :--- | :--- | :--- | :--- |
| `kernel/assets/sequoia_4k.jpg` & `arm64_sequoia_640x480.jpg` | `3840×2160` / `640×480` | Wikimedia Commons `File:Milky Way Lake Mountains (Unsplash).jpg` (`7360×4912`) | `CC0-1.0` |
| `kernel/assets/sonoma_horizon.jpg` & `album_sequoia_nocturne.jpg` | `1920×1080` / `640×640` | Wikimedia Commons `File:Sunset over Yosemite (Unsplash).jpg` (`5184×3456`) | `CC0-1.0` |
| `kernel/assets/aurora_borealis.jpg` | `1920×1080` | Wikimedia Commons `File:Lofoten, Norway (Unsplash).jpg` (`5059×3373`) | `CC0-1.0` |
| `kernel/assets/ocean_pacific.jpg` & `ocean_wave.gif` | `1920×1080` / `640×360` | Wikimedia Commons `File:BlackSandBeach(byJEWaider).jpg` (`5840×3899`) | `CC0-1.0` |
| `kernel/assets/cupertino_alpine.jpg` & `cupertino_photo.png` | `1920×1080` / `640×360` | Wikimedia Commons `File:Spring. Lake Tekapo. NZ. (49962004662).jpg` (`3799×2370`) | `CC0-1.0` |
| `kernel/assets/ios18_silk.jpg` | `1920×1200` | NASA / ESA / CSA / STScI James Webb Space Telescope Carina Nebula ("Cosmic Cliffs") | `Public Domain` (NASA) |

---

## 4. Build-time and verification host tools (not shipped in WMOS images)

The following tools run solely on the developer or GitHub Actions Ubuntu host during image creation ([scripts/build-images.sh](../scripts/build-images.sh)), APK packaging ([android/wmos-launcher/scripts/build-apk.sh](../android/wmos-launcher/scripts/build-apk.sh)), and QEMU testing ([scripts/verify-qemu.sh](../scripts/verify-qemu.sh)). They are not linked into `wmos-kernel` and are not redistributed inside `wmos.img` or `wmos.iso`.

| Host tool / package | Role in CI / build pipeline |
| :--- | :--- |
| Rust Stable toolchain (`rustc`, `cargo`) | Compiles `wmos-kernel` (`x86_64-unknown-none`) and `wmos-kernel-aarch64` (`aarch64-unknown-none`). |
| GNU `gcc`, `binutils`, `aarch64-linux-gnu-objcopy`, `make` | Cross-compiles Ring-3 ELFs, inspects ISA via `objdump`, and extracts flat ARM64 image `wmos-aarch64.bin`. |
| `xorriso`, `mtools`, `gdisk` (`sgdisk`), `qemu-utils` (`qemu-img`) | Generates hybrid BIOS/UEFI `wmos.iso`, GPT/FAT32 `wmos.img`, and `qcow2`/`vmdk`/`vhd` images. |
| `e2fsprogs` (`mkfs.ext4`, `e2fsck`, `debugfs`) | Creates test `ext4` volumes and validates WMOS `ext4`/JBD2 writes with `e2fsck -fn`. |
| `qemu-system-x86`, `qemu-system-arm`, `ovmf` | Runs the 7-stage dual-architecture hardware verification suite. |
| Host `ffmpeg` CLI and `libjpeg-turbo-progs` (`cjpeg`) | Synthesizes synthetic test pattern clips (`testsrc2`, `smptebars`, sine waves) placed in `/Media/` for CI playback verification. |
| `openssl`, `python3` | Generates ephemeral test TLS certificates, extracts CA index, runs Secure Boot MOK signing tests, and drives CI mock servers. |
| Android SDK build-tools (`aapt2`, `javac`, `d8`, `zipalign`, `apksigner`) | Packages and signs `dist/WMOS-Launcher.apk`. |

---

## 5. Regenerating and auditing the SBOM

Run these commands from the repository root to verify Rust crate dependencies and third-party build steps directly against source:

```bash
grep -E '^(name|version) =' kernel/Cargo.lock
grep -E 'git clone|SYS_TTF|ca-certificates' scripts/build-images.sh
cat kernel-aarch64/Cargo.toml
```

For commercial licensing inquiries, OEM BSP escrow, or custom codec-stripped builds, contact the licensor listed in [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md).
