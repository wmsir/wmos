#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

KERNEL_BIN="kernel/target/x86_64-unknown-none/release/wmos-kernel"

if [[ ! -f "${KERNEL_BIN}" ]]; then
    echo "ERROR: Kernel binary not found at ${KERNEL_BIN}" >&2
    echo "Run: (cd kernel && cargo build --release)" >&2
    exit 1
fi

if [[ ! -x "limine/limine" ]]; then
    if [[ ! -d "limine/.git" ]]; then
        rm -rf limine
        git clone https://github.com/limine-bootloader/limine.git --branch=v10.x-binary --depth=1 limine
    fi
    make -C limine
fi

mkdir -p dist

# Assemble and link Ring-3 userland ELF64 program (dist/hello.elf)
if [[ ! -f "user/hello.S" ]]; then
    echo "ERROR: user/hello.S not found" >&2
    exit 1
fi
gcc -nostdlib -static -no-pie -Wl,-Ttext=0x400000 -Wl,--build-id=none user/hello.S -o dist/hello.elf

# Build baseline x86-64-v1 (SSE2-only, zero AVX/AVX2/BMI/SSE4) musl 1.2.5 static libc
# so dist/qjs.elf runs on every x86_64 CPU including QEMU qemu64 without #UD on amd64v3 hosts.
BASELINE_CFLAGS="-O2 -march=x86-64 -mtune=generic -msse2 -mfpmath=sse -mno-sse3 -mno-ssse3 -mno-sse4.1 -mno-sse4.2 -mno-avx -mno-avx2 -mno-bmi -mno-bmi2 -mno-fma -mno-popcnt -mno-lzcnt -mno-movbe -fcf-protection=none"
MUSL_PREFIX="${REPO_ROOT}/musl-v1/out"
MUSL_GCC="${MUSL_PREFIX}/bin/musl-gcc"
if [[ ! -x "${MUSL_GCC}" ]]; then
    if [[ ! -f "musl-v1/src/configure" ]]; then
        rm -rf musl-v1
        mkdir -p musl-v1
        git clone https://github.com/kraj/musl.git --branch=v1.2.5 --depth=1 musl-v1/src
    fi
    echo "Building baseline x86-64-v1 musl 1.2.5 static libc -> ${MUSL_PREFIX}"
    (
        cd musl-v1/src
        CFLAGS="${BASELINE_CFLAGS}" ./configure --prefix="${MUSL_PREFIX}" --disable-shared --enable-static
        make -j"$(nproc)"
        make install
    )
fi

# Cross-compile official Fabrice Bellard QuickJS ES2023 engine as static baseline x86-64-v1 musl Ring-3 ELF64 (dist/qjs.elf)
if [[ ! -f "quickjs/quickjs.c" ]]; then
    rm -rf quickjs
    git clone https://github.com/bellard/quickjs.git --depth=1 quickjs
fi
QJS_VER="$(tr -d '\r\n' < quickjs/VERSION 2>/dev/null || echo "2026-wmos")"
echo "Building real QuickJS ES2023 (${QJS_VER}) static x86-64-v1 musl Ring-3 ELF64 -> dist/qjs.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie -fwrapv \
    -D_GNU_SOURCE -DCONFIG_VERSION="\"${QJS_VER}\"" -Iquickjs \
    user/wmos_qjs.c \
    quickjs/quickjs.c \
    quickjs/dtoa.c \
    quickjs/libregexp.c \
    quickjs/libunicode.c \
    quickjs/cutils.c \
    -lm -o dist/qjs.elf
strip --strip-unneeded dist/qjs.elf || true

# Verify dist/qjs.elf contains zero AVX/AVX2/FMA/BMI/LZCNT/SSE3/SSE4 instructions (guarantees x86-64-v1 / qemu64 execution).
# Note: objdump prints `rep bsf` (F3 0F BC) as `tzcnt`; GCC intentionally emits it under -march=x86-64 because it runs as `bsf` on v1 CPUs without #UD.
BAD_INSNS="$(objdump -d --no-show-raw-insn dist/qjs.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_INSNS}" ]]; then
    echo "ERROR: dist/qjs.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/qjs.elf is pure x86-64-v1 (SSE2-only)"
