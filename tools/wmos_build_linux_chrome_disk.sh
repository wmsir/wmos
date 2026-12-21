#!/usr/bin/env bash
# WMOS Offline Linux Chrome MicroVM Disk Image Builder
# Builds a standalone offline-bootable Linux x86_64 MicroVM package:
#   - vmlinuz             (Linux x86_64 bzImage kernel)
#   - initramfs.cpio.gz   (minimal initramfs with static ELF /init for PID 1 or wmos-chrome-init)
#   - chrome-rootfs.ext4  (Alpine Chromium or Debian google-chrome-stable + wmos-chrome-guest)
#
# Modes:
#   --mode dry-run                  Validate syntax, check host tools, print layout & paths
#   --mode alpine-chromium          Build lightweight ~260 MB Alpine + Chromium + Noto CJK image (default)
#   --mode debian-chrome            Build ~380 MB Debian + official google-chrome-stable image
#   --build-mini-initramfs <dir>    Compile wmos-chrome-guest & pack a tiny verification initramfs

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
GUEST_SRC="${REPO_ROOT}/tools/wmos_chrome_microvm_guest.c"

MODE="alpine-chromium"
OUT_DIR="${REPO_ROOT}/dist/wmos-linux-chrome"
MINI_INITRAMFS_DIR=""
LOCAL_KERNEL=""
DISPLAY_WIDTH="1024"
DISPLAY_HEIGHT="768"
ROOTFS_MB=""
ALPINE_MIRROR="https://dl-cdn.alpinelinux.org/alpine"
ALPINE_BRANCH="v3.21"
ALPINE_MINIROOTFS_VER="3.21.3"

WMOS_KERNEL_CMDLINE="console=ttyS0,115200 root=/dev/vda rw quiet iomem=relaxed wmos_fb=0xe0000000 wmos_in=0xe1000000"

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Build a standalone, 100% offline-bootable Linux Chrome MicroVM disk bundle for WMOS.

Options:
  --mode <dry-run|alpine-chromium|debian-chrome>
                                  Build mode (default: alpine-chromium)
  --build-mini-initramfs <dir>    Compile wmos-chrome-guest and build minimal initramfs.cpio.gz
  --out-dir <dir>                 Output directory (default: dist/wmos-linux-chrome)
  --kernel <path>                 Use an existing local x86_64 bzImage as vmlinuz
  --width <px>                    MicroVM display width (default: 1024)
  --height <px>                   MicroVM display height (default: 768)
  --rootfs-mb <MB>                Ext4 image size in MiB (default: 768 alpine / 1280 debian)
  --help, -h                      Show this help message

Examples:
  $(basename "$0") --mode dry-run
  $(basename "$0") --build-mini-initramfs /tmp/wmos-mini-initramfs
  $(basename "$0") --mode alpine-chromium --out-dir dist/wmos-linux-chrome
  $(basename "$0") --mode debian-chrome --out-dir dist/wmos-linux-chrome
EOF
}

log_info() {
    printf '[wmos-linux-chrome] %s\n' "$*"
}

log_err() {
    printf '[wmos-linux-chrome] ERROR: %s\n' "$*" >&2
}

require_uint() {
    local name="$1"
    local val="$2"
    if [[ ! "${val}" =~ ^[0-9]+$ ]] || [[ "${val}" -eq 0 ]]; then
        log_err "Invalid integer for ${name}: ${val}"
        exit 1
    fi
}

