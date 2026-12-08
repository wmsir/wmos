#!/usr/bin/env bash
# WMOS v27.0.0 Zero-Root Android Mobile Launcher (Termux + QEMU x86_64 + UEFI OVMF)
# Boots the REAL WMOS x86_64 kernel image (wmos.img) on retail ARM64/x86_64 Android phones
# without unlocking the bootloader or rooting the device.
# In portrait mode (640x960), WMOS automatically detects form_factor=phone and launches iOS 18
# (Dynamic Island + SpringBoard Smart Widgets + Touch Dock + App Switcher).

set -euo pipefail

WMOS_RELEASE_URL="${WMOS_RELEASE_URL:-https://github.com/wmsir/wmos/releases/latest/download/wmos.img}"
WMOS_HOME="${HOME}/.wmos"
PROFILE="phone"
DISPLAY_MODE="vnc"
RAM_MB="512"
CPUS="2"
AUDIO_MODE="on"
IMG_PATH=""
DO_SETUP=0
DO_DOWNLOAD=0
RESET_DISK=0
VNC_DISPLAY=":1"

usage() {
    cat <<'EOF'
WMOS Zero-Root Android Mobile Launcher (v27.0.0)
Usage: wmos_android_launcher.sh [options]

Options:
  --profile <phone|tablet|desktop>  Display & Apple shell profile (default: phone)
                                    phone   = 640x960 portrait -> auto iOS 18 Dynamic Island
                                    tablet  = 960x640          -> auto iPadOS 18 Stage Manager
                                    desktop = 1280x800         -> auto macOS Sequoia
  --display <vnc|x11>               Video output bridge (default: vnc on 127.0.0.1:5901)
  --img <path>                      Path to local wmos.img (auto-detects Download/WMOS/wmos.img)
  --ram <MB>                        Guest RAM in MiB (default: 512)
  --cpus <N>                        Virtual CPU cores (default: 2)
  --audio <on|off>                  Intel HDA audio via PulseAudio if available (default: on)
  --setup                           Install Termux dependencies (QEMU, OVMF, curl, pulseaudio)
  --download                        Download/update latest wmos.img from GitHub Releases
  --reset-disk                      Reset persistent ~/.wmos/wmos-phone.img from source image
  -h, --help                        Show this help message

Quick Start on Android (Termux, zero-root):
  1. Install Termux (F-Droid) + AVNC (or Termux:X11).
  2. Run: bash wmos_android_launcher.sh --setup --download --profile phone
  3. Open AVNC and connect to 127.0.0.1:5901 -> WMOS boots straight into iOS 18!
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --profile) PROFILE="${2:-phone}"; shift 2 ;;
        --display) DISPLAY_MODE="${2:-vnc}"; shift 2 ;;
        --img) IMG_PATH="${2:-}"; shift 2 ;;
        --ram) RAM_MB="${2:-512}"; shift 2 ;;
        --cpus) CPUS="${2:-2}"; shift 2 ;;
        --audio) AUDIO_MODE="${2:-on}"; shift 2 ;;
        --setup) DO_SETUP=1; shift ;;
        --download) DO_DOWNLOAD=1; shift ;;
        --reset-disk) RESET_DISK=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 1 ;;
    esac
done

mkdir -p "${WMOS_HOME}"

if [[ "${DO_SETUP}" -eq 1 ]]; then
    if command -v pkg >/dev/null 2>&1; then
        echo "[wmos-android] Installing Termux packages..."
        pkg update -y
        pkg install -y curl qemu-system-x86-64-headless qemu-utils edk2-ovmf pulseaudio || \
            pkg install -y curl qemu-system-x86-64-headless qemu-utils
        if [[ "${DISPLAY_MODE}" == "x11" ]]; then
            pkg install -y x11-repo termux-x11-nightly || true
        fi
    else
        echo "[wmos-android] Not inside Termux; ensure qemu-system-x86_64 and ovmf are installed."
    fi
fi

SRC_IMG="${IMG_PATH}"
if [[ -z "${SRC_IMG}" ]]; then
    for cand in \
        "/sdcard/Download/WMOS/wmos.img" \
        "/sdcard/Download/wmos.img" \
        "${HOME}/storage/downloads/WMOS/wmos.img" \
        "${HOME}/storage/downloads/wmos.img" \
        "${WMOS_HOME}/wmos-source.img" \
        "./dist/wmos.img"
    do
        if [[ -f "${cand}" ]]; then
            SRC_IMG="${cand}"
            break
        fi
    done
fi