echo "Host smoke-check dist/qjs.elf: $(./dist/qjs.elf --version)"
./dist/qjs.elf -e "console.log('QJS_HOST_OK', Math.sqrt(2).toFixed(6), [1,2,3].map(x=>x*x).join(','), (10n**25n/7n).toString().slice(0,8))"

# Compile Ring-3 POSIX multi-process & pipe IPC test binary (dist/proc_test.elf)
echo "Building Ring-3 POSIX proc/pipe test binary -> dist/proc_test.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/proc_test.c -o dist/proc_test.elf
strip --strip-unneeded dist/proc_test.elf || true
BAD_PROC_INSNS="$(objdump -d --no-show-raw-insn dist/proc_test.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_PROC_INSNS}" ]]; then
    echo "ERROR: dist/proc_test.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_PROC_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/proc_test.elf is pure x86-64-v1 (SSE2-only)"

# Cross-compile real ISO/IEC 14496-10 H.264/AVC Baseline MP4/MOV decoder (h264bsd) -> dist/h264dec.elf
if [[ ! -f "h264bsd/src/h264bsd_decoder.c" ]]; then
    rm -rf h264bsd
    git clone https://github.com/oneam/h264bsd.git --depth=1 h264bsd
fi
echo "Building Ring-3 H.264/AVC MP4 decoder (h264bsd) -> dist/h264dec.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie \
    -Ih264bsd/src \
    user/wmos_mp4dec.c \
    h264bsd/src/*.c \
    -o dist/h264dec.elf
strip --strip-unneeded dist/h264dec.elf || true
BAD_H264_INSNS="$(objdump -d --no-show-raw-insn dist/h264dec.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_H264_INSNS}" ]]; then
    echo "ERROR: dist/h264dec.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_H264_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/h264dec.elf is pure x86-64-v1 (SSE2-only)"

# Generate standards-compliant H.264 MP4, MJPEG MP4, MJPEG+PCM AVI, and WAV PCM sample media via ffmpeg
rm -rf dist/media
mkdir -p dist/media
if command -v ffmpeg >/dev/null 2>&1; then
    echo "Generating standard sample media (H.264 MP4, MJPEG MP4, MJPEG+PCM AVI, WAV PCM) via ffmpeg"
    ffmpeg -loglevel error -y -f lavfi -i testsrc2=duration=2:size=320x180:rate=12 \
        -c:v libx264 -profile:v baseline -level 3.0 -pix_fmt yuv420p -g 12 -bf 0 -preset fast \
        -movflags +faststart dist/media/demo_h264.mp4
    ffmpeg -loglevel error -y -f lavfi -i smptebars=duration=1.5:size=320x180:rate=10 \
        -c:v mjpeg -pix_fmt yuvj420p -q:v 6 -movflags +faststart dist/media/clip_mjpeg.mp4
    ffmpeg -loglevel error -y -f lavfi -i testsrc=duration=1.5:size=240x160:rate=10 \
        -f lavfi -i sine=frequency=523:duration=0.6:sample_rate=22050 \
        -c:v mjpeg -pix_fmt yuvj420p -q:v 6 -c:a pcm_s16le -shortest dist/media/retro_mjpeg.avi
    ffmpeg -loglevel error -y -f lavfi -i sine=frequency=659:duration=0.4:sample_rate=44100 \
        -ac 2 -c:a pcm_s16le dist/media/chime.wav
    echo "Host smoke-check dist/h264dec.elf: $(./dist/h264dec.elf --version)"
    ./dist/h264dec.elf --info dist/media/demo_h264.mp4
    ./dist/h264dec.elf --decode dist/media/demo_h264.mp4 /tmp/wmos_host_h264.wmv1 24
    rm -f /tmp/wmos_host_h264.wmv1