parse_args() {
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --mode)
                if [[ $# -lt 2 ]]; then
                    log_err "--mode requires an argument"
                    exit 1
                fi
                MODE="$2"
                shift 2
                ;;
            --build-mini-initramfs)
                if [[ $# -lt 2 ]]; then
                    log_err "--build-mini-initramfs requires an output directory"
                    exit 1
                fi
                MINI_INITRAMFS_DIR="$2"
                shift 2
                ;;
            --out-dir)
                if [[ $# -lt 2 ]]; then
                    log_err "--out-dir requires a directory"
                    exit 1
                fi
                OUT_DIR="$2"
                shift 2
                ;;
            --kernel)
                if [[ $# -lt 2 ]]; then
                    log_err "--kernel requires a file path"
                    exit 1
                fi
                LOCAL_KERNEL="$2"
                shift 2
                ;;
            --width)
                if [[ $# -lt 2 ]]; then
                    log_err "--width requires an integer"
                    exit 1
                fi
                DISPLAY_WIDTH="$2"
                shift 2
                ;;
            --height)
                if [[ $# -lt 2 ]]; then
                    log_err "--height requires an integer"
                    exit 1
                fi
                DISPLAY_HEIGHT="$2"
                shift 2
                ;;
            --rootfs-mb)
                if [[ $# -lt 2 ]]; then
                    log_err "--rootfs-mb requires an integer"
                    exit 1
                fi
                ROOTFS_MB="$2"
                shift 2
                ;;
            --help|-h)
                usage
                exit 0
                ;;
            *)
                log_err "Unknown option: $1"
                usage >&2
                exit 1
                ;;
        esac
    done

    require_uint "--width" "${DISPLAY_WIDTH}"
    require_uint "--height" "${DISPLAY_HEIGHT}"
    if [[ -n "${ROOTFS_MB}" ]]; then
        require_uint "--rootfs-mb" "${ROOTFS_MB}"
    fi

    case "${MODE}" in
        dry-run|alpine-chromium|debian-chrome) ;;
        *)
            log_err "Unsupported --mode '${MODE}' (expected dry-run, alpine-chromium, or debian-chrome)"
            exit 1
            ;;
    esac
}

detect_cc() {
    if [[ -n "${WMOS_MUSL_GCC:-}" && -x "${WMOS_MUSL_GCC}" ]]; then
        printf '%s' "${WMOS_MUSL_GCC}"
    elif [[ -x "${REPO_ROOT}/musl-v1/out/bin/musl-gcc" ]]; then
        printf '%s' "${REPO_ROOT}/musl-v1/out/bin/musl-gcc"
    elif command -v musl-gcc >/dev/null 2>&1; then
        printf 'musl-gcc'
    elif command -v x86_64-linux-musl-gcc >/dev/null 2>&1; then
        printf 'x86_64-linux-musl-gcc'
    elif command -v gcc >/dev/null 2>&1; then
        printf 'gcc'
    elif command -v cc >/dev/null 2>&1; then
        printf 'cc'
    else
        printf ''
    fi
}

compile_guest_daemon() {
    local out_bin="$1"
    local cc_bin
    cc_bin="$(detect_cc)"

    if [[ -z "${cc_bin}" ]]; then
        log_err "No C compiler (musl-gcc or gcc) found to compile ${GUEST_SRC}"
        return 1
    fi
    if [[ ! -f "${GUEST_SRC}" ]]; then
        log_err "Guest source not found: ${GUEST_SRC}"
        return 1
    fi

    mkdir -p "$(dirname "${out_bin}")"
    local v1_flags="-march=x86-64 -mtune=generic -msse2 -mno-sse3 -mno-ssse3 -mno-sse4.1 -mno-sse4.2 -mno-avx -mno-avx2 -mno-bmi -mno-bmi2 -mno-fma -mno-popcnt -mno-lzcnt -mno-movbe -fcf-protection=none"
    if "${cc_bin}" -std=c99 -O2 -Wall -Wextra -Werror ${v1_flags} -static -no-pie "${GUEST_SRC}" -o "${out_bin}"; then
        log_info "Compiled static x86-64-v1 guest daemon (${cc_bin}): ${out_bin}"
    else
        log_info "WARNING: static link failed with ${cc_bin}; falling back to dynamic ELF (install musl-gcc for standalone PID 1 initramfs)"
        "${cc_bin}" -std=c99 -O2 -Wall -Wextra -Werror ${v1_flags} "${GUEST_SRC}" -o "${out_bin}"
        log_info "Compiled dynamic guest daemon (${cc_bin}): ${out_bin}"
    fi
}

write_wmos_chrome_init() {
    local init_path="$1"
    local chrome_bin="$2"

    mkdir -p "$(dirname "${init_path}")"
    cat > "${init_path}" <<EOF
#!/bin/sh
# WMOS MicroVM Linux init (wmos-chrome-init)
set -eu

export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

mkdir -p /proc /sys /dev /tmp /mnt/root /var/tmp
mount -t proc proc /proc 2>/dev/null || true
mount -t sysfs sysfs /sys 2>/dev/null || true
mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
mkdir -p /dev/pts /dev/shm /tmp/wmos-xvfb /tmp/wmos-chrome-profile
mount -t devpts devpts /dev/pts 2>/dev/null || true
chmod 1777 /tmp /dev/shm 2>/dev/null || true

# Mount VirtIO-Blk ext4 rootfs (/dev/vda) if present
ROOT_DEV=""
for dev in /dev/vda /dev/vda1 /dev/sda /dev/sda1; do
    if [ -b "\${dev}" ]; then
        ROOT_DEV="\${dev}"
        break
    fi
done

if [ -n "\${ROOT_DEV}" ]; then
    echo "[wmos-chrome-init] mounting \${ROOT_DEV} -> /mnt/root"
    if mount -t ext4 -o rw,noatime "\${ROOT_DEV}" /mnt/root; then
        mkdir -p /mnt/root/proc /mnt/root/sys /mnt/root/dev /mnt/root/tmp
        mount --move /proc /mnt/root/proc 2>/dev/null || true
        mount --move /sys /mnt/root/sys 2>/dev/null || true
        mount --move /dev /mnt/root/dev 2>/dev/null || true
        if [ -x /mnt/root/usr/bin/wmos-chrome-guest ]; then
            exec chroot /mnt/root /usr/bin/wmos-chrome-guest \\
                --fb-dev /dev/mem \\
                --fb-phys 0xe0000000 \\
                --in-phys 0xe1000000 \\
                --width ${DISPLAY_WIDTH} \\
                --height ${DISPLAY_HEIGHT} \\
                --chrome-bin ${chrome_bin}
        fi
    fi
fi

# Fallback: run guest daemon directly from initramfs if rootfs is absent
if [ -x /usr/bin/wmos-chrome-guest ]; then
    echo "[wmos-chrome-init] running initramfs /usr/bin/wmos-chrome-guest"
    exec /usr/bin/wmos-chrome-guest \\
        --fb-dev /dev/mem \\
        --fb-phys 0xe0000000 \\
        --in-phys 0xe1000000 \\
        --width ${DISPLAY_WIDTH} \\
        --height ${DISPLAY_HEIGHT} \\
        --chrome-bin ${chrome_bin}
fi

echo "[wmos-chrome-init] ERROR: /usr/bin/wmos-chrome-guest not found"
exec /bin/sh
EOF
    chmod 0755 "${init_path}"
}

pack_cpio_gz() {
    local root_dir="$1"
    local out_cpio_gz="$2"

    mkdir -p "$(dirname "${out_cpio_gz}")"
    if command -v cpio >/dev/null 2>&1 && command -v gzip >/dev/null 2>&1; then
        (
            cd "${root_dir}"
            find . -print0 | LC_ALL=C sort -z | cpio --null -ov --format=newc 2>/dev/null | gzip -9 > "${out_cpio_gz}"
        )
    elif command -v python3 >/dev/null 2>&1; then
        python3 - "${root_dir}" "${out_cpio_gz}" <<'PYEOF'
import gzip, os, stat, sys

root_dir = sys.argv[1]
out_path = sys.argv[2]

def pad4(n):
    return (4 - (n % 4)) % 4

entries = ["."]
for dirpath, dirnames, filenames in os.walk(root_dir):
    dirnames.sort()
    filenames.sort()
    rel_dir = os.path.relpath(dirpath, root_dir)
    for name in dirnames + filenames:
        rel = name if rel_dir == "." else os.path.join(rel_dir, name)
        entries.append(rel.replace("\\", "/"))

with gzip.open(out_path, "wb") as gz:
    ino = 1
    for rel in entries:
        full = root_dir if rel == "." else os.path.join(root_dir, rel)
        st = os.lstat(full)
        is_dir = stat.S_ISDIR(st.st_mode)
        mode = 0o040755 if is_dir else (0o100755 if (st.st_mode & 0o111) else 0o100644)
        data = b""
        if not is_dir and stat.S_ISREG(st.st_mode):
            with open(full, "rb") as f:
                data = f.read()
        name_bytes = rel.encode("utf-8") + b"\x00"
        header = (
            "070701"
            f"{ino:08x}{mode:08x}{0:08x}{0:08x}"
            f"{(2 if is_dir else 1):08x}{int(st.st_mtime):08x}"
            f"{len(data):08x}{0:08x}{0:08x}{0:08x}{0:08x}"
            f"{len(name_bytes):08x}{0:08x}"
        ).encode("ascii")
        ino += 1
        gz.write(header)
        gz.write(name_bytes)
        gz.write(b"\x00" * pad4(len(header) + len(name_bytes)))
        if data:
            gz.write(data)
            gz.write(b"\x00" * pad4(len(data)))
    trailer = b"TRAILER!!!\x00"
    hdr = (
        "070701"
        f"{0:08x}{0:08x}{0:08x}{0:08x}"
        f"{1:08x}{0:08x}{0:08x}{0:08x}{0:08x}{0:08x}{0:08x}"
        f"{len(trailer):08x}{0:08x}"
    ).encode("ascii")
    gz.write(hdr)
    gz.write(trailer)
    gz.write(b"\x00" * pad4(len(hdr) + len(trailer)))
PYEOF
    else
        log_err "Neither cpio+gzip nor python3 is available to build ${out_cpio_gz}"
        return 1
    fi
}

build_mini_initramfs() {
    local target_dir="$1"
    local rootfs="${target_dir}/rootfs"
    local out_cpio="${target_dir}/initramfs.cpio.gz"

    rm -rf "${rootfs}"
    mkdir -p "${rootfs}/bin" "${rootfs}/sbin" "${rootfs}/usr/bin" \
             "${rootfs}/proc" "${rootfs}/sys" "${rootfs}/dev" \
             "${rootfs}/tmp" "${rootfs}/mnt/root"

    compile_guest_daemon "${rootfs}/usr/bin/wmos-chrome-guest"
    cp "${rootfs}/usr/bin/wmos-chrome-guest" "${rootfs}/init"
    chmod 0755 "${rootfs}/init" "${rootfs}/usr/bin/wmos-chrome-guest"
    pack_cpio_gz "${rootfs}" "${out_cpio}"

    local bytes
    bytes="$(wc -c < "${out_cpio}" | tr -d ' ')"
    log_info "Built minimal verification initramfs: ${out_cpio} (${bytes} bytes)"
}

download_file() {
    local url="$1"
    local dest="$2"
    mkdir -p "$(dirname "${dest}")"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 "${url}" -o "${dest}"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "${dest}" "${url}"
    else
        log_err "Neither curl nor wget is installed"
        return 1
    fi
}

create_ext4_from_dir() {
    local root_dir="$1"
    local out_img="$2"
    local size_mb="$3"

    mkdir -p "$(dirname "${out_img}")"
    rm -f "${out_img}"
    truncate -s "${size_mb}M" "${out_img}"

    if command -v mke2fs >/dev/null 2>&1; then
        mke2fs -t ext4 -d "${root_dir}" -L wmos-chrome "${out_img}" "${size_mb}M"
    elif command -v mkfs.ext4 >/dev/null 2>&1; then
        mkfs.ext4 -d "${root_dir}" -L wmos-chrome -F "${out_img}"
    else
        log_err "mke2fs / mkfs.ext4 (e2fsprogs) is required to build ${out_img}"
        return 1
    fi
}

write_bundle_manifest() {
    local out_dir="$1"
    local distro_mode="$2"
    local chrome_bin="$3"

    cat > "${out_dir}/manifest.txt" <<EOF
WMOS Linux Chrome MicroVM Offline Disk Bundle
mode=${distro_mode}
arch=x86_64
display=${DISPLAY_WIDTH}x${DISPLAY_HEIGHT}
chrome_bin=${chrome_bin}
kernel_cmdline=${WMOS_KERNEL_CMDLINE}
fb_phys=0xE0000000
in_phys=0xE1000000
virtio_blk_mmio=0xD0000000
virtio_net_mmio=0xD0001000
boot_params_gpa=0x7000
bzimage_gpa=0x100000
install_paths=/disk/linux/vmlinuz,/disk/linux/initramfs.cpio.gz,/disk/linux/chrome-rootfs.ext4
EOF

    if command -v sha256sum >/dev/null 2>&1; then
        (
            cd "${out_dir}"
            sha256sum vmlinuz initramfs.cpio.gz chrome-rootfs.ext4 manifest.txt > SHA256SUMS
        )
    fi
}

run_dry_run() {
    local cc_bin
    cc_bin="$(detect_cc)"

    log_info "Running syntax check: bash -n ${BASH_SOURCE[0]}"
    bash -n "${BASH_SOURCE[0]}"

    printf '\n=== WMOS Linux Chrome MicroVM Disk Builder (dry-run) ===\n'
    printf 'Guest daemon source : %s (%s)\n' "${GUEST_SRC}" "$( [[ -f "${GUEST_SRC}" ]] && echo 'present' || echo 'MISSING' )"
    printf 'Output directory    : %s\n' "${OUT_DIR}"
    printf 'Default resolution  : %sx%s (BGRA 0x00RRGGBB)\n' "${DISPLAY_WIDTH}" "${DISPLAY_HEIGHT}"
    printf '\n--- Host Prerequisites ---\n'
    printf '  C compiler        : %s\n' "${cc_bin:-missing (install gcc or musl-gcc)}"
    printf '  cpio              : %s\n' "$(command -v cpio || echo 'missing (python3 fallback available)')"
    printf '  gzip              : %s\n' "$(command -v gzip || echo 'missing')"
    printf '  curl / wget       : %s\n' "$(command -v curl || command -v wget || echo 'missing')"
    printf '  tar               : %s\n' "$(command -v tar || echo 'missing')"
    printf '  mke2fs / mkfs.ext4: %s\n' "$(command -v mke2fs || command -v mkfs.ext4 || echo 'missing (install e2fsprogs)')"
    printf '  debootstrap       : %s\n' "$(command -v debootstrap || echo 'optional (for --mode debian-chrome)')"
    printf '\n--- MicroVM Physical Memory Map ---\n'
    printf '  0x00007000        : Linux x86_64 boot_params (zero page)\n'
    printf '  0x00100000        : Linux bzImage kernel (vmlinuz)\n'
    printf '  0xD0000000        : VirtIO-Blk MMIO -> /dev/vda (chrome-rootfs.ext4)\n'
    printf '  0xD0001000        : VirtIO-Net MMIO -> eth0\n'
    printf '  0xE0000000        : SharedFbHeader (WMFB, 64B) + BGRA pixels\n'
    printf '  0xE1000000        : SharedInputRing (WMIN v2, 4096B: 64-entry SPSC + URL/Clip/IME mailboxes)\n'
    printf '\n--- Kernel Command Line ---\n'
    printf '  %s\n' "${WMOS_KERNEL_CMDLINE}"
    printf '\n--- Offline Target Disk Layout ---\n'
    printf '  vmlinuz            -> /disk/linux/vmlinuz            (or /usb/linux/vmlinuz)\n'
    printf '  initramfs.cpio.gz  -> /disk/linux/initramfs.cpio.gz  (or /usb/linux/initramfs.cpio.gz)\n'
    printf '  chrome-rootfs.ext4 -> /disk/linux/chrome-rootfs.ext4 (or /usb/linux/chrome-rootfs.ext4)\n'
    printf '    ├─ /usr/bin/wmos-chrome-guest\n'
    printf '    ├─ /usr/bin/chromium (alpine-chromium) OR /usr/bin/google-chrome-stable (debian-chrome)\n'
    printf '    ├─ /usr/bin/Xvfb & /usr/bin/xdotool\n'
    printf '    └─ /usr/share/fonts/noto/ (font-noto-cjk / fonts-noto-cjk)\n'
    printf '\nWMOS_BUILD_LINUX_CHROME_DRY_RUN_OK\n'
}

build_alpine_chromium() {
    local work_dir="${OUT_DIR}/.work-alpine"
    local rootfs="${work_dir}/rootfs"
    local initramfs_dir="${work_dir}/initramfs"
    local size_mb="${ROOTFS_MB:-768}"
    local minirootfs_tar="alpine-minirootfs-${ALPINE_MINIROOTFS_VER}-x86_64.tar.gz"
    local minirootfs_url="${ALPINE_MIRROR}/${ALPINE_BRANCH}/releases/x86_64/${minirootfs_tar}"
    local apk_static_url="${ALPINE_MIRROR}/${ALPINE_BRANCH}/main/x86_64/apk-tools-static-2.14.6-r3.apk"

    rm -rf "${work_dir}"
    mkdir -p "${work_dir}" "${rootfs}" "${initramfs_dir}" "${OUT_DIR}"

    log_info "Downloading Alpine ${ALPINE_MINIROOTFS_VER} x86_64 minirootfs..."
    download_file "${minirootfs_url}" "${work_dir}/${minirootfs_tar}"
    tar -xzf "${work_dir}/${minirootfs_tar}" -C "${rootfs}"

    printf '%s/%s/main\n%s/%s/community\n' \
        "${ALPINE_MIRROR}" "${ALPINE_BRANCH}" \
        "${ALPINE_MIRROR}" "${ALPINE_BRANCH}" > "${rootfs}/etc/apk/repositories"

    if [[ -f /etc/resolv.conf ]]; then
        cp /etc/resolv.conf "${rootfs}/etc/resolv.conf"
    fi

    if command -v apk.static >/dev/null 2>&1; then
        APK_STATIC="$(command -v apk.static)"
    else
        log_info "Downloading apk-tools-static..."
        download_file "${apk_static_url}" "${work_dir}/apk-tools-static.apk"
        mkdir -p "${work_dir}/apkstatic"
        tar -xzf "${work_dir}/apk-tools-static.apk" -C "${work_dir}/apkstatic"
        APK_STATIC="${work_dir}/apkstatic/sbin/apk.static"
    fi

    log_info "Installing chromium, xvfb, xdotool, font-noto-cjk, and linux-virt..."
    "${APK_STATIC}" \
        -X "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main" \
        -X "${ALPINE_MIRROR}/${ALPINE_BRANCH}/community" \
        --root "${rootfs}" --initdb --no-cache --allow-untrusted add \
        alpine-base busybox chromium xvfb xdotool font-noto-cjk ttf-dejavu \
        dbus nss mesa-dri-gallium mesa-gl linux-virt

    compile_guest_daemon "${rootfs}/usr/bin/wmos-chrome-guest"

    if [[ -n "${LOCAL_KERNEL}" ]]; then
        cp "${LOCAL_KERNEL}" "${OUT_DIR}/vmlinuz"
    elif [[ -f "${rootfs}/boot/vmlinuz-virt" ]]; then
        cp "${rootfs}/boot/vmlinuz-virt" "${OUT_DIR}/vmlinuz"
    else
        log_err "Kernel image not found in ${rootfs}/boot/vmlinuz-virt and no --kernel given"
        exit 1
    fi

    mkdir -p "${initramfs_dir}/bin" "${initramfs_dir}/sbin" "${initramfs_dir}/usr/bin" \
             "${initramfs_dir}/proc" "${initramfs_dir}/sys" "${initramfs_dir}/dev" \
             "${initramfs_dir}/tmp" "${initramfs_dir}/mnt/root"
    if [[ -x "${rootfs}/bin/busybox" ]]; then
        cp "${rootfs}/bin/busybox" "${initramfs_dir}/bin/busybox"
        ln -sf busybox "${initramfs_dir}/bin/sh"
        ln -sf busybox "${initramfs_dir}/bin/mount"
        ln -sf busybox "${initramfs_dir}/bin/mkdir"
        ln -sf busybox "${initramfs_dir}/bin/chmod"
        ln -sf busybox "${initramfs_dir}/sbin/chroot"
    fi
    cp "${rootfs}/usr/bin/wmos-chrome-guest" "${initramfs_dir}/usr/bin/wmos-chrome-guest"
    write_wmos_chrome_init "${initramfs_dir}/init" "/usr/bin/chromium"
    pack_cpio_gz "${initramfs_dir}" "${OUT_DIR}/initramfs.cpio.gz"

    log_info "Creating ${size_mb} MiB ext4 rootfs image..."
    create_ext4_from_dir "${rootfs}" "${OUT_DIR}/chrome-rootfs.ext4" "${size_mb}"
    write_bundle_manifest "${OUT_DIR}" "alpine-chromium" "/usr/bin/chromium"
    rm -rf "${work_dir}"
    log_info "Offline Alpine Chromium bundle ready at ${OUT_DIR}"
}

build_debian_chrome() {
    local work_dir="${OUT_DIR}/.work-debian"
    local rootfs="${work_dir}/rootfs"
    local initramfs_dir="${work_dir}/initramfs"
    local size_mb="${ROOTFS_MB:-1280}"
    local chrome_deb_url="https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb"

    if ! command -v debootstrap >/dev/null 2>&1; then
        log_err "debootstrap is required for --mode debian-chrome"
        exit 1
    fi

    rm -rf "${work_dir}"
    mkdir -p "${work_dir}" "${rootfs}" "${initramfs_dir}" "${OUT_DIR}"

    log_info "Bootstrapping Debian Bookworm amd64 minbase rootfs..."
    debootstrap --arch=amd64 --variant=minbase bookworm "${rootfs}" http://deb.debian.org/debian

    log_info "Installing Xvfb, xdotool, fonts-noto-cjk, and runtime libraries..."
    chroot "${rootfs}" apt-get update
    DEBIAN_FRONTEND=noninteractive chroot "${rootfs}" apt-get install -y --no-install-recommends \
        ca-certificates xvfb xdotool fonts-noto-cjk libnss3 libgbm1 libasound2 \
        libatk-bridge2.0-0 libgtk-3-0 libxss1 linux-image-amd64

    log_info "Downloading official google-chrome-stable .deb..."
    download_file "${chrome_deb_url}" "${rootfs}/tmp/google-chrome-stable.deb"
    DEBIAN_FRONTEND=noninteractive chroot "${rootfs}" apt-get install -y /tmp/google-chrome-stable.deb
    rm -f "${rootfs}/tmp/google-chrome-stable.deb"
    chroot "${rootfs}" apt-get clean

    compile_guest_daemon "${rootfs}/usr/bin/wmos-chrome-guest"

    if [[ -n "${LOCAL_KERNEL}" ]]; then
        cp "${LOCAL_KERNEL}" "${OUT_DIR}/vmlinuz"
    else
        local deb_vmlinuz
        deb_vmlinuz="$(find "${rootfs}/boot" -maxdepth 1 -name 'vmlinuz-*' | head -n 1 || true)"
        if [[ -z "${deb_vmlinuz}" ]]; then
            log_err "No vmlinuz-* found in ${rootfs}/boot and no --kernel given"
            exit 1
        fi
        cp "${deb_vmlinuz}" "${OUT_DIR}/vmlinuz"
    fi

    mkdir -p "${initramfs_dir}/bin" "${initramfs_dir}/sbin" "${initramfs_dir}/usr/bin" \
             "${initramfs_dir}/proc" "${initramfs_dir}/sys" "${initramfs_dir}/dev" \
             "${initramfs_dir}/tmp" "${initramfs_dir}/mnt/root"
    cp "${rootfs}/usr/bin/wmos-chrome-guest" "${initramfs_dir}/usr/bin/wmos-chrome-guest"
    write_wmos_chrome_init "${initramfs_dir}/init" "/usr/bin/google-chrome-stable"
    pack_cpio_gz "${initramfs_dir}" "${OUT_DIR}/initramfs.cpio.gz"

    log_info "Creating ${size_mb} MiB ext4 rootfs image..."
    create_ext4_from_dir "${rootfs}" "${OUT_DIR}/chrome-rootfs.ext4" "${size_mb}"
    write_bundle_manifest "${OUT_DIR}" "debian-chrome" "/usr/bin/google-chrome-stable"
    rm -rf "${work_dir}"
    log_info "Offline Debian Google Chrome bundle ready at ${OUT_DIR}"
}

main() {
    parse_args "$@"

    if [[ -n "${MINI_INITRAMFS_DIR}" ]]; then
        build_mini_initramfs "${MINI_INITRAMFS_DIR}"
        exit 0
    fi

    case "${MODE}" in
        dry-run)
            run_dry_run
            ;;
        alpine-chromium)
            build_alpine_chromium
            ;;
        debian-chrome)
            build_debian_chrome
            ;;
    esac
}

main "$@"