if [[ "${DO_DOWNLOAD}" -eq 1 || -z "${SRC_IMG}" || ! -f "${SRC_IMG}" ]]; then
    SRC_IMG="${WMOS_HOME}/wmos-source.img"
    echo "[wmos-android] Downloading latest WMOS disk image from ${WMOS_RELEASE_URL}..."
    curl -fL --progress-bar "${WMOS_RELEASE_URL}" -o "${SRC_IMG}.tmp"
    mv "${SRC_IMG}.tmp" "${SRC_IMG}"
    RESET_DISK=1
fi

WORK_IMG="${WMOS_HOME}/wmos-persist.img"
if [[ ! -f "${WORK_IMG}" || "${RESET_DISK}" -eq 1 ]]; then
    echo "[wmos-android] Preparing persistent WMOS disk at ${WORK_IMG}..."
    cp "${SRC_IMG}" "${WORK_IMG}"
fi

if ! command -v qemu-system-x86_64 >/dev/null 2>&1; then
    echo "ERROR: qemu-system-x86_64 not found. Run: bash $0 --setup" >&2
    exit 1
fi

OVMF_CODE=""
for ovmf in \
    "${PREFIX:-/data/data/com.termux/files/usr}/share/qemu/edk2-x86_64-code.fd" \
    "${PREFIX:-/data/data/com.termux/files/usr}/share/ovmf/OVMF_CODE.fd" \
    "/usr/share/OVMF/OVMF_CODE_4M.fd" \
    "/usr/share/OVMF/OVMF_CODE.fd" \
    "/usr/share/qemu/OVMF.fd"
do
    if [[ -f "${ovmf}" ]]; then
        OVMF_CODE="${ovmf}"
        break
    fi
done

case "${PROFILE}" in
    phone|ios|iphone)
        XRES=640
        YRES=960
        ;;
    tablet|ipad|ipados)
        XRES=960
        YRES=640
        ;;
    desktop|mac|macos)
        XRES=1280
        YRES=800
        ;;
    *)
        echo "ERROR: Unknown profile '${PROFILE}' (use phone, tablet, or desktop)" >&2
        exit 1
        ;;
esac

QEMU_ARGS=(
    -M q35
    -m "${RAM_MB}M"
    -smp "${CPUS}"
    -drive "file=${WORK_IMG},format=raw,if=none,id=wmosdisk"
    -device "ahci,id=ahci0"
    -device "ide-hd,drive=wmosdisk,bus=ahci0.0"
    -netdev "user,id=net0,hostfwd=tcp::18080-:8080"
    -device "e1000,netdev=net0"
    -device "qemu-xhci,id=xhci0"
    -device "usb-tablet,bus=xhci0.0"
    -serial "file:${WMOS_HOME}/wmos-serial.log"
)

if [[ -n "${OVMF_CODE}" ]]; then
    echo "[wmos-android] UEFI OVMF detected: ${OVMF_CODE} -> Native ${XRES}x${YRES} bochs-display GOP (${PROFILE})"
    QEMU_ARGS+=(
        -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}"
        -vga none
        -device "bochs-display,edid=on,xres=${XRES},yres=${YRES}"
    )
else
    echo "[wmos-android] OVMF not found; booting Legacy BIOS (-vga std). Tip: run 'device iphone' inside WMOS."
    QEMU_ARGS+=(-vga std)
fi

if [[ "${AUDIO_MODE}" == "on" ]]; then
    if command -v pulseaudio >/dev/null 2>&1; then
        pulseaudio --start --exit-idle-time=-1 2>/dev/null || true
        QEMU_ARGS+=(-audiodev "pa,id=snd0" -device "intel-hda" -device "hda-duplex,audiodev=snd0")
    else
        QEMU_ARGS+=(-audiodev "none,id=snd0" -device "intel-hda" -device "hda-duplex,audiodev=snd0")
    fi
fi

if [[ "${DISPLAY_MODE}" == "x11" ]]; then
    export DISPLAY="${DISPLAY:-:0}"
    echo "[wmos-android] Launching WMOS on Termux:X11 (${DISPLAY})..."
    QEMU_ARGS+=(-display "gtk,gl=off")
else
    echo "=================================================================="
    echo " WMOS v27.0.0 is booting (profile=${PROFILE}, ${XRES}x${YRES})"
    echo " Open AVNC / RealVNC / bVNC and connect to: 127.0.0.1:5901"
    echo " Serial log: ${WMOS_HOME}/wmos-serial.log"
    echo "=================================================================="
    QEMU_ARGS+=(-vnc "127.0.0.1${VNC_DISPLAY}")
fi

exec qemu-system-x86_64 "${QEMU_ARGS[@]}"