else
    echo "WARNING: ffmpeg not installed; skipping sample MP4/AVI/WAV media generation" >&2
fi

# Build hybrid BIOS + UEFI ISO (dist/wmos.iso)
rm -rf iso_root
mkdir -p iso_root/boot/limine iso_root/EFI/BOOT iso_root/bin

cp "${KERNEL_BIN}" iso_root/boot/wmos-kernel
cp boot/limine.conf iso_root/boot/limine/limine.conf
cp limine/limine-bios.sys limine/limine-bios-cd.bin limine/limine-uefi-cd.bin iso_root/boot/limine/
cp limine/BOOTX64.EFI limine/BOOTIA32.EFI iso_root/EFI/BOOT/
cp dist/hello.elf iso_root/bin/hello.elf
cp dist/qjs.elf iso_root/bin/qjs.elf
cp dist/proc_test.elf iso_root/bin/proc_test.elf
cp dist/h264dec.elf iso_root/bin/h264dec.elf

rm -f dist/wmos.iso
xorriso -as mkisofs \
    -b boot/limine/limine-bios-cd.bin \
    -no-emul-boot -boot-load-size 4 -boot-info-table \
    --efi-boot boot/limine/limine-uefi-cd.bin \
    -efi-boot-part --efi-boot-image --protective-msdos-label \
    iso_root -o dist/wmos.iso

./limine/limine bios-install dist/wmos.iso

# Build bootable 64 MiB GPT FAT32 raw disk image (dist/wmos.img)
rm -f dist/wmos.img
dd if=/dev/zero bs=1M count=0 seek=64 of=dist/wmos.img
sgdisk dist/wmos.img \
    -n 1:2048:4095 -t 1:ef02 \
    -n 2:4096:+60M -t 2:ef00
./limine/limine bios-install dist/wmos.img 1

mformat -i dist/wmos.img@@2M -T 122880 -F ::
mmd -i dist/wmos.img@@2M ::/EFI ::/EFI/BOOT ::/boot ::/boot/limine ::/bin ::/Media
mcopy -i dist/wmos.img@@2M "${KERNEL_BIN}" ::/boot/wmos-kernel
mcopy -i dist/wmos.img@@2M boot/limine.conf ::/boot/limine/limine.conf
mcopy -i dist/wmos.img@@2M limine/limine-bios.sys ::/boot/limine/
mcopy -i dist/wmos.img@@2M limine/BOOTX64.EFI limine/BOOTIA32.EFI ::/EFI/BOOT/
mcopy -i dist/wmos.img@@2M dist/hello.elf ::/bin/hello.elf
mcopy -i dist/wmos.img@@2M dist/qjs.elf ::/bin/qjs.elf
mcopy -i dist/wmos.img@@2M dist/proc_test.elf ::/bin/proc_test.elf
mcopy -i dist/wmos.img@@2M dist/h264dec.elf ::/bin/h264dec.elf
if [[ -f "dist/media/demo_h264.mp4" ]]; then
    mcopy -i dist/wmos.img@@2M dist/media/demo_h264.mp4 ::/Media/demo_h264.mp4
    mcopy -i dist/wmos.img@@2M dist/media/clip_mjpeg.mp4 ::/Media/clip_mjpeg.mp4
    mcopy -i dist/wmos.img@@2M dist/media/retro_mjpeg.avi ::/Media/retro_mjpeg.avi
    mcopy -i dist/wmos.img@@2M dist/media/chime.wav ::/Media/chime.wav
fi

# Convert raw disk image to VM formats
qemu-img convert -f raw -O qcow2 dist/wmos.img dist/wmos.qcow2
qemu-img convert -f raw -O vmdk dist/wmos.img dist/wmos.vmdk
qemu-img convert -f raw -O vpc -o subformat=fixed dist/wmos.img dist/wmos.vhd

# Compute checksums
(
    cd dist
    sha256sum wmos.iso wmos.img wmos.qcow2 wmos.vmdk wmos.vhd > SHA256SUMS.txt
)

ls -lh dist/
